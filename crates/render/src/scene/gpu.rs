use std::{
    collections::{HashMap, VecDeque},
    mem,
};

use bytemuck::{Pod, Zeroable};
use tracing::warn;

use super::{
    ATTRIBUTE_STRIDE, BLOCK_SIDE, GeometryGrowthPlan, GeometryGrowthReservations, GeometryPool,
    INDEX_STRIDE, LevelShape, Material, Mesh, MeshSpan, POSITION_STRIDE, Part, PlannedWrite,
    SceneChanges, SceneError, SceneIndex, SceneObject, StagedGeometryGrowth, Texture,
    TextureDefaults, TextureId, UploadQueue, UploadShape,
};
use crate::{
    device::{ErrorScope, Gpu},
    frame::{FrameId, UploadProgress},
    memory::{GpuMemory, GpuSerial, MIB, MemoryCategory, Reservation, Submissions},
    pass::PassEncoder,
    pipelines::{DrawPipelines, Layouts},
};

const UPLOAD_BYTES_PER_FRAME: u64 = 64 * MIB;
const MIN_OBJECT_CAPACITY: usize = 256;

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
    fn from_material(
        material: &Material,
        mut texture_slot: impl FnMut(Option<TextureId>) -> u32,
    ) -> Self {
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

struct GpuTexture {
    slot: u32,
    view: wgpu::TextureView,
    texture: wgpu::Texture,
    resident: bool,
    reservation: Reservation,
}

struct ObjectBuffers {
    instances: wgpu::Buffer,
    materials: wgpu::Buffer,
    instance_capacity: usize,
    material_capacity: usize,
    bind_group: wgpu::BindGroup,
    reservation: Reservation,
}

struct Draw {
    mesh: usize,
    instance: u32,
    ground: bool,
}

struct PendingMesh {
    mesh: Mesh,
    frame: FrameId,
}

struct PendingTexture {
    texture: Texture,
    frame: FrameId,
}

enum UploadTarget {
    Mesh(usize),
    Texture(usize),
}

struct StagedReservations {
    geometry: GeometryGrowthReservations,
    textures: Vec<Reservation>,
    buffers: Option<Reservation>,
}

impl StagedReservations {
    fn release_unused(self, memory: &mut GpuMemory) {
        self.geometry.release_unused(memory);
        for reservation in self.textures {
            memory.release_unused(reservation);
        }
        if let Some(reservation) = self.buffers {
            memory.release_unused(reservation);
        }
    }

    fn release_after(self, memory: &mut GpuMemory, after: GpuSerial) {
        self.geometry.release_after(memory, after);
        for reservation in self.textures {
            memory.release_after(reservation, after);
        }
        if let Some(reservation) = self.buffers {
            memory.release_after(reservation, after);
        }
    }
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
    geometry: StagedGeometryGrowth,
    textures: Vec<StagedTexture>,
    buffers: Option<StagedObjectBuffers>,
}

struct StagedObjectGrowth {
    instance_capacity: usize,
    material_capacity: usize,
    instance_size: u64,
    material_size: u64,
}

struct StagedObjectData {
    materials: Vec<Material>,
    instances: Vec<GpuInstance>,
    normal: Vec<Draw>,
    mirrored: Vec<Draw>,
    growth: Option<StagedObjectGrowth>,
}

pub(crate) struct GpuScene {
    index: SceneIndex,
    geometry: GeometryPool,
    meshes: Vec<MeshSpan>,
    textures: Vec<GpuTexture>,
    materials: Vec<Material>,
    instances: Vec<GpuInstance>,
    written_instances: usize,
    normal: Vec<Draw>,
    mirrored: Vec<Draw>,
    buffers: ObjectBuffers,
    grown: Option<ObjectBuffers>,
    objects_dirty: bool,
    textures_group: wgpu::BindGroup,
    uploads: UploadQueue,
    pending_meshes: HashMap<usize, PendingMesh>,
    pending_textures: HashMap<usize, PendingTexture>,
    updates: VecDeque<(FrameId, usize)>,
    uploaded_through: Option<FrameId>,
    logged_missing_slice: bool,
}

impl GpuScene {
    pub(crate) fn new(
        gpu: &Gpu,
        memory: &mut GpuMemory,
        layouts: &Layouts,
        defaults: &TextureDefaults,
    ) -> Result<Self, SceneError> {
        let geometry = GeometryPool::new(gpu, memory)?;
        let instance_size = size_of::<GpuInstance>() as u64;
        let material_size = size_of::<GpuMaterial>() as u64;
        let reservation = match memory.reserve(
            "scene",
            MemoryCategory::Scene,
            instance_size.saturating_add(material_size),
        ) {
            Ok(reservation) => reservation,
            Err(error) => {
                geometry.release_unused(memory);
                return Err(error.into());
            }
        };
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
            geometry.release_unused(memory);
            return Err(SceneError::DeviceLost);
        }
        if let Some(error) = scope_error {
            memory.release_unused(reservation);
            geometry.release_unused(memory);
            return Err(SceneError::Gpu(error.to_string()));
        }
        Ok(Self {
            index: SceneIndex::default(),
            geometry,
            meshes: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            instances: Vec::new(),
            written_instances: 0,
            normal: Vec::new(),
            mirrored: Vec::new(),
            buffers: ObjectBuffers {
                instances,
                materials,
                instance_capacity: 1,
                material_capacity: 1,
                bind_group,
                reservation,
            },
            grown: None,
            objects_dirty: false,
            textures_group,
            uploads: UploadQueue::default(),
            pending_meshes: HashMap::new(),
            pending_textures: HashMap::new(),
            updates: VecDeque::new(),
            uploaded_through: None,
            logged_missing_slice: false,
        })
    }

    pub(crate) fn apply(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        submissions: &mut Submissions,
        layouts: &Layouts,
        defaults: &TextureDefaults,
        frame: FrameId,
        changes: SceneChanges,
    ) -> Result<(), SceneError> {
        let limits = gpu.device.limits();
        self.index.check(&changes, &limits)?;

        let incoming_bytes = incoming_upload_bytes(&changes, limits.max_texture_dimension_2d)?;
        let pending = self.uploads.pending_bytes();
        if incoming_bytes > 0
            && !self.uploads.is_empty()
            && pending
                .checked_add(incoming_bytes)
                .is_none_or(|total| total > UploadProgress::MAX_PENDING_BYTES)
        {
            return Err(SceneError::UploadsFull {
                pending,
                bytes: incoming_bytes,
                limit: UploadProgress::MAX_PENDING_BYTES,
            });
        }

        let geometry_plan = self.geometry.plan_growth(&changes.meshes, limits.max_buffer_size)?;

        let mut next_index = self.index.clone();
        let committed = next_index.commit(&changes);

        let object_data = if changes.materials.is_empty() && changes.objects.is_empty() {
            None
        } else {
            let mut materials = self.materials.clone();
            for &(position, material) in &committed.materials {
                if let Some(slot) = materials.get_mut(position as usize) {
                    *slot = material;
                } else {
                    materials.push(material);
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
            let active = self.grown.as_ref().unwrap_or(&self.buffers);
            let growth = if instances.len() > active.instance_capacity
                || materials.len() > active.material_capacity
            {
                let instance_capacity = grown_capacity(
                    instances.len().max(active.instance_capacity),
                    limits.max_storage_buffer_binding_size,
                    size_of::<GpuInstance>(),
                );
                let material_capacity = grown_capacity(
                    materials.len().max(active.material_capacity),
                    limits.max_storage_buffer_binding_size,
                    size_of::<GpuMaterial>(),
                );
                let instance_size =
                    (instance_capacity as u64).saturating_mul(size_of::<GpuInstance>() as u64);
                let material_size =
                    (material_capacity as u64).saturating_mul(size_of::<GpuMaterial>() as u64);
                Some(StagedObjectGrowth {
                    instance_capacity,
                    material_capacity,
                    instance_size,
                    material_size,
                })
            } else {
                None
            };
            Some(StagedObjectData { materials, instances, normal, mirrored, growth })
        };

        let growth = object_data.as_ref().and_then(|data| data.growth.as_ref());
        let reservations = reserve_changes(
            memory,
            &geometry_plan,
            &changes,
            growth,
            limits.max_texture_dimension_2d,
        )?;

        let resources =
            match create_resources(gpu, layouts, &geometry_plan, &changes, &next_index, growth) {
                Ok(resources) => resources,
                Err(error) => {
                    reservations.release_after(memory, submissions.last_submitted());
                    return Err(error);
                }
            };

        self.geometry.commit_growth(
            gpu,
            memory,
            submissions,
            resources.geometry,
            reservations.geometry,
        );
        let last_submitted = submissions.last_submitted();

        self.index = next_index;
        let mesh_base = self.meshes.len();
        for (_, mesh) in &changes.meshes {
            self.meshes.push(self.geometry.allocate(&mesh.positions, &mesh.indices));
        }
        let texture_base = self.textures.len();
        let textures_added = !resources.textures.is_empty();
        for (texture, reservation) in resources.textures.into_iter().zip(reservations.textures) {
            self.textures.push(GpuTexture {
                slot: texture.slot,
                view: texture.view,
                texture: texture.texture,
                resident: false,
                reservation,
            });
        }
        if let Some(data) = object_data {
            self.materials = data.materials;
            self.instances = data.instances;
            self.normal.extend(data.normal);
            self.mirrored.extend(data.mirrored);
            self.objects_dirty = true;
            if let (Some(growth), Some(buffers), Some(reservation)) =
                (data.growth, resources.buffers, reservations.buffers)
                && let Some(old_grown) = self.grown.replace(ObjectBuffers {
                    instances: buffers.instances,
                    materials: buffers.materials,
                    instance_capacity: growth.instance_capacity,
                    material_capacity: growth.material_capacity,
                    bind_group: buffers.bind_group,
                    reservation,
                })
            {
                memory.release_after(old_grown.reservation, last_submitted);
            }
        }
        if textures_added {
            let views: Vec<(u32, &wgpu::TextureView)> =
                self.textures.iter().map(|texture| (texture.slot, &texture.view)).collect();
            self.textures_group = defaults.bind_group(&gpu.device, &layouts.textures, &views);
        }

        let pending_items = changes.meshes.len().saturating_add(changes.textures.len());
        self.updates.push_back((frame, pending_items));
        for (offset, (_, mesh)) in changes.meshes.into_iter().enumerate() {
            let position = mesh_base.saturating_add(offset);
            let shape = mesh_shape(&mesh);
            self.pending_meshes.insert(position, PendingMesh { mesh, frame });
            self.uploads.push(mesh_key(position), shape);
        }
        for (offset, (_, texture)) in changes.textures.into_iter().enumerate() {
            let position = texture_base.saturating_add(offset);
            let shape = texture_shape(&texture);
            self.pending_textures.insert(position, PendingTexture { texture, frame });
            self.uploads.push(texture_key(position), shape);
        }
        Ok(())
    }

    pub(crate) fn upload(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        submissions: &mut Submissions,
    ) -> UploadProgress {
        profiler::scope!("Scene.Upload");
        gpu.poll_now();
        memory.completed(submissions.completed());

        let mut object_write = None;
        if self.objects_dirty {
            let gpu_materials: Vec<GpuMaterial> = self
                .materials
                .iter()
                .map(|material| {
                    GpuMaterial::from_material(material, |id| self.resident_texture_slot(id))
                })
                .collect();
            let instance_bytes = bytemuck::cast_slice::<_, u8>(&self.instances).len() as u64;
            let material_bytes = bytemuck::cast_slice::<_, u8>(&gpu_materials).len() as u64;
            let total_bytes = instance_bytes.saturating_add(material_bytes);
            if total_bytes == 0 {
                self.written_instances = 0;
                self.objects_dirty = false;
            } else {
                if memory.available(MemoryCategory::SceneUploads) < total_bytes {
                    return self.progress();
                }
                let Ok(staging) =
                    memory.reserve("scene objects", MemoryCategory::SceneUploads, total_bytes)
                else {
                    return self.progress();
                };
                object_write = Some((gpu_materials, staging, total_bytes));
            }
        }

        let object_bytes = object_write.as_ref().map_or(0, |(_, _, bytes)| *bytes);
        let budget = UPLOAD_BYTES_PER_FRAME
            .saturating_sub(object_bytes)
            .min(memory.available(MemoryCategory::SceneUploads));
        let plan = self.uploads.plan(budget);
        let data_staging = if plan.bytes > 0 {
            match memory.reserve("scene upload", MemoryCategory::SceneUploads, plan.bytes) {
                Ok(staging) => Some(staging),
                Err(_) => {
                    if let Some((_, staging, _)) = object_write {
                        memory.release_unused(staging);
                    }
                    return self.progress();
                }
            }
        } else {
            None
        };

        let wrote_objects = object_write.is_some();
        if wrote_objects || !plan.writes.is_empty() {
            let scope = ErrorScope::push(&gpu.device);
            if let Some((gpu_materials, _, _)) = &object_write {
                let target = self.grown.as_ref().unwrap_or(&self.buffers);
                if !self.instances.is_empty() {
                    gpu.queue.write_buffer(
                        &target.instances,
                        0,
                        bytemuck::cast_slice(&self.instances),
                    );
                }
                if !gpu_materials.is_empty() {
                    gpu.queue.write_buffer(
                        &target.materials,
                        0,
                        bytemuck::cast_slice(gpu_materials),
                    );
                }
            }
            for write in &plan.writes {
                self.write_part(gpu, write);
            }
            let (serial, _) = submissions.submit(&gpu.queue, []);
            if let Some((_, staging, _)) = object_write {
                memory.release_after(staging, serial);
            }
            if let Some(staging) = data_staging {
                memory.release_after(staging, serial);
            }
            let scope_error = scope.pop();
            if gpu.lost.is_lost() {
                return self.progress();
            }
            if let Some(error) = scope_error {
                warn!(%error, "failed to upload scene data");
                if wrote_objects {
                    if let Some(grown) = self.grown.take() {
                        memory.release_after(grown.reservation, serial);
                    }
                    self.objects_dirty = false;
                }
                for key in self.uploads.discard(&plan) {
                    self.abort_item(key);
                }
                advance_updates(&mut self.updates, &mut self.uploaded_through, self.objects_dirty);
                return self.progress();
            }
            if wrote_objects {
                if let Some(grown) = self.grown.take() {
                    let old = mem::replace(&mut self.buffers, grown);
                    memory.release_after(old.reservation, serial);
                }
                self.written_instances = self.instances.len();
                self.objects_dirty = false;
            }
        }

        self.uploads.commit(&plan);
        for key in plan.finished {
            self.finish_item(key);
        }

        advance_updates(&mut self.updates, &mut self.uploaded_through, self.objects_dirty);
        self.progress()
    }

    pub(crate) fn release(self, memory: &mut GpuMemory, after: GpuSerial) {
        self.geometry.release(memory, after);
        for texture in self.textures {
            memory.release_after(texture.reservation, after);
        }
        memory.release_after(self.buffers.reservation, after);
        if let Some(grown) = self.grown {
            memory.release_after(grown.reservation, after);
        }
    }

    pub(crate) fn draw_depth(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        show_ground: bool,
    ) {
        pass.set_bind_group(1, &self.buffers.bind_group);
        pass.set_vertex_buffer(0, self.geometry.positions.slice(..));
        pass.set_index_buffer(self.geometry.indices.slice(..), wgpu::IndexFormat::Uint32);
        self.draw_groups(pass, pipelines, show_ground);
    }

    pub(crate) fn draw(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        show_ground: bool,
    ) {
        pass.set_bind_group(1, &self.buffers.bind_group);
        pass.set_bind_group(2, &self.textures_group);
        pass.set_vertex_buffer(0, self.geometry.positions.slice(..));
        pass.set_vertex_buffer(1, self.geometry.attributes.slice(..));
        pass.set_index_buffer(self.geometry.indices.slice(..), wgpu::IndexFormat::Uint32);
        self.draw_groups(pass, pipelines, show_ground);
    }

    fn draw_groups(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        show_ground: bool,
    ) {
        let groups = [(pipelines.normal, &self.normal), (pipelines.mirrored, &self.mirrored)];
        for (pipeline, draws) in groups {
            pass.set_pipeline(pipeline);
            for draw in draws.iter().filter(|draw| {
                (show_ground || !draw.ground) && (draw.instance as usize) < self.written_instances
            }) {
                let Some(span) = self.meshes.get(draw.mesh).filter(|span| span.resident) else {
                    continue;
                };
                let Ok(base_vertex) = i32::try_from(span.first_vertex) else {
                    continue;
                };
                let Some(end_index) = span.first_index.checked_add(span.index_count) else {
                    continue;
                };
                let Some(end_instance) = draw.instance.checked_add(1) else {
                    continue;
                };
                pass.draw_indexed(
                    span.first_index..end_index,
                    base_vertex,
                    draw.instance..end_instance,
                );
            }
        }
    }

    fn progress(&self) -> UploadProgress {
        UploadProgress {
            pending_bytes: self.uploads.pending_bytes(),
            uploaded_through: self.uploaded_through,
        }
    }

    fn resident_texture_slot(&self, texture: Option<TextureId>) -> u32 {
        let slot = self.index.texture_slot(texture);
        let Some(index) = slot.checked_sub(1) else {
            return 0;
        };
        if self.textures.get(index as usize).is_some_and(|entry| entry.resident) { slot } else { 0 }
    }

    fn write_part(&mut self, gpu: &Gpu, write: &PlannedWrite) {
        match (decode_key(write.item), &write.part) {
            (UploadTarget::Mesh(position), Part::Buffer { buffer, range }) => {
                let slice =
                    self.meshes.get(position).zip(self.pending_meshes.get(&position)).and_then(
                        |(span, pending)| {
                            let (target, base_offset, bytes) = match buffer {
                                0 => (
                                    &self.geometry.positions,
                                    u64::from(span.first_vertex).checked_mul(POSITION_STRIDE)?,
                                    bytemuck::cast_slice::<_, u8>(&pending.mesh.positions),
                                ),
                                1 => (
                                    &self.geometry.attributes,
                                    u64::from(span.first_vertex).checked_mul(ATTRIBUTE_STRIDE)?,
                                    bytemuck::cast_slice::<_, u8>(&pending.mesh.attributes),
                                ),
                                2 => (
                                    &self.geometry.indices,
                                    u64::from(span.first_index).checked_mul(INDEX_STRIDE)?,
                                    bytemuck::cast_slice::<_, u8>(&pending.mesh.indices),
                                ),
                                _ => return None,
                            };
                            let dst_offset = base_offset.checked_add(range.start)?;
                            let start = usize::try_from(range.start).ok()?;
                            let end = usize::try_from(range.end).ok()?;
                            Some((target, dst_offset, bytes.get(start..end)?))
                        },
                    );
                if let Some((target, dst_offset, data)) = slice {
                    gpu.queue.write_buffer(target, dst_offset, data);
                } else {
                    self.warn_missing_slice();
                }
            }
            (UploadTarget::Texture(position), Part::TextureRows { level, rows }) => {
                let slice =
                    self.textures.get(position).zip(self.pending_textures.get(&position)).and_then(
                        |(gpu_texture, pending)| {
                            let mip = pending.texture.levels.get(*level)?;
                            let row_bytes = usize::try_from(mip.bytes_per_row()).ok()?;
                            let start = usize::try_from(rows.start).ok()?.checked_mul(row_bytes)?;
                            let end = usize::try_from(rows.end).ok()?.checked_mul(row_bytes)?;
                            let data = mip.blocks.get(start..end)?;
                            let mip_level = u32::try_from(*level).ok()?;
                            let row_count = rows.end.saturating_sub(rows.start);
                            Some((&gpu_texture.texture, mip_level, mip, row_count, data))
                        },
                    );
                if let Some((target, mip_level, mip, row_count, data)) = slice {
                    gpu.queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: target,
                            mip_level,
                            origin: wgpu::Origin3d {
                                x: 0,
                                y: rows.start.saturating_mul(BLOCK_SIDE),
                                z: 0,
                            },
                            aspect: wgpu::TextureAspect::All,
                        },
                        data,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(mip.bytes_per_row()),
                            rows_per_image: None,
                        },
                        mip.row_extent(row_count),
                    );
                } else {
                    self.warn_missing_slice();
                }
            }
            _ => self.warn_missing_slice(),
        }
    }

    fn finish_item(&mut self, key: usize) {
        let frame = match decode_key(key) {
            UploadTarget::Mesh(position) => {
                if let Some(mesh) = self.meshes.get_mut(position) {
                    mesh.resident = true;
                }
                self.pending_meshes.remove(&position).map(|pending| pending.frame)
            }
            UploadTarget::Texture(position) => {
                if let Some(texture) = self.textures.get_mut(position) {
                    texture.resident = true;
                }
                self.objects_dirty = true;
                self.pending_textures.remove(&position).map(|pending| pending.frame)
            }
        };
        if let Some(frame) = frame {
            decrement_update(&mut self.updates, frame);
        }
    }

    fn abort_item(&mut self, key: usize) {
        let frame = match decode_key(key) {
            UploadTarget::Mesh(position) => {
                self.pending_meshes.remove(&position).map(|pending| pending.frame)
            }
            UploadTarget::Texture(position) => {
                self.pending_textures.remove(&position).map(|pending| pending.frame)
            }
        };
        if let Some(frame) = frame {
            decrement_update(&mut self.updates, frame);
        }
    }

    fn warn_missing_slice(&mut self) {
        if !self.logged_missing_slice {
            self.logged_missing_slice = true;
            warn!("skipped a scene upload write with an out-of-range slice");
        }
    }
}

