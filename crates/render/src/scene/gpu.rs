use std::{
    collections::{HashMap, VecDeque},
    mem,
};

use bytemuck::{Pod, Zeroable};
use tracing::warn;

use super::{
    ATTRIBUTE_STRIDE, BLOCK_SIDE, GeometryGrowthPlan, GeometryGrowthReservations, GeometryPool,
    INDEX_STRIDE, LevelShape, Material, Mesh, MeshSpan, Mobility, POSITION_STRIDE, Part,
    PlannedWrite, SceneChanges, SceneError, SceneIndex, SceneObject, StagedGeometryGrowth, Texture,
    TextureDefaults, TextureId, UploadQueue, UploadShape, compute_bounds,
};
use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    frame::{FrameId, UploadProgress},
    memory::{GpuMemory, GpuSerial, MIB, MemoryCategory, Reservation, Submissions},
    pass::PassEncoder,
    passes::{
        culling::{
            CULL_MULTI_DRAW_COUNT, CULL_SHOW_GROUND, CULL_WORKGROUP_SIZE, CullFrameInput,
            CullParams, DRAW_COUNTS_BYTES, FLAG_DYNAMIC, FLAG_GROUND, FLAG_MIRRORED, FLAG_RESIDENT,
            GpuCullObject, GpuMeshSpan, INDIRECT_ARGS_SIZE, IndirectList, MAX_OBJECTS,
            VISIBILITY_BYTES, indirect_buffer_bytes, world_bounding_sphere,
        },
        shadows::{
            CascadeCullMode, SHADOW_CASCADES, SHADOW_DRAW_COUNTS_BYTES, ShadowCullParams,
            pack_cascade_modes, shadow_indirect_buffer_bytes,
        },
    },
    pipelines::{DrawPipelines, Layouts},
};

const UPLOAD_BYTES_PER_FRAME: u64 = 64 * MIB;
const MIN_OBJECT_CAPACITY: usize = 256;
const MIN_MESH_CAPACITY: usize = 64;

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
    occlusion_texture: u32,
    occlusion_strength: f32,
    reserved: u32,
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
            occlusion_texture: texture_slot(material.occlusion_texture),
            occlusion_strength: material.occlusion_strength,
            reserved: 0,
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

struct CullBuffers {
    visible_a: wgpu::Buffer,
    visible_b: wgpu::Buffer,
    draw_counts: wgpu::Buffer,
    shadow_draw_counts: wgpu::Buffer,
    params_p1: wgpu::Buffer,
    params_p2: wgpu::Buffer,
    shadow_params: wgpu::Buffer,
    shadow_dynamic_params: wgpu::Buffer,
    reservation: Reservation,
    parity: bool,
}

impl CullBuffers {
    fn new(gpu: &Gpu, memory: &mut GpuMemory) -> Result<Self, SceneError> {
        let params_size = size_of::<CullParams>() as u64;
        let shadow_params_size = size_of::<ShadowCullParams>() as u64;
        let total_bytes = VISIBILITY_BYTES
            .saturating_mul(2)
            .saturating_add(DRAW_COUNTS_BYTES)
            .saturating_add(SHADOW_DRAW_COUNTS_BYTES)
            .saturating_add(params_size.saturating_mul(2))
            .saturating_add(shadow_params_size.saturating_mul(2));
        let reservation = memory.reserve("scene culling", MemoryCategory::Scene, total_bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let visible_a = create_buffer(
            &gpu.device,
            "cull visible a",
            VISIBILITY_BYTES,
            wgpu::BufferUsages::STORAGE,
        );
        let visible_b = create_buffer(
            &gpu.device,
            "cull visible b",
            VISIBILITY_BYTES,
            wgpu::BufferUsages::STORAGE,
        );
        let draw_counts = create_buffer(
            &gpu.device,
            "cull draw counts",
            DRAW_COUNTS_BYTES,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
        );
        let shadow_draw_counts = create_buffer(
            &gpu.device,
            "shadow cull draw counts",
            SHADOW_DRAW_COUNTS_BYTES,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
        );
        let params_p1 = create_buffer(
            &gpu.device,
            "cull params phase1",
            params_size,
            wgpu::BufferUsages::UNIFORM,
        );
        let params_p2 = create_buffer(
            &gpu.device,
            "cull params phase2",
            params_size,
            wgpu::BufferUsages::UNIFORM,
        );
        let shadow_params = create_buffer(
            &gpu.device,
            "shadow cull params",
            shadow_params_size,
            wgpu::BufferUsages::UNIFORM,
        );
        let shadow_dynamic_params = create_buffer(
            &gpu.device,
            "shadow dynamic cull params",
            shadow_params_size,
            wgpu::BufferUsages::UNIFORM,
        );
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
            visible_a,
            visible_b,
            draw_counts,
            shadow_draw_counts,
            params_p1,
            params_p2,
            shadow_params,
            shadow_dynamic_params,
            reservation,
            parity: false,
        })
    }

    fn next_visible(&self) -> &wgpu::Buffer {
        if self.parity { &self.visible_a } else { &self.visible_b }
    }

    fn release_unused(self, memory: &mut GpuMemory) {
        memory.release_unused(self.reservation);
    }

    fn release(self, memory: &mut GpuMemory, after: GpuSerial) {
        memory.release_after(self.reservation, after);
    }
}

