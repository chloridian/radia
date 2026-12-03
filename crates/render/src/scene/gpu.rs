use std::{mem, time::Duration};

use bytemuck::{Pod, Zeroable};

use super::{
    Material, SceneChanges, SceneError, SceneIndex, SceneObject, Texture, TextureDefaults,
};
use crate::{
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MIB, MemoryCategory, Reservation, Submissions},
    pass::PassEncoder,
    pipelines::{DrawPipelines, Layouts},
};

const UPLOAD_CHUNK: u64 = 16 * MIB;
const UPLOAD_WAIT: Duration = Duration::from_secs(1);

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct GpuInstance {
    rows: [[f32; 4]; 3],
    material: u32,
    mesh: u32,
    reserved: [u32; 2],
}

impl GpuInstance {
    fn from_object(object: &SceneObject, mesh: usize, material: u32) -> Self {
        let matrix = object.transform.matrix3;
        let translation = object.transform.translation;
        let row = |axis: usize| {
            [matrix.x_axis[axis], matrix.y_axis[axis], matrix.z_axis[axis], translation[axis]]
        };
        Self {
            rows: [row(0), row(1), row(2)],
            material,
            mesh: u32::try_from(mesh).unwrap_or(u32::MAX),
            reserved: [0; 2],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct GpuMaterial {
    base_color: [f32; 3],
    metallic: f32,
    roughness: f32,
    normal_scale: f32,
    base_color_texture: u32,
    normal_texture: u32,
    roughness_metallic_texture: u32,
    reserved: [u32; 3],
}

impl GpuMaterial {
    fn from_material(material: &Material, index: &SceneIndex) -> Self {
        Self {
            base_color: material.base_color.to_array(),
            metallic: material.metallic,
            roughness: material.roughness,
            normal_scale: material.normal_scale,
            base_color_texture: index.texture_slot(material.base_color_texture),
            normal_texture: index.texture_slot(material.normal_texture),
            roughness_metallic_texture: index.texture_slot(material.roughness_metallic_texture),
            reserved: [0; 3],
        }
    }
}

struct GpuMesh {
    positions: wgpu::Buffer,
    attributes: wgpu::Buffer,
    indices: wgpu::Buffer,
    index_count: u32,
    reservation: Reservation,
}

struct GpuTexture {
    slot: u32,
    view: wgpu::TextureView,
    _texture: wgpu::Texture,
    reservation: Reservation,
}

struct ObjectBuffers {
    _instances: wgpu::Buffer,
    _materials: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    reservation: Reservation,
}

struct Draw {
    mesh: usize,
    instance: u32,
    ground: bool,
}

struct StagedReservations {
    meshes: Vec<Reservation>,
    textures: Vec<Reservation>,
    buffers: Option<Reservation>,
}

impl StagedReservations {
    fn release_unused(self, memory: &mut GpuMemory) {
        for reservation in self.meshes {
            memory.release_unused(reservation);
        }
        for reservation in self.textures {
            memory.release_unused(reservation);
        }
        if let Some(reservation) = self.buffers {
            memory.release_unused(reservation);
        }
    }

    fn release_after(self, memory: &mut GpuMemory, after: GpuSerial) {
        for reservation in self.meshes {
            memory.release_after(reservation, after);
        }
        for reservation in self.textures {
            memory.release_after(reservation, after);
        }
        if let Some(reservation) = self.buffers {
            memory.release_after(reservation, after);
        }
    }
}

struct StagedMesh {
    positions: wgpu::Buffer,
    attributes: wgpu::Buffer,
    indices: wgpu::Buffer,
    index_count: u32,
}

struct StagedTexture {
    slot: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

struct StagedObjectBuffers {
    instances: wgpu::Buffer,
    materials: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
}

struct StagedResources {
    meshes: Vec<StagedMesh>,
    textures: Vec<StagedTexture>,
    buffers: Option<StagedObjectBuffers>,
}

struct StagedObjectData {
    materials: Vec<GpuMaterial>,
    instances: Vec<GpuInstance>,
    normal: Vec<Draw>,
    mirrored: Vec<Draw>,
    instance_size: u64,
    material_size: u64,
}

pub(crate) struct GpuScene {
    index: SceneIndex,
    meshes: Vec<GpuMesh>,
    textures: Vec<GpuTexture>,
    materials: Vec<GpuMaterial>,
    instances: Vec<GpuInstance>,
    normal: Vec<Draw>,
    mirrored: Vec<Draw>,
    buffers: ObjectBuffers,
    textures_group: wgpu::BindGroup,
}

impl GpuScene {
    pub(crate) fn new(
        gpu: &Gpu,
        memory: &mut GpuMemory,
        layouts: &Layouts,
        defaults: &TextureDefaults,
    ) -> Result<Self, SceneError> {
        let instance_size = size_of::<GpuInstance>() as u64;
        let material_size = size_of::<GpuMaterial>() as u64;
        let reservation = memory.reserve(
            "scene",
            MemoryCategory::Scene,
            instance_size.saturating_add(material_size),
        )?;
        let scope = ErrorScope::push(&gpu.device);
        let instances = create_buffer(
            &gpu.device,
            "scene instances",
            instance_size,
            wgpu::BufferUsages::STORAGE,
        );
        let materials = create_buffer(
            &gpu.device,
            "scene materials",
            material_size,
            wgpu::BufferUsages::STORAGE,
        );
        let bind_group = create_scene_bind_group(&gpu.device, layouts, &instances, &materials);
        let textures_group = defaults.bind_group(&gpu.device, &layouts.textures, &[]);
        let scope_error = scope.pop();
        if gpu.lost.is_lost() {
            memory.release_unused(reservation);
            return Err(SceneError::DeviceLost);
        }
        if let Some(error) = scope_error {
            memory.release_unused(reservation);
            return Err(SceneError::Gpu(error.to_string()));
        }
        Ok(Self {
            index: SceneIndex::default(),
            meshes: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            instances: Vec::new(),
            normal: Vec::new(),
            mirrored: Vec::new(),
            buffers: ObjectBuffers {
                _instances: instances,
                _materials: materials,
                bind_group,
                reservation,
            },
            textures_group,
        })
    }

    pub(crate) fn apply(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        submissions: &mut Submissions,
        layouts: &Layouts,
        defaults: &TextureDefaults,
        changes: SceneChanges,
    ) -> Result<(), SceneError> {
        let limits = gpu.device.limits();
        self.index.check(&changes, &limits)?;

        let mut next_index = self.index.clone();
        let committed = next_index.commit(&changes);

        let object_data = if changes.materials.is_empty() && changes.objects.is_empty() {
            None
        } else {
            let mut materials = self.materials.clone();
            for (position, material) in &committed.materials {
                let gpu_material = GpuMaterial::from_material(material, &next_index);
                if let Some(slot) = materials.get_mut(*position as usize) {
                    *slot = gpu_material;
                } else {
                    materials.push(gpu_material);
                }
            }
            let base_instance = self.instances.len();
            let mut instances = self.instances.clone();
            instances.reserve(changes.objects.len());
            let mut normal = Vec::new();
            let mut mirrored = Vec::new();
            for (offset, (object, &(mesh, material))) in
                changes.objects.iter().zip(&committed.objects).enumerate()
            {
                let instance =
                    u32::try_from(base_instance.saturating_add(offset)).unwrap_or(u32::MAX);
                instances.push(GpuInstance::from_object(object, mesh, material));
                let draw = Draw { mesh, instance, ground: object.ground };
                if object.transform.matrix3.determinant() < 0.0 {
                    mirrored.push(draw);
                } else {
                    normal.push(draw);
                }
            }
            let instance_size =
                (instances.len().max(1) as u64).saturating_mul(size_of::<GpuInstance>() as u64);
            let material_size =
                (materials.len().max(1) as u64).saturating_mul(size_of::<GpuMaterial>() as u64);
            Some(StagedObjectData {
                materials,
                instances,
                normal,
                mirrored,
                instance_size,
                material_size,
            })
        };

        let reservations = reserve_changes(
            memory,
            &changes,
            object_data.as_ref(),
            limits.max_texture_dimension_2d,
        )?;

        let resources =
            match create_resources(gpu, layouts, &changes, &next_index, object_data.as_ref()) {
                Ok(resources) => resources,
                Err(error) => {
                    reservations.release_after(memory, submissions.last_submitted());
                    return Err(error);
                }
            };

        if let Err(error) =
            upload_resources(gpu, memory, submissions, &changes, &resources, object_data.as_ref())
        {
            reservations.release_after(memory, submissions.last_submitted());
            return Err(error);
        }

        self.index = next_index;
        for (mesh, reservation) in resources.meshes.into_iter().zip(reservations.meshes) {
            self.meshes.push(GpuMesh {
                positions: mesh.positions,
                attributes: mesh.attributes,
                indices: mesh.indices,
                index_count: mesh.index_count,
                reservation,
            });
        }
        let textures_added = !resources.textures.is_empty();
        for (texture, reservation) in resources.textures.into_iter().zip(reservations.textures) {
            self.textures.push(GpuTexture {
                slot: texture.slot,
                view: texture.view,
                _texture: texture.texture,
                reservation,
            });
        }
        if let (Some(data), Some(buffers), Some(reservation)) =
            (object_data, resources.buffers, reservations.buffers)
        {
            self.materials = data.materials;
            self.instances = data.instances;
            self.normal.extend(data.normal);
            self.mirrored.extend(data.mirrored);
            let old = mem::replace(
                &mut self.buffers,
                ObjectBuffers {
                    _instances: buffers.instances,
                    _materials: buffers.materials,
                    bind_group: buffers.bind_group,
                    reservation,
                },
            );
            memory.release_after(old.reservation, submissions.last_submitted());
        }
        if textures_added {
            let views: Vec<(u32, &wgpu::TextureView)> =
                self.textures.iter().map(|texture| (texture.slot, &texture.view)).collect();
            self.textures_group = defaults.bind_group(&gpu.device, &layouts.textures, &views);
        }
        Ok(())
    }

    pub(crate) fn release(self, memory: &mut GpuMemory, after: GpuSerial) {
        for mesh in self.meshes {
            memory.release_after(mesh.reservation, after);
        }
        for texture in self.textures {
            memory.release_after(texture.reservation, after);
        }
        memory.release_after(self.buffers.reservation, after);
    }

    pub(crate) fn draw(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        show_ground: bool,
    ) {
        pass.set_bind_group(1, &self.buffers.bind_group);
        pass.set_bind_group(2, &self.textures_group);
        let groups = [(pipelines.normal, &self.normal), (pipelines.mirrored, &self.mirrored)];
        let mut bound_mesh = None;
        for (pipeline, draws) in groups {
            pass.set_pipeline(pipeline);
            for draw in draws.iter().filter(|draw| show_ground || !draw.ground) {
                let Some(mesh) = self.meshes.get(draw.mesh) else {
                    continue;
                };
                if bound_mesh != Some(draw.mesh) {
                    pass.set_vertex_buffer(0, mesh.positions.slice(..));
                    pass.set_vertex_buffer(1, mesh.attributes.slice(..));
                    pass.set_index_buffer(mesh.indices.slice(..), wgpu::IndexFormat::Uint32);
                    bound_mesh = Some(draw.mesh);
                }
                pass.draw_indexed(0..mesh.index_count, 0, draw.instance..draw.instance + 1);
            }
        }
    }
}

fn reserve_changes(
    memory: &mut GpuMemory,
    changes: &SceneChanges,
    object_data: Option<&StagedObjectData>,
    max_texture_dimension: u32,
) -> Result<StagedReservations, SceneError> {
    let mut staged = StagedReservations {
        meshes: Vec::with_capacity(changes.meshes.len()),
        textures: Vec::with_capacity(changes.textures.len()),
        buffers: None,
    };
    for (_, mesh) in &changes.meshes {
        let positions = bytemuck::cast_slice::<_, u8>(&mesh.positions).len() as u64;
        let attributes = bytemuck::cast_slice::<_, u8>(&mesh.attributes).len() as u64;
        let indices = bytemuck::cast_slice::<_, u8>(&mesh.indices).len() as u64;
        let total = positions.saturating_add(attributes).saturating_add(indices);
        match memory.reserve("scene geometry", MemoryCategory::Geometry, total) {
            Ok(reservation) => staged.meshes.push(reservation),
            Err(error) => {
                staged.release_unused(memory);
                return Err(error.into());
            }
        }
    }
    for (id, texture) in &changes.textures {
        let Some(bytes) = texture.checked_bytes(max_texture_dimension) else {
            staged.release_unused(memory);
            return Err(SceneError::Texture { texture: id.0 });
        };
        match memory.reserve("scene textures", MemoryCategory::Textures, bytes) {
            Ok(reservation) => staged.textures.push(reservation),
            Err(error) => {
                staged.release_unused(memory);
                return Err(error.into());
            }
        }
    }
    if let Some(data) = object_data {
        let total = data.instance_size.saturating_add(data.material_size);
        match memory.reserve("scene", MemoryCategory::Scene, total) {
            Ok(reservation) => staged.buffers = Some(reservation),
            Err(error) => {
                staged.release_unused(memory);
                return Err(error.into());
            }
        }
    }
    Ok(staged)
}

fn create_resources(
    gpu: &Gpu,
    layouts: &Layouts,
    changes: &SceneChanges,
    next_index: &SceneIndex,
    object_data: Option<&StagedObjectData>,
) -> Result<StagedResources, SceneError> {
    let scope = ErrorScope::push(&gpu.device);
    let mut meshes = Vec::with_capacity(changes.meshes.len());
    for (_, mesh) in &changes.meshes {
        let positions = create_buffer(
            &gpu.device,
            "scene positions",
            bytemuck::cast_slice::<_, u8>(&mesh.positions).len() as u64,
            wgpu::BufferUsages::VERTEX,
        );
        let attributes = create_buffer(
            &gpu.device,
            "scene attributes",
            bytemuck::cast_slice::<_, u8>(&mesh.attributes).len() as u64,
            wgpu::BufferUsages::VERTEX,
        );
        let indices = create_buffer(
            &gpu.device,
            "scene indices",
            bytemuck::cast_slice::<_, u8>(&mesh.indices).len() as u64,
            wgpu::BufferUsages::INDEX,
        );
        let index_count = u32::try_from(mesh.indices.len()).unwrap_or(u32::MAX);
        meshes.push(StagedMesh { positions, attributes, indices, index_count });
    }
    let mut textures = Vec::with_capacity(changes.textures.len());
    for (id, texture) in &changes.textures {
        let Some(first) = texture.levels.first() else {
            let _ = scope.pop();
            return Err(SceneError::Texture { texture: id.0 });
        };
        let mip_level_count = u32::try_from(texture.levels.len()).unwrap_or(1);
        let gpu_texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene texture"),
            size: wgpu::Extent3d {
                width: first.width,
                height: first.height,
                depth_or_array_layers: 1,
            },
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: texture.format.wgpu(),
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = gpu_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let slot = next_index.texture_slot(Some(*id));
        textures.push(StagedTexture { slot, texture: gpu_texture, view });
    }
    let buffers = object_data.map(|data| {
        let instances = create_buffer(
            &gpu.device,
            "scene instances",
            data.instance_size,
            wgpu::BufferUsages::STORAGE,
        );
        let materials = create_buffer(
            &gpu.device,
            "scene materials",
            data.material_size,
            wgpu::BufferUsages::STORAGE,
        );
        let bind_group = create_scene_bind_group(&gpu.device, layouts, &instances, &materials);
        StagedObjectBuffers { instances, materials, bind_group }
    });
    let scope_error = scope.pop();
    if gpu.lost.is_lost() {
        return Err(SceneError::DeviceLost);
    }
    if let Some(error) = scope_error {
        return Err(SceneError::Gpu(error.to_string()));
    }
    Ok(StagedResources { meshes, textures, buffers })
}

fn upload_resources(
    gpu: &Gpu,
    memory: &mut GpuMemory,
    submissions: &mut Submissions,
    changes: &SceneChanges,
    resources: &StagedResources,
    object_data: Option<&StagedObjectData>,
) -> Result<(), SceneError> {
    for (staged, (_, mesh)) in resources.meshes.iter().zip(&changes.meshes) {
        upload_buffer(
            gpu,
            memory,
            submissions,
            &staged.positions,
            bytemuck::cast_slice(&mesh.positions),
        )?;
        upload_buffer(
            gpu,
            memory,
            submissions,
            &staged.attributes,
            bytemuck::cast_slice(&mesh.attributes),
        )?;
        upload_buffer(
            gpu,
            memory,
            submissions,
            &staged.indices,
            bytemuck::cast_slice(&mesh.indices),
        )?;
    }
    for (staged, (_, texture)) in resources.textures.iter().zip(&changes.textures) {
        upload_texture(gpu, memory, submissions, &staged.texture, texture)?;
    }
    if let (Some(buffers), Some(data)) = (&resources.buffers, object_data) {
        upload_buffer(
            gpu,
            memory,
            submissions,
            &buffers.instances,
            bytemuck::cast_slice(&data.instances),
        )?;
        upload_buffer(
            gpu,
            memory,
            submissions,
            &buffers.materials,
            bytemuck::cast_slice(&data.materials),
        )?;
    }
    Ok(())
}

fn create_buffer(
    device: &wgpu::Device,
    label: &'static str,
    size: u64,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn create_scene_bind_group(
    device: &wgpu::Device,
    layouts: &Layouts,
    instances: &wgpu::Buffer,
    materials: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene"),
        layout: &layouts.scene,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: instances.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: materials.as_entire_binding() },
        ],
    })
}

fn upload_buffer(
    gpu: &Gpu,
    memory: &mut GpuMemory,
    submissions: &mut Submissions,
    target: &wgpu::Buffer,
    bytes: &[u8],
) -> Result<(), SceneError> {
    let mut offset = 0u64;
    for chunk in bytes.chunks(UPLOAD_CHUNK as usize) {
        let size = chunk.len() as u64;
        upload_staged(gpu, memory, submissions, size, |queue| {
            queue.write_buffer(target, offset, chunk);
        })?;
        offset += size;
    }
    Ok(())
}

fn upload_texture(
    gpu: &Gpu,
    memory: &mut GpuMemory,
    submissions: &mut Submissions,
    target: &wgpu::Texture,
    texture: &Texture,
) -> Result<(), SceneError> {
    for (mip_level, level) in texture.levels.iter().enumerate() {
        let mip_level = u32::try_from(mip_level).unwrap_or(u32::MAX);
        upload_staged(gpu, memory, submissions, level.blocks.len() as u64, |queue| {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: target,
                    mip_level,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &level.blocks,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(level.bytes_per_row()),
                    rows_per_image: None,
                },
                level.physical_size(),
            );
        })?;
    }
    Ok(())
}

fn upload_staged(
    gpu: &Gpu,
    memory: &mut GpuMemory,
    submissions: &mut Submissions,
    bytes: u64,
    write: impl FnOnce(&wgpu::Queue),
) -> Result<(), SceneError> {
    memory.completed(submissions.completed());
    let staging = match memory.reserve("scene upload", MemoryCategory::SceneUploads, bytes) {
        Ok(staging) => staging,
        Err(_) => {
            let waited = gpu
                .device
                .poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(UPLOAD_WAIT) });
            if gpu.lost.is_lost() {
                return Err(SceneError::DeviceLost);
            }
            waited.map_err(|error| SceneError::Gpu(error.to_string()))?;
            memory.completed(submissions.completed());
            memory.reserve("scene upload", MemoryCategory::SceneUploads, bytes)?
        }
    };
    let scope = ErrorScope::push(&gpu.device);
    write(&gpu.queue);
    let (serial, _) = submissions.submit(&gpu.queue, []);
    memory.release_after(staging, serial);
    let scope_error = scope.pop();
    if gpu.lost.is_lost() {
        return Err(SceneError::DeviceLost);
    }
    if let Some(error) = scope_error {
        return Err(SceneError::Gpu(error.to_string()));
    }
    Ok(())
}