fn mesh_key(position: usize) -> usize {
    position.saturating_mul(2)
}

fn texture_key(position: usize) -> usize {
    position.saturating_mul(2).saturating_add(1)
}

fn decode_key(key: usize) -> UploadTarget {
    if key.is_multiple_of(2) { UploadTarget::Mesh(key / 2) } else { UploadTarget::Texture(key / 2) }
}

fn mesh_shape(mesh: &Mesh) -> UploadShape {
    UploadShape::Buffers([
        bytemuck::cast_slice::<_, u8>(&mesh.positions).len() as u64,
        bytemuck::cast_slice::<_, u8>(&mesh.attributes).len() as u64,
        bytemuck::cast_slice::<_, u8>(&mesh.indices).len() as u64,
    ])
}

fn texture_shape(texture: &Texture) -> UploadShape {
    UploadShape::Texture(
        texture
            .levels
            .iter()
            .map(|level| LevelShape {
                bytes_per_row: u64::from(level.bytes_per_row()),
                rows: level.block_rows(),
            })
            .collect(),
    )
}

fn incoming_upload_bytes(
    changes: &SceneChanges,
    max_texture_dimension: u32,
) -> Result<u64, SceneError> {
    for (id, texture) in &changes.textures {
        if texture.checked_bytes(max_texture_dimension).is_none() {
            return Err(SceneError::Texture { texture: id.0 });
        }
    }
    Ok(changes.upload_bytes())
}