struct ObjectBuffers {
    instances: wgpu::Buffer,
    materials: wgpu::Buffer,
    cull_objects: wgpu::Buffer,
    mesh_spans: wgpu::Buffer,
    indirect_draws: wgpu::Buffer,
    shadow_indirect_draws: wgpu::Buffer,
    instance_capacity: usize,
    material_capacity: usize,
    mesh_capacity: usize,
    bind_group: wgpu::BindGroup,
    cull_p1_groups: [wgpu::BindGroup; 2],
    cull_p2_groups: [wgpu::BindGroup; 2],
    shadow_cull_group: wgpu::BindGroup,
    shadow_dynamic_cull_group: wgpu::BindGroup,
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
    cull_objects: wgpu::Buffer,
    mesh_spans: wgpu::Buffer,
    indirect_draws: wgpu::Buffer,
    shadow_indirect_draws: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    cull_p1_groups: [wgpu::BindGroup; 2],
    cull_p2_groups: [wgpu::BindGroup; 2],
    shadow_cull_group: wgpu::BindGroup,
    shadow_dynamic_cull_group: wgpu::BindGroup,
}

struct StagedResources {
    geometry: StagedGeometryGrowth,
    textures: Vec<StagedTexture>,
    buffers: Option<StagedObjectBuffers>,
}

struct StagedObjectGrowth {
    instance_capacity: usize,
    material_capacity: usize,
    mesh_capacity: usize,
    instance_size: u64,
    material_size: u64,
    cull_objects_size: u64,
    mesh_spans_size: u64,
    indirect_draws_size: u64,
    shadow_indirect_draws_size: u64,
}

impl StagedObjectGrowth {
    fn total_bytes(&self) -> u64 {
        self.instance_size
            .saturating_add(self.material_size)
            .saturating_add(self.cull_objects_size)
            .saturating_add(self.mesh_spans_size)
            .saturating_add(self.indirect_draws_size)
            .saturating_add(self.shadow_indirect_draws_size)
    }
}

struct StagedObjectData {
    materials: Vec<Material>,
    instances: Vec<GpuInstance>,
    cull_objects: Vec<GpuCullObject>,
    normal: Vec<Draw>,
    mirrored: Vec<Draw>,
    growth: Option<StagedObjectGrowth>,
}

