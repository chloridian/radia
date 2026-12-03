use std::{ops::Range, time::Duration};

use bytemuck::{Pod, Zeroable};

use crate::{
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MIB, MemoryCategory, Reservation, Submissions},
    pass::PassEncoder,
    pipelines::{DrawPipelines, Layouts},
    scene::{
        Material, Mesh, SceneData, SceneError, SceneObject, SceneSizes, Texture, TextureDefaults,
    },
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
    fn from_object(object: &SceneObject) -> Self {
        let matrix = object.transform.matrix3;
        let translation = object.transform.translation;
        let row = |axis: usize| {
            [matrix.x_axis[axis], matrix.y_axis[axis], matrix.z_axis[axis], translation[axis]]
        };
        Self {
            rows: [row(0), row(1), row(2)],
            material: object.material,
            mesh: object.mesh,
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
    fn from_material(material: &Material) -> Self {
        Self {
            base_color: material.base_color.to_array(),
            metallic: material.metallic,
            roughness: material.roughness,
            normal_scale: material.normal_scale,
            base_color_texture: texture_slot(material.base_color_texture),
            normal_texture: texture_slot(material.normal_texture),
            roughness_metallic_texture: texture_slot(material.roughness_metallic_texture),
            reserved: [0; 3],
        }
    }
}

struct Draw {
    indices: Range<u32>,
    base_vertex: i32,
    instance: u32,
    ground: bool,
}

struct Draws {
    normal: Vec<Draw>,
    mirrored: Vec<Draw>,
}

struct PackedMeshes {
    position_bytes: Vec<u8>,
    attribute_bytes: Vec<u8>,
    index_bytes: Vec<u8>,
    ranges: Vec<(Range<u32>, i32)>,
}

struct SceneReservations {
    geometry: Reservation,
    scene: Reservation,
    textures: Reservation,
}

impl SceneReservations {
    fn reserve(memory: &mut GpuMemory, sizes: SceneSizes) -> Result<Self, SceneError> {
        let geometry =
            memory.reserve("scene geometry", MemoryCategory::Geometry, sizes.geometry())?;
        let scene = match memory.reserve("scene", MemoryCategory::Scene, sizes.scene()) {
            Ok(reservation) => reservation,
            Err(error) => {
                memory.release_unused(geometry);
                return Err(error.into());
            }
        };
        let textures =
            match memory.reserve("scene textures", MemoryCategory::Textures, sizes.textures()) {
                Ok(reservation) => reservation,
                Err(error) => {
                    memory.release_unused(scene);
                    memory.release_unused(geometry);
                    return Err(error.into());
                }
            };
        Ok(Self { geometry, scene, textures })
    }

    fn release_after(self, memory: &mut GpuMemory, after: GpuSerial) {
        memory.release_after(self.geometry, after);
        memory.release_after(self.scene, after);
        memory.release_after(self.textures, after);
    }
}

struct GpuSceneParts {
    positions: wgpu::Buffer,
    attributes: wgpu::Buffer,
    indices: wgpu::Buffer,
    textures: Vec<wgpu::Texture>,
    bind_group: wgpu::BindGroup,
    textures_group: wgpu::BindGroup,
    draws: Draws,
}

pub(crate) struct GpuScene {
    positions: wgpu::Buffer,
    attributes: wgpu::Buffer,
    indices: wgpu::Buffer,
    _textures: Vec<wgpu::Texture>,
    bind_group: wgpu::BindGroup,
    textures_group: wgpu::BindGroup,
    draws: Draws,
    reservations: SceneReservations,
}

impl GpuScene {
    pub(crate) fn upload(
        gpu: &Gpu,
        memory: &mut GpuMemory,
        submissions: &mut Submissions,
        layouts: &Layouts,
        defaults: &TextureDefaults,
        scene: &SceneData,
    ) -> Result<Self, SceneError> {
        let sizes = scene.check(&gpu.device.limits())?;
        let reservations = SceneReservations::reserve(memory, sizes)?;
        match create_parts(gpu, memory, submissions, layouts, defaults, scene, sizes) {
            Ok(parts) => Ok(Self {
                positions: parts.positions,
                attributes: parts.attributes,
                indices: parts.indices,
                _textures: parts.textures,
                bind_group: parts.bind_group,
                textures_group: parts.textures_group,
                draws: parts.draws,
                reservations,
            }),
            Err(error) => {
                reservations.release_after(memory, submissions.last_submitted());
                Err(error)
            }
        }
    }

    pub(crate) fn release(self, memory: &mut GpuMemory, after: GpuSerial) {
        self.reservations.release_after(memory, after);
    }

    pub(crate) fn draw(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        show_ground: bool,
    ) {
        pass.set_bind_group(1, &self.bind_group);
        pass.set_bind_group(2, &self.textures_group);
        pass.set_vertex_buffer(0, self.positions.slice(..));
        pass.set_vertex_buffer(1, self.attributes.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        let groups =
            [(pipelines.normal, &self.draws.normal), (pipelines.mirrored, &self.draws.mirrored)];
        for (pipeline, draws) in groups {
            pass.set_pipeline(pipeline);
            for draw in draws.iter().filter(|draw| show_ground || !draw.ground) {
                pass.draw_indexed(
                    draw.indices.clone(),
                    draw.base_vertex,
                    draw.instance..draw.instance + 1,
                );
            }
        }
    }
}

fn create_parts(
    gpu: &Gpu,
    memory: &mut GpuMemory,
    submissions: &mut Submissions,
    layouts: &Layouts,
    defaults: &TextureDefaults,
    scene: &SceneData,
    sizes: SceneSizes,
) -> Result<GpuSceneParts, SceneError> {
    let meshes = pack_meshes(&scene.meshes, sizes);
    let instances: Vec<GpuInstance> = scene.objects.iter().map(GpuInstance::from_object).collect();
    let materials: Vec<GpuMaterial> =
        scene.materials.iter().map(GpuMaterial::from_material).collect();
    let draws = build_draws(scene, &meshes.ranges);

    let scope = ErrorScope::push(&gpu.device);
    let buffer = |label: &'static str, size: usize, usage: wgpu::BufferUsages| {
        gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: size as u64,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    };
    let positions =
        buffer("scene positions", meshes.position_bytes.len(), wgpu::BufferUsages::VERTEX);
    let attributes =
        buffer("scene attributes", meshes.attribute_bytes.len(), wgpu::BufferUsages::VERTEX);
    let indices = buffer("scene indices", meshes.index_bytes.len(), wgpu::BufferUsages::INDEX);
    let instance_bytes: &[u8] = bytemuck::cast_slice(&instances);
    let material_bytes: &[u8] = bytemuck::cast_slice(&materials);
    let instance_buffer =
        buffer("scene instances", instance_bytes.len(), wgpu::BufferUsages::STORAGE);
    let material_buffer =
        buffer("scene materials", material_bytes.len(), wgpu::BufferUsages::STORAGE);
    let bind_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("scene"),
        layout: &layouts.scene,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: instance_buffer.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: material_buffer.as_entire_binding() },
        ],
    });
    let mut textures = Vec::with_capacity(scene.textures.len());
    let mut views = Vec::with_capacity(scene.textures.len());
    for (index, texture) in scene.textures.iter().enumerate() {
        let Some(first) = texture.levels.first() else {
            let _ = scope.pop();
            return Err(SceneError::Texture { texture: index });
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
        views.push(gpu_texture.create_view(&wgpu::TextureViewDescriptor::default()));
        textures.push(gpu_texture);
    }
    let textures_group = defaults.bind_group(&gpu.device, &layouts.textures, &views);
    let scope_error = scope.pop();
    if gpu.lost.is_lost() {
        return Err(SceneError::DeviceLost);
    }
    if let Some(error) = scope_error {
        return Err(SceneError::Gpu(error.to_string()));
    }
    let uploads = [
        (&positions, meshes.position_bytes.as_slice()),
        (&attributes, meshes.attribute_bytes.as_slice()),
        (&indices, meshes.index_bytes.as_slice()),
        (&instance_buffer, instance_bytes),
        (&material_buffer, material_bytes),
    ];
    for (target, bytes) in uploads {
        upload_buffer(gpu, memory, submissions, target, bytes)?;
    }
    for (target, texture) in textures.iter().zip(&scene.textures) {
        upload_texture(gpu, memory, submissions, target, texture)?;
    }
    Ok(GpuSceneParts {
        positions,
        attributes,
        indices,
        textures,
        bind_group,
        textures_group,
        draws,
    })
}