fn grown_capacity(needed: usize, max_binding_bytes: u64, stride: usize) -> usize {
    let grown = needed.checked_next_power_of_two().unwrap_or(needed).max(MIN_OBJECT_CAPACITY);
    let max_elements = usize::try_from(max_binding_bytes / stride as u64).unwrap_or(usize::MAX);
    grown.min(max_elements.max(needed))
}

fn reserve_changes(
    memory: &mut GpuMemory,
    geometry_plan: &GeometryGrowthPlan,
    changes: &SceneChanges,
    growth: Option<&StagedObjectGrowth>,
    max_texture_dimension: u32,
) -> Result<StagedReservations, SceneError> {
    let geometry = geometry_plan.reserve(memory)?;
    let mut staged = StagedReservations {
        geometry,
        textures: Vec::with_capacity(changes.textures.len()),
        buffers: None,
    };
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
    if let Some(growth) = growth {
        let total = growth.instance_size.saturating_add(growth.material_size);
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
    geometry_plan: &GeometryGrowthPlan,
    changes: &SceneChanges,
    next_index: &SceneIndex,
    growth: Option<&StagedObjectGrowth>,
) -> Result<StagedResources, SceneError> {
    let scope = ErrorScope::push(&gpu.device);
    let geometry = geometry_plan.create_buffers(&gpu.device);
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
    let buffers = growth.map(|growth| {
        let instances = create_buffer(
            &gpu.device,
            "scene instances",
            growth.instance_size,
            wgpu::BufferUsages::STORAGE,
        );
        let materials = create_buffer(
            &gpu.device,
            "scene materials",
            growth.material_size,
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
    Ok(StagedResources { geometry, textures, buffers })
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

fn decrement_update(updates: &mut VecDeque<(FrameId, usize)>, frame: FrameId) {
    if let Some((_, remaining)) =
        updates.iter_mut().find(|(update_frame, _)| *update_frame == frame)
    {
        *remaining = remaining.saturating_sub(1);
    }
}

fn advance_updates(
    updates: &mut VecDeque<(FrameId, usize)>,
    uploaded_through: &mut Option<FrameId>,
    objects_dirty: bool,
) {
    if !objects_dirty {
        while let Some(&(frame, 0)) = updates.front() {
            updates.pop_front();
            *uploaded_through = Some(frame);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advance_updates_stops_at_incomplete_or_dirty_frame() {
        let frame1 = FrameId::FIRST;
        let frame2 = frame1.next();
        let frame3 = frame2.next();
        let mut updates = VecDeque::from([(frame1, 1), (frame2, 2), (frame3, 0)]);
        let mut uploaded_through = None;

        decrement_update(&mut updates, frame1);
        advance_updates(&mut updates, &mut uploaded_through, true);
        assert_eq!(uploaded_through, None);
        assert_eq!(updates.len(), 3);

        advance_updates(&mut updates, &mut uploaded_through, false);
        assert_eq!(uploaded_through, Some(frame1));
        assert_eq!(updates, VecDeque::from([(frame2, 2), (frame3, 0)]));

        decrement_update(&mut updates, frame2);
        advance_updates(&mut updates, &mut uploaded_through, false);
        assert_eq!(uploaded_through, Some(frame1));
        assert_eq!(updates, VecDeque::from([(frame2, 1), (frame3, 0)]));

        decrement_update(&mut updates, frame2);
        advance_updates(&mut updates, &mut uploaded_through, false);
        assert_eq!(uploaded_through, Some(frame3));
        assert!(updates.is_empty());
    }
}