pub(crate) struct GpuScene {
    index: SceneIndex,
    geometry: GeometryPool,
    meshes: Vec<MeshSpan>,
    gpu_meshes: Vec<GpuMeshSpan>,
    textures: Vec<GpuTexture>,
    materials: Vec<Material>,
    instances: Vec<GpuInstance>,
    cull_objects: Vec<GpuCullObject>,
    written_instances: usize,
    normal: Vec<Draw>,
    mirrored: Vec<Draw>,
    cull: CullBuffers,
    buffers: ObjectBuffers,
    grown: Option<ObjectBuffers>,
    objects_dirty: bool,
    static_shadow_revision: u64,
    static_shadow_dirty: bool,
    dynamic_count: u32,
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
        let cull = match CullBuffers::new(gpu, memory) {
            Ok(cull) => cull,
            Err(error) => {
                geometry.release_unused(memory);
                return Err(error);
            }
        };
        let instance_size = size_of::<GpuInstance>() as u64;
        let material_size = size_of::<GpuMaterial>() as u64;
        let cull_objects_size = size_of::<GpuCullObject>() as u64;
        let mesh_spans_size = size_of::<GpuMeshSpan>() as u64;
        let indirect_draws_size = indirect_buffer_bytes(1).unwrap_or(INDIRECT_ARGS_SIZE);
        let shadow_indirect_draws_size =
            shadow_indirect_buffer_bytes(1).unwrap_or(INDIRECT_ARGS_SIZE);
        let total_size = instance_size
            .saturating_add(material_size)
            .saturating_add(cull_objects_size)
            .saturating_add(mesh_spans_size)
            .saturating_add(indirect_draws_size)
            .saturating_add(shadow_indirect_draws_size);
        let reservation = match memory.reserve("scene", MemoryCategory::Scene, total_size) {
            Ok(reservation) => reservation,
            Err(error) => {
                cull.release_unused(memory);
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
        let cull_objects = create_buffer(
            &gpu.device,
            "scene cull objects",
            cull_objects_size,
            wgpu::BufferUsages::STORAGE,
        );
        let mesh_spans = create_buffer(
            &gpu.device,
            "scene mesh spans",
            mesh_spans_size,
            wgpu::BufferUsages::STORAGE,
        );
        let indirect_draws = create_buffer(
            &gpu.device,
            "scene indirect draws",
            indirect_draws_size,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
        );
        let shadow_indirect_draws = create_buffer(
            &gpu.device,
            "scene shadow indirect draws",
            shadow_indirect_draws_size,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
        );
        let bind_group = create_scene_bind_group(&gpu.device, layouts, &instances, &materials);
        let (cull_p1_groups, cull_p2_groups) = create_cull_bind_groups(
            &gpu.device,
            layouts,
            &cull,
            &cull_objects,
            &mesh_spans,
            &indirect_draws,
        );
        let (shadow_cull_group, shadow_dynamic_cull_group) = create_shadow_cull_bind_groups(
            &gpu.device,
            layouts,
            &cull,
            &cull_objects,
            &mesh_spans,
            &shadow_indirect_draws,
        );
        let textures_group = defaults.bind_group(&gpu.device, &layouts.textures, &[]);
        let scope_error = scope.pop();
        if gpu.lost.is_lost() {
            memory.release_unused(reservation);
            cull.release_unused(memory);
            geometry.release_unused(memory);
            return Err(SceneError::DeviceLost);
        }
        if let Some(error) = scope_error {
            memory.release_unused(reservation);
            cull.release_unused(memory);
            geometry.release_unused(memory);
            return Err(SceneError::Gpu(error.to_string()));
        }
        Ok(Self {
            index: SceneIndex::default(),
            geometry,
            meshes: Vec::new(),
            gpu_meshes: Vec::new(),
            textures: Vec::new(),
            materials: Vec::new(),
            instances: Vec::new(),
            cull_objects: Vec::new(),
            written_instances: 0,
            normal: Vec::new(),
            mirrored: Vec::new(),
            cull,
            buffers: ObjectBuffers {
                instances,
                materials,
                cull_objects,
                mesh_spans,
                indirect_draws,
                shadow_indirect_draws,
                instance_capacity: 1,
                material_capacity: 1,
                mesh_capacity: 1,
                bind_group,
                cull_p1_groups,
                cull_p2_groups,
                shadow_cull_group,
                shadow_dynamic_cull_group,
                reservation,
            },
            grown: None,
            objects_dirty: false,
            static_shadow_revision: 1,
            static_shadow_dirty: false,
            dynamic_count: 0,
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
        let total_objects = self
            .instances
            .len()
            .checked_add(changes.objects.len())
            .ok_or(SceneError::TooManyObjects { count: usize::MAX, max: MAX_OBJECTS })?;
        if total_objects > MAX_OBJECTS {
            return Err(SceneError::TooManyObjects { count: total_objects, max: MAX_OBJECTS });
        }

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

        let new_mesh_bounds: Vec<([f32; 3], f32)> =
            changes.meshes.iter().map(|(_, mesh)| compute_bounds(&mesh.positions)).collect();
        let total_meshes = self.meshes.len().saturating_add(changes.meshes.len());
        let object_data = if changes.meshes.is_empty()
            && changes.materials.is_empty()
            && changes.objects.is_empty()
        {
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
            let mut cull_objects = self.cull_objects.clone();
            cull_objects.reserve(changes.objects.len());
            let mut normal = Vec::new();
            let mut mirrored = Vec::new();
            for (offset, (object, &(mesh, material))) in
                changes.objects.iter().zip(&committed.objects).enumerate()
            {
                let instance =
                    u32::try_from(base_instance.saturating_add(offset)).unwrap_or(u32::MAX);
                instances.push(GpuInstance::from_object(object, mesh, material));
                let is_mirrored = object.transform.matrix3.determinant() < 0.0;
                let (bounds_center, bounds_radius, resident) =
                    if let Some(span) = self.meshes.get(mesh) {
                        (span.bounds_center, span.bounds_radius, span.resident)
                    } else if let Some(&(center, radius)) =
                        new_mesh_bounds.get(mesh.saturating_sub(self.meshes.len()))
                    {
                        (center, radius, false)
                    } else {
                        ([0.0; 3], 0.0, false)
                    };
                let mut flags = 0u32;
                if is_mirrored {
                    flags |= FLAG_MIRRORED;
                }
                if object.ground {
                    flags |= FLAG_GROUND;
                }
                if resident {
                    flags |= FLAG_RESIDENT;
                }
                if object.mobility == Mobility::Dynamic {
                    flags |= FLAG_DYNAMIC;
                }
                cull_objects.push(GpuCullObject {
                    world_bounds: world_bounding_sphere(
                        &object.transform,
                        bounds_center,
                        bounds_radius,
                    ),
                    instance_index: instance,
                    mesh_index: u32::try_from(mesh).unwrap_or(u32::MAX),
                    flags,
                    _pad: 0,
                });
                let draw = Draw { mesh, instance, ground: object.ground };
                if is_mirrored {
                    mirrored.push(draw);
                } else {
                    normal.push(draw);
                }
            }
            let active = self.grown.as_ref().unwrap_or(&self.buffers);
            let growth = if instances.len() > active.instance_capacity
                || materials.len() > active.material_capacity
                || total_meshes > active.mesh_capacity
            {
                let instance_capacity = grown_capacity(
                    instances.len().max(active.instance_capacity),
                    limits.max_storage_buffer_binding_size,
                    size_of::<GpuInstance>(),
                    MIN_OBJECT_CAPACITY,
                )
                .min(MAX_OBJECTS);
                let material_capacity = grown_capacity(
                    materials.len().max(active.material_capacity),
                    limits.max_storage_buffer_binding_size,
                    size_of::<GpuMaterial>(),
                    MIN_OBJECT_CAPACITY,
                );
                let mesh_capacity = grown_capacity(
                    total_meshes.max(active.mesh_capacity),
                    limits.max_storage_buffer_binding_size,
                    size_of::<GpuMeshSpan>(),
                    MIN_MESH_CAPACITY,
                );
                let instance_size =
                    (instance_capacity as u64).saturating_mul(size_of::<GpuInstance>() as u64);
                let material_size =
                    (material_capacity as u64).saturating_mul(size_of::<GpuMaterial>() as u64);
                let cull_objects_size =
                    (instance_capacity as u64).saturating_mul(size_of::<GpuCullObject>() as u64);
                let mesh_spans_size =
                    (mesh_capacity as u64).saturating_mul(size_of::<GpuMeshSpan>() as u64);
                let indirect_draws_size = indirect_buffer_bytes(instance_capacity)
                    .filter(|&bytes| bytes <= limits.max_storage_buffer_binding_size)
                    .ok_or(SceneError::TooLarge { buffer: "indirect" })?;
                let shadow_indirect_draws_size = shadow_indirect_buffer_bytes(instance_capacity)
                    .filter(|&bytes| bytes <= limits.max_storage_buffer_binding_size)
                    .ok_or(SceneError::TooLarge { buffer: "shadow indirect" })?;
                Some(StagedObjectGrowth {
                    instance_capacity,
                    material_capacity,
                    mesh_capacity,
                    instance_size,
                    material_size,
                    cull_objects_size,
                    mesh_spans_size,
                    indirect_draws_size,
                    shadow_indirect_draws_size,
                })
            } else {
                None
            };
            Some(StagedObjectData { materials, instances, cull_objects, normal, mirrored, growth })
        };

        let growth = object_data.as_ref().and_then(|data| data.growth.as_ref());
        let reservations = reserve_changes(
            memory,
            &geometry_plan,
            &changes,
            growth,
            limits.max_texture_dimension_2d,
        )?;

        let resources = match create_resources(
            gpu,
            layouts,
            &self.cull,
            &geometry_plan,
            &changes,
            &next_index,
            growth,
        ) {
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
            let span = self.geometry.allocate(&mesh.positions, &mesh.indices);
            self.gpu_meshes.push(gpu_mesh_span(&span));
            self.meshes.push(span);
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
        let has_static_changes = !changes.meshes.is_empty()
            || changes.objects.iter().any(|object| object.mobility == Mobility::Static);
        if has_static_changes {
            self.static_shadow_dirty = true;
        }
        if let Some(data) = object_data {
            self.materials = data.materials;
            self.instances = data.instances;
            self.cull_objects = data.cull_objects;
            self.normal.extend(data.normal);
            self.mirrored.extend(data.mirrored);
            self.objects_dirty = true;
            if let (Some(growth), Some(buffers), Some(reservation)) =
                (data.growth, resources.buffers, reservations.buffers)
                && let Some(old_grown) = self.grown.replace(ObjectBuffers {
                    instances: buffers.instances,
                    materials: buffers.materials,
                    cull_objects: buffers.cull_objects,
                    mesh_spans: buffers.mesh_spans,
                    indirect_draws: buffers.indirect_draws,
                    shadow_indirect_draws: buffers.shadow_indirect_draws,
                    instance_capacity: growth.instance_capacity,
                    material_capacity: growth.material_capacity,
                    mesh_capacity: growth.mesh_capacity,
                    bind_group: buffers.bind_group,
                    cull_p1_groups: buffers.cull_p1_groups,
                    cull_p2_groups: buffers.cull_p2_groups,
                    shadow_cull_group: buffers.shadow_cull_group,
                    shadow_dynamic_cull_group: buffers.shadow_dynamic_cull_group,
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
            let cull_bytes = bytemuck::cast_slice::<_, u8>(&self.cull_objects).len() as u64;
            let mesh_bytes = bytemuck::cast_slice::<_, u8>(&self.gpu_meshes).len() as u64;
            let total_bytes = instance_bytes
                .saturating_add(material_bytes)
                .saturating_add(cull_bytes)
                .saturating_add(mesh_bytes);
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
                if !self.cull_objects.is_empty() {
                    gpu.queue.write_buffer(
                        &target.cull_objects,
                        0,
                        bytemuck::cast_slice(&self.cull_objects),
                    );
                }
                if !self.gpu_meshes.is_empty() {
                    gpu.queue.write_buffer(
                        &target.mesh_spans,
                        0,
                        bytemuck::cast_slice(&self.gpu_meshes),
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
                if mem::take(&mut self.static_shadow_dirty) {
                    self.static_shadow_revision = self.static_shadow_revision.wrapping_add(1);
                }
                self.dynamic_count = u32::try_from(
                    self.cull_objects
                        .iter()
                        .take(self.written_instances)
                        .filter(|object| {
                            object.flags & (FLAG_DYNAMIC | FLAG_RESIDENT)
                                == (FLAG_DYNAMIC | FLAG_RESIDENT)
                        })
                        .count(),
                )
                .unwrap_or(u32::MAX);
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
        self.cull.release(memory, after);
        for texture in self.textures {
            memory.release_after(texture.reservation, after);
        }
        memory.release_after(self.buffers.reservation, after);
        if let Some(grown) = self.grown {
            memory.release_after(grown.reservation, after);
        }
    }

    pub(crate) fn object_count(&self) -> u32 {
        u32::try_from(self.written_instances).unwrap_or(0)
    }

    pub(crate) fn static_shadow_revision(&self) -> u64 {
        self.static_shadow_revision
    }

    pub(crate) fn has_dynamic_objects(&self) -> bool {
        self.dynamic_count > 0
    }

    pub(crate) fn prepare_cull(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        camera: &Camera,
        aspect: f32,
        hiz_width: u32,
        hiz_height: u32,
        hiz_mips: u32,
        show_ground: bool,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        let list_stride = u32::try_from(self.buffers.instance_capacity).unwrap_or(1);
        let (phase1, phase2) = CullParams::pair(&CullFrameInput {
            camera,
            aspect,
            hiz_width,
            hiz_height,
            hiz_mips,
            object_count: count,
            list_stride,
            show_ground,
            multi_draw_count: gpu.capabilities.multi_draw_indirect_count,
        });
        gpu.queue.write_buffer(&self.cull.params_p1, 0, bytemuck::bytes_of(&phase1));
        gpu.queue.write_buffer(&self.cull.params_p2, 0, bytemuck::bytes_of(&phase2));
        encoder.clear_buffer(&self.cull.draw_counts, 0, None);
        encoder.clear_buffer(self.cull.next_visible(), 0, None);
    }

    pub(crate) fn encode_cull_phase1(
        &self,
        pass: &mut wgpu::ComputePass<'_>,
        pipeline: &wgpu::ComputePipeline,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.buffers.cull_p1_groups[usize::from(self.cull.parity)], &[]);
        pass.dispatch_workgroups(count.div_ceil(CULL_WORKGROUP_SIZE), 1, 1);
    }

    pub(crate) fn encode_cull_phase2(
        &self,
        pass: &mut wgpu::ComputePass<'_>,
        pipeline: &wgpu::ComputePipeline,
        hiz_group: &wgpu::BindGroup,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.buffers.cull_p2_groups[usize::from(self.cull.parity)], &[]);
        pass.set_bind_group(1, hiz_group, &[]);
        pass.dispatch_workgroups(count.div_ceil(CULL_WORKGROUP_SIZE), 1, 1);
    }

    pub(crate) fn prepare_shadow_cull(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        planes: &[[[f32; 4]; 6]; SHADOW_CASCADES],
        texel_sizes: [f32; SHADOW_CASCADES],
        show_ground: bool,
        cascade_modes: [CascadeCullMode; SHADOW_CASCADES],
    ) {
        self.write_shadow_cull_params(
            gpu,
            encoder,
            (&self.cull.shadow_params, cascade_modes),
            planes,
            texel_sizes,
            show_ground,
        );
    }

    pub(crate) fn prepare_shadow_dynamic_cull(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        planes: &[[[f32; 4]; 6]; SHADOW_CASCADES],
        texel_sizes: [f32; SHADOW_CASCADES],
        show_ground: bool,
        cascade_modes: [CascadeCullMode; SHADOW_CASCADES],
    ) {
        self.write_shadow_cull_params(
            gpu,
            encoder,
            (&self.cull.shadow_dynamic_params, cascade_modes),
            planes,
            texel_sizes,
            show_ground,
        );
    }

    pub(crate) fn encode_shadow_cull(
        &self,
        pass: &mut wgpu::ComputePass<'_>,
        pipeline: &wgpu::ComputePipeline,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.buffers.shadow_cull_group, &[]);
        pass.dispatch_workgroups(count.div_ceil(CULL_WORKGROUP_SIZE), 1, 1);
    }

    pub(crate) fn encode_shadow_dynamic_cull(
        &self,
        pass: &mut wgpu::ComputePass<'_>,
        pipeline: &wgpu::ComputePipeline,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.buffers.shadow_dynamic_cull_group, &[]);
        pass.dispatch_workgroups(count.div_ceil(CULL_WORKGROUP_SIZE), 1, 1);
    }

    fn write_shadow_cull_params(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        (buffer, cascade_modes): (&wgpu::Buffer, [CascadeCullMode; SHADOW_CASCADES]),
        planes: &[[[f32; 4]; 6]; SHADOW_CASCADES],
        texel_sizes: [f32; SHADOW_CASCADES],
        show_ground: bool,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        let list_stride = u32::try_from(self.buffers.instance_capacity).unwrap_or(1);
        let mut flags = 0u32;
        if show_ground {
            flags |= CULL_SHOW_GROUND;
        }
        if gpu.capabilities.multi_draw_indirect_count {
            flags |= CULL_MULTI_DRAW_COUNT;
        }
        let params = ShadowCullParams {
            planes: *planes,
            texel_sizes,
            object_count: count,
            list_stride,
            flags,
            cascade_modes: pack_cascade_modes(cascade_modes),
        };
        gpu.queue.write_buffer(buffer, 0, bytemuck::bytes_of(&params));
        encoder.clear_buffer(&self.cull.shadow_draw_counts, 0, None);
    }

    pub(crate) fn draw_shadow_indirect(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        cascade: usize,
        multi_draw_count: bool,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        pass.set_bind_group(1, &self.buffers.bind_group);
        pass.set_vertex_buffer(0, self.geometry.positions.slice(..));
        pass.set_index_buffer(self.geometry.indices.slice(..), wgpu::IndexFormat::Uint32);
        let list_stride = u64::try_from(self.buffers.instance_capacity).unwrap_or(1);
        let normal_list = (cascade * 2) as u64;
        let mirrored_list = normal_list + 1;
        for (pipeline, list) in
            [(pipelines.normal, normal_list), (pipelines.mirrored, mirrored_list)]
        {
            pass.set_pipeline(pipeline);
            let base_offset = list * list_stride * INDIRECT_ARGS_SIZE;
            if multi_draw_count {
                pass.multi_draw_indexed_indirect_count(
                    &self.buffers.shadow_indirect_draws,
                    base_offset,
                    &self.cull.shadow_draw_counts,
                    list * size_of::<u32>() as u64,
                    count,
                );
            } else {
                for index in 0..count {
                    let offset = base_offset
                        .saturating_add(u64::from(index).saturating_mul(INDIRECT_ARGS_SIZE));
                    pass.draw_indexed_indirect(&self.buffers.shadow_indirect_draws, offset);
                }
            }
        }
    }

    pub(crate) fn draw_depth_indirect(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        normal_list: IndirectList,
        mirrored_list: IndirectList,
        multi_draw_count: bool,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        pass.set_bind_group(1, &self.buffers.bind_group);
        pass.set_vertex_buffer(0, self.geometry.positions.slice(..));
        pass.set_vertex_buffer(1, self.geometry.attributes.slice(..));
        pass.set_index_buffer(self.geometry.indices.slice(..), wgpu::IndexFormat::Uint32);
        self.draw_indirect_groups(
            pass,
            pipelines,
            normal_list,
            mirrored_list,
            count,
            multi_draw_count,
        );
    }

    pub(crate) fn draw_opaque_indirect(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        multi_draw_count: bool,
    ) {
        let count = self.object_count();
        if count == 0 {
            return;
        }
        pass.set_bind_group(1, &self.buffers.bind_group);
        pass.set_bind_group(2, &self.textures_group);
        pass.set_vertex_buffer(0, self.geometry.positions.slice(..));
        pass.set_vertex_buffer(1, self.geometry.attributes.slice(..));
        pass.set_index_buffer(self.geometry.indices.slice(..), wgpu::IndexFormat::Uint32);
        self.draw_indirect_groups(
            pass,
            pipelines,
            IndirectList::OpaqueNormal,
            IndirectList::OpaqueMirrored,
            count,
            multi_draw_count,
        );
    }

    pub(crate) fn swap_visibility(&mut self) {
        if self.object_count() > 0 {
            self.cull.parity = !self.cull.parity;
        }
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

    fn draw_indirect_groups(
        &self,
        pass: &mut PassEncoder<'_>,
        pipelines: DrawPipelines<'_>,
        normal_list: IndirectList,
        mirrored_list: IndirectList,
        count: u32,
        multi_draw_count: bool,
    ) {
        let list_stride = u32::try_from(self.buffers.instance_capacity).unwrap_or(1);
        let groups = [(pipelines.normal, normal_list), (pipelines.mirrored, mirrored_list)];
        for (pipeline, list) in groups {
            pass.set_pipeline(pipeline);
            let base_offset = list.draws_offset(list_stride);
            if multi_draw_count {
                pass.multi_draw_indexed_indirect_count(
                    &self.buffers.indirect_draws,
                    base_offset,
                    &self.cull.draw_counts,
                    list.count_offset(),
                    count,
                );
            } else {
                for index in 0..count {
                    let offset = base_offset
                        .saturating_add(u64::from(index).saturating_mul(INDIRECT_ARGS_SIZE));
                    pass.draw_indexed_indirect(&self.buffers.indirect_draws, offset);
                }
            }
        }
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
                let slice = self
                    .textures
                    .get(position)
                    .zip(self.pending_textures.get(&position))
                    .and_then(|(gpu_texture, pending)| {
                        let mip = pending.texture.levels.get(*level)?;
                        let bytes_per_row = mip.bytes_per_row(pending.texture.format);
                        let row_bytes = usize::try_from(bytes_per_row).ok()?;
                        let start = usize::try_from(rows.start).ok()?.checked_mul(row_bytes)?;
                        let end = usize::try_from(rows.end).ok()?.checked_mul(row_bytes)?;
                        let data = mip.blocks.get(start..end)?;
                        let mip_level = u32::try_from(*level).ok()?;
                        let row_count = rows.end.saturating_sub(rows.start);
                        Some((&gpu_texture.texture, mip_level, mip, bytes_per_row, row_count, data))
                    });
                if let Some((target, mip_level, mip, bytes_per_row, row_count, data)) = slice {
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
                            bytes_per_row: Some(bytes_per_row),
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
                if let Some(gpu_mesh) = self.gpu_meshes.get_mut(position) {
                    gpu_mesh.resident = 1;
                }
                let mesh_index = u32::try_from(position).unwrap_or(u32::MAX);
                for object in &mut self.cull_objects {
                    if object.mesh_index == mesh_index {
                        object.flags |= FLAG_RESIDENT;
                    }
                }
                self.objects_dirty = true;
                self.static_shadow_dirty = true;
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
                bytes_per_row: u64::from(level.bytes_per_row(texture.format)),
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

fn grown_capacity(needed: usize, max_binding_bytes: u64, stride: usize, min_cap: usize) -> usize {
    let grown = needed.checked_next_power_of_two().unwrap_or(needed).max(min_cap);
    let max_elements = usize::try_from(max_binding_bytes / stride as u64).unwrap_or(usize::MAX);
    grown.min(max_elements.max(needed))
}

fn gpu_mesh_span(span: &MeshSpan) -> GpuMeshSpan {
    GpuMeshSpan {
        first_index: span.first_index,
        index_count: span.index_count,
        first_vertex: i32::try_from(span.first_vertex).unwrap_or(0),
        resident: u32::from(span.resident),
        bounds_center: span.bounds_center,
        bounds_radius: span.bounds_radius,
    }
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
        match memory.reserve("scene", MemoryCategory::Scene, growth.total_bytes()) {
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
    cull: &CullBuffers,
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
        let cull_objects = create_buffer(
            &gpu.device,
            "scene cull objects",
            growth.cull_objects_size,
            wgpu::BufferUsages::STORAGE,
        );
        let mesh_spans = create_buffer(
            &gpu.device,
            "scene mesh spans",
            growth.mesh_spans_size,
            wgpu::BufferUsages::STORAGE,
        );
        let indirect_draws = create_buffer(
            &gpu.device,
            "scene indirect draws",
            growth.indirect_draws_size,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
        );
        let shadow_indirect_draws = create_buffer(
            &gpu.device,
            "scene shadow indirect draws",
            growth.shadow_indirect_draws_size,
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
        );
        let bind_group = create_scene_bind_group(&gpu.device, layouts, &instances, &materials);
        let (cull_p1_groups, cull_p2_groups) = create_cull_bind_groups(
            &gpu.device,
            layouts,
            cull,
            &cull_objects,
            &mesh_spans,
            &indirect_draws,
        );
        let (shadow_cull_group, shadow_dynamic_cull_group) = create_shadow_cull_bind_groups(
            &gpu.device,
            layouts,
            cull,
            &cull_objects,
            &mesh_spans,
            &shadow_indirect_draws,
        );
        StagedObjectBuffers {
            instances,
            materials,
            cull_objects,
            mesh_spans,
            indirect_draws,
            shadow_indirect_draws,
            bind_group,
            cull_p1_groups,
            cull_p2_groups,
            shadow_cull_group,
            shadow_dynamic_cull_group,
        }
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

fn create_cull_bind_groups(
    device: &wgpu::Device,
    layouts: &Layouts,
    cull: &CullBuffers,
    cull_objects: &wgpu::Buffer,
    mesh_spans: &wgpu::Buffer,
    indirect_draws: &wgpu::Buffer,
) -> ([wgpu::BindGroup; 2], [wgpu::BindGroup; 2]) {
    let make = |label, params: &wgpu::Buffer, prev: &wgpu::Buffer, next: &wgpu::Buffer| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &layouts.cull,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: cull_objects.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: mesh_spans.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 3, resource: prev.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 4, resource: next.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 5, resource: indirect_draws.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 6, resource: cull.draw_counts.as_entire_binding() },
            ],
        })
    };
    let p1 = [
        make("cull p1 a", &cull.params_p1, &cull.visible_a, &cull.visible_b),
        make("cull p1 b", &cull.params_p1, &cull.visible_b, &cull.visible_a),
    ];
    let p2 = [
        make("cull p2 a", &cull.params_p2, &cull.visible_a, &cull.visible_b),
        make("cull p2 b", &cull.params_p2, &cull.visible_b, &cull.visible_a),
    ];
    (p1, p2)
}

fn create_shadow_cull_bind_groups(
    device: &wgpu::Device,
    layouts: &Layouts,
    cull: &CullBuffers,
    cull_objects: &wgpu::Buffer,
    mesh_spans: &wgpu::Buffer,
    shadow_indirect_draws: &wgpu::Buffer,
) -> (wgpu::BindGroup, wgpu::BindGroup) {
    let make = |label, params: &wgpu::Buffer| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &layouts.shadow_cull,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: cull_objects.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: mesh_spans.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: shadow_indirect_draws.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: cull.shadow_draw_counts.as_entire_binding(),
                },
            ],
        })
    };
    (
        make("shadow cull", &cull.shadow_params),
        make("shadow dynamic cull", &cull.shadow_dynamic_params),
    )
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