fn texture_slot(index: Option<u32>) -> u32 {
    index.map_or(0, |index| index.saturating_add(1))
}

fn pack_meshes(meshes: &[Mesh], sizes: SceneSizes) -> PackedMeshes {
    let mut position_bytes = Vec::with_capacity(sizes.positions as usize);
    let mut attribute_bytes = Vec::with_capacity(sizes.attributes as usize);
    let mut index_bytes = Vec::with_capacity(sizes.indices as usize);
    let mut ranges = Vec::with_capacity(meshes.len());
    let mut first_index = 0u32;
    let mut base_vertex = 0i32;
    for mesh in meshes {
        position_bytes.extend_from_slice(bytemuck::cast_slice(&mesh.positions));
        attribute_bytes.extend_from_slice(bytemuck::cast_slice(&mesh.attributes));
        index_bytes.extend_from_slice(bytemuck::cast_slice(&mesh.indices));
        let count = u32::try_from(mesh.indices.len()).unwrap_or(u32::MAX);
        ranges.push((first_index..first_index.saturating_add(count), base_vertex));
        first_index = first_index.saturating_add(count);
        base_vertex =
            base_vertex.saturating_add(i32::try_from(mesh.positions.len()).unwrap_or(i32::MAX));
    }
    PackedMeshes { position_bytes, attribute_bytes, index_bytes, ranges }
}

fn build_draws(scene: &SceneData, ranges: &[(Range<u32>, i32)]) -> Draws {
    let mut draws = Draws { normal: Vec::new(), mirrored: Vec::new() };
    for (index, object) in scene.objects.iter().enumerate() {
        let (indices, base_vertex) = ranges[object.mesh as usize].clone();
        let instance = u32::try_from(index).unwrap_or(u32::MAX);
        let draw = Draw { indices, base_vertex, instance, ground: scene.ground == Some(instance) };
        if object.transform.matrix3.determinant() < 0.0 {
            draws.mirrored.push(draw);
        } else {
            draws.normal.push(draw);
        }
    }
    draws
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
