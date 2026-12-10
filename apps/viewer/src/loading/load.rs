use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{self, Path},
    time::Instant,
};

use assets::{
    AlphaMode, Camera, CancelToken, CompiledMesh, CompiledPrimitive, CompiledView,
    CompiledWorldNode, CpuBudget, ImportError, Job, Loaded, LoadedCompiledMap, MapFile,
    ModelImport, NodeMaterial, NodeObject, NodeTexture, ProductKey, ProductKind, Reservation,
    SceneId, SubmitError, TextureJob, TextureKind, VertexAttributes,
};
use glam::{Mat4, Vec3};
use render::{
    FrameId, Material, MaterialId, SceneChanges, SceneError, SceneUpdate, UploadProgress,
};
use tracing::{error, info, warn};
use world::World;

use crate::{
    scene::{ModelParts, SceneAssembly, SkippedObject},
    views::{self, MAX_VIEWS, View},
};

const MAX_MERGE_BYTES: u64 = 64 << 20;
const MAX_FAILED_ERRORS: usize = 256;
const MAX_SKIPPED_REASONS: usize = 8;
const MAX_COMPILED_STRING_BYTES: usize = 4096;

enum BatchTexture {
    Job(TextureJob),
    Cached(ProductKey),
}

struct Batch {
    changes: SceneChanges,
    bytes: u64,
    reservations: Vec<Reservation>,
    textures: Vec<BatchTexture>,
}

struct PendingMaterial {
    base_color: [f32; 4],
    metallic: f32,
    roughness: f32,
    normal_scale: f32,
    occlusion_strength: f32,
    alpha_mode: AlphaMode,
    base_color_job: Option<TextureJob>,
    normal_job: Option<TextureJob>,
    roughness_metallic_job: Option<TextureJob>,
    occlusion_job: Option<TextureJob>,
}

#[derive(Default)]
struct CompileCollector {
    meshes: Vec<CompiledMesh>,
    materials: Vec<PendingMaterial>,
    default_material: Option<u32>,
    objects: Vec<NodeObject>,
    texture_keys: HashMap<TextureJob, (ProductKey, TextureKind)>,
    bounds: Option<(Vec3, Vec3)>,
    reservations: Vec<Reservation>,
}

impl CompileCollector {
    fn add_model(&mut self, import: &ModelImport) {
        let mut material_map = Vec::with_capacity(import.materials.len());
        for (index, material) in import.materials.iter().enumerate() {
            if matches!(material.alpha_mode, AlphaMode::Blend) {
                material_map.push(None);
                continue;
            }
            let Ok(mapped) = u32::try_from(self.materials.len()) else {
                material_map.push(None);
                continue;
            };
            let slot_textures = import.material_textures.get(index);
            self.materials.push(PendingMaterial {
                base_color: sanitize_color(material.base_color_factor),
                metallic: clamp_unit(material.metallic_factor),
                roughness: clamp_roughness(material.roughness_factor),
                normal_scale: if material.normal_scale.is_finite() {
                    material.normal_scale
                } else {
                    1.0
                },
                occlusion_strength: clamp_unit(material.occlusion_strength),
                alpha_mode: sanitize_alpha_mode(material.alpha_mode),
                base_color_job: resolve_job(
                    &import.textures,
                    slot_textures.and_then(|t| t.base_color),
                ),
                normal_job: resolve_job(&import.textures, slot_textures.and_then(|t| t.normal)),
                roughness_metallic_job: resolve_job(
                    &import.textures,
                    slot_textures.and_then(|t| t.roughness_metallic),
                ),
                occlusion_job: resolve_job(
                    &import.textures,
                    slot_textures.and_then(|t| t.occlusion),
                ),
            });
            material_map.push(Some(mapped));
        }

        let mut mesh_refs = Vec::with_capacity(import.model.meshes.len());
        for mesh in &import.model.meshes {
            let mut primitive_refs = Vec::with_capacity(mesh.primitives.len());
            for primitive in &mesh.primitives {
                let material_index = match primitive.material {
                    None => match self.ensure_default_material() {
                        Some(index) => index,
                        None => continue,
                    },
                    Some(index) => match material_map.get(index).copied().flatten() {
                        Some(mapped) => mapped,
                        None => continue,
                    },
                };
                let Ok(mesh_index) = u32::try_from(self.meshes.len()) else {
                    continue;
                };
                self.meshes.push(CompiledMesh {
                    name: mesh.name.clone(),
                    primitives: vec![CompiledPrimitive {
                        positions: primitive.positions.clone(),
                        attributes: primitive.attributes.clone(),
                        indices: primitive.indices.clone(),
                        material: Some(material_index as usize),
                    }],
                    min: mesh.min,
                    max: mesh.max,
                });
                primitive_refs.push((mesh_index, material_index, mesh.min, mesh.max));
            }
            mesh_refs.push(primitive_refs);
        }

        for instance in &import.model.instances {
            if !valid_transform(instance.world) {
                continue;
            }
            let Some(primitive_refs) = mesh_refs.get(instance.mesh) else {
                continue;
            };
            for &(mesh_index, material_index, min, max) in primitive_refs {
                self.objects.push(NodeObject {
                    mesh: mesh_index,
                    material: material_index,
                    transform: instance.world,
                    mirrored: instance.mirrored,
                });
                self.expand_bounds(instance.world, min, max);
            }
        }
    }

    fn add_texture(&mut self, job: &TextureJob, key: Option<ProductKey>) {
        if let Some(key) = key {
            self.texture_keys.insert(job.clone(), (key, job.kind()));
        }
    }

    fn ensure_default_material(&mut self) -> Option<u32> {
        if let Some(index) = self.default_material {
            return Some(index);
        }
        let index = u32::try_from(self.materials.len()).ok()?;
        self.materials.push(PendingMaterial {
            base_color: [1.0, 1.0, 1.0, 1.0],
            metallic: 1.0,
            roughness: 1.0,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            alpha_mode: AlphaMode::Opaque,
            base_color_job: None,
            normal_job: None,
            roughness_metallic_job: None,
            occlusion_job: None,
        });
        self.default_material = Some(index);
        Some(index)
    }

    fn expand_bounds(&mut self, transform: Mat4, min: [f32; 3], max: [f32; 3]) {
        for xi in 0..2 {
            let x = if xi == 0 { min[0] } else { max[0] };
            for yi in 0..2 {
                let y = if yi == 0 { min[1] } else { max[1] };
                for zi in 0..2 {
                    let z = if zi == 0 { min[2] } else { max[2] };
                    let point = transform.transform_point3(Vec3::new(x, y, z));
                    if !point.is_finite() {
                        continue;
                    }
                    self.bounds = Some(match self.bounds {
                        Some((low, high)) => (low.min(point), high.max(point)),
                        None => (point, point),
                    });
                }
            }
        }
    }

    fn finish(self) -> (CompiledWorldNode, [f32; 3], [f32; 3], Vec<Reservation>) {
        let mut textures = Vec::new();
        let mut texture_index_by_entry: HashMap<NodeTexture, u32> = HashMap::new();
        let mut resolve_texture = |job: Option<TextureJob>| -> Option<u32> {
            let job = job?;
            let &(key, kind) = self.texture_keys.get(&job)?;
            let entry = NodeTexture { key, kind };
            if let Some(&index) = texture_index_by_entry.get(&entry) {
                return Some(index);
            }
            let index = u32::try_from(textures.len()).ok()?;
            textures.push(entry);
            texture_index_by_entry.insert(entry, index);
            Some(index)
        };

        let materials = self
            .materials
            .into_iter()
            .map(|material| NodeMaterial {
                base_color: material.base_color,
                metallic: material.metallic,
                roughness: material.roughness,
                normal_scale: material.normal_scale,
                occlusion_strength: material.occlusion_strength,
                alpha_mode: material.alpha_mode,
                base_color_texture: resolve_texture(material.base_color_job),
                normal_texture: resolve_texture(material.normal_job),
                roughness_metallic_texture: resolve_texture(material.roughness_metallic_job),
                occlusion_texture: resolve_texture(material.occlusion_job),
            })
            .collect();

        let (bounds_min, bounds_max) = match self.bounds {
            Some((low, high)) => (low.to_array(), high.to_array()),
            None => ([0.0; 3], [0.0; 3]),
        };
        let node =
            CompiledWorldNode { meshes: self.meshes, textures, materials, objects: self.objects };
        (node, bounds_min, bounds_max, self.reservations)
    }
}

pub struct SceneLoad {
    id: SceneId,
    cancel: CancelToken,
    file: MapFile,
    assembly: SceneAssembly,
    model_views: Vec<Vec<View>>,
    model_dropped: Vec<usize>,
    compiled_views: Vec<View>,
    from_compiled: bool,
    budget: CpuBudget,
    collector: Option<CompileCollector>,
    save_reservations: Vec<Reservation>,
    kept_products: HashSet<(ProductKind, ProductKey)>,
    submitted: usize,
    outstanding: usize,
    loaded: usize,
    queue: VecDeque<Batch>,
    in_flight: Option<(FrameId, Vec<BatchTexture>)>,
    last_sent: Option<FrameId>,
    failed: Vec<String>,
    failed_overflow: usize,
    started: Instant,
    done_logged: bool,
}

impl SceneLoad {
    pub fn start(
        id: SceneId,
        file: MapFile,
        budget: CpuBudget,
        world: &mut World,
        mut submit: impl FnMut(SceneId, &CancelToken, Job) -> Result<(), SubmitError>,
    ) -> Self {
        *world = World::default();
        let cancel = CancelToken::new();
        let model_count = file.models.len();
        let mut load = Self {
            id,
            cancel,
            file,
            assembly: SceneAssembly::new(),
            model_views: vec![Vec::new(); model_count],
            model_dropped: vec![0; model_count],
            compiled_views: Vec::new(),
            from_compiled: false,
            budget,
            collector: None,
            save_reservations: Vec::new(),
            kept_products: HashSet::new(),
            submitted: 0,
            outstanding: 0,
            loaded: 0,
            queue: VecDeque::new(),
            in_flight: None,
            last_sent: None,
            failed: Vec::new(),
            failed_overflow: 0,
            started: Instant::now(),
            done_logged: false,
        };
        let job = Job::CompiledMap { file: load.file.clone() };
        match submit(load.id, &load.cancel, job) {
            Ok(()) => {
                load.submitted = load.submitted.saturating_add(1);
                load.outstanding = load.outstanding.saturating_add(1);
            }
            Err(error) => {
                error!(map = %load.file.name, %error, "failed to submit compiled map lookup");
                load.record_error(error.to_string());
            }
        }
        load
    }

    pub fn handle(
        &mut self,
        loaded: Loaded,
        world: &mut World,
        mut submit: impl FnMut(SceneId, &CancelToken, Job) -> Result<(), SubmitError>,
    ) {
        let scene = match &loaded {
            Loaded::Model { scene, .. }
            | Loaded::Texture { scene, .. }
            | Loaded::CompiledMap { scene, .. }
            | Loaded::CachedTexture { scene, .. }
            | Loaded::CompiledMapSaved { scene, .. } => *scene,
        };
        if scene != self.id {
            return;
        }
        let loaded = match loaded {
            Loaded::CompiledMapSaved { products, .. } => {
                self.kept_products.extend(products);
                self.save_reservations.clear();
                return;
            }
            other => other,
        };
        self.outstanding = self.outstanding.saturating_sub(1);
        match loaded {
            Loaded::CompiledMap { result: Ok(Some(compiled)), .. } => {
                self.handle_compiled_hit(compiled, world, &mut submit);
            }
            Loaded::CompiledMap { result: Err(ImportError::Canceled), .. } => {}
            Loaded::CompiledMap { result: Ok(None), .. } => {
                self.start_source_import(&mut submit);
            }
            Loaded::CompiledMap { result: Err(error), .. } => {
                warn!(map = %self.file.name, %error, "failed to load compiled map");
                self.start_source_import(&mut submit);
            }
            Loaded::Model { path, result: Ok(import), .. } => {
                self.loaded = self.loaded.saturating_add(1);
                self.record_model_views(&path, &import.model.cameras);
                self.collect_model(&import);
                match self.assembly.add_model(world, ModelParts::from(&import)) {
                    Ok(model_changes) => {
                        if !model_changes.skipped.is_empty() {
                            info!(
                                map = %self.file.name,
                                model = %model_path(&self.file.root, &path),
                                skipped = %skipped_summary(&model_changes.skipped),
                                "skipped objects"
                            );
                        }
                        for job in model_changes.texture_jobs {
                            match submit(self.id, &self.cancel, Job::Texture(job.clone())) {
                                Ok(()) => {
                                    self.submitted = self.submitted.saturating_add(1);
                                    self.outstanding = self.outstanding.saturating_add(1);
                                }
                                Err(error) => {
                                    error!(?job, %error, "failed to submit texture");
                                    self.record_error(error.to_string());
                                    let fix = self.assembly.fail_texture(&job);
                                    self.push_if_non_empty(fix, Vec::new(), Vec::new());
                                }
                            }
                        }
                        self.push_if_non_empty(
                            model_changes.changes,
                            vec![import.reservation],
                            Vec::new(),
                        );
                    }
                    Err(error) => {
                        let model = model_path(&self.file.root, &path);
                        error!(map = %self.file.name, %model, %error, "failed to assemble model");
                        self.record_error(format!("{model}: {error}"));
                    }
                }
            }
            Loaded::Model { result: Err(ImportError::Canceled), .. }
            | Loaded::Texture { result: Err(ImportError::Canceled), .. }
            | Loaded::CachedTexture { result: Err(ImportError::Canceled), .. } => {}
            Loaded::Model { path, result: Err(error), .. } => {
                let model = model_path(&self.file.root, &path);
                error!(map = %self.file.name, %model, %error, "failed to import model");
                self.record_error(error.to_string());
            }
            Loaded::Texture { job, result: Ok(import), .. } => {
                self.loaded = self.loaded.saturating_add(1);
                if let Some(collector) = &mut self.collector {
                    collector.add_texture(&job, import.key);
                }
                if let Some(changes) = self.assembly.add_texture(&job, import.texture) {
                    self.push_if_non_empty(
                        changes,
                        vec![import.reservation],
                        vec![BatchTexture::Job(job)],
                    );
                }
            }
            Loaded::Texture { job, result: Err(error), .. } => {
                error!(?job, %error, "failed to import texture");
                self.record_error(error.to_string());
                let fix = self.assembly.fail_texture(&job);
                self.push_if_non_empty(fix, Vec::new(), Vec::new());
            }
            Loaded::CachedTexture { key, result: Ok(Some(import)), .. } => {
                self.loaded = self.loaded.saturating_add(1);
                if let Some(changes) = self.assembly.add_cached_texture(key, import.texture) {
                    self.push_if_non_empty(
                        changes,
                        vec![import.reservation],
                        vec![BatchTexture::Cached(key)],
                    );
                }
            }
            Loaded::CachedTexture { key, result: Ok(None), .. } => {
                error!(%key, "cached texture is missing");
                self.record_error(format!("cached texture {key} is missing"));
                let fix = self.assembly.fail_cached_texture(key);
                self.push_if_non_empty(fix, Vec::new(), Vec::new());
            }
            Loaded::CachedTexture { key, result: Err(error), .. } => {
                error!(%key, %error, "failed to load cached texture");
                self.record_error(error.to_string());
                let fix = self.assembly.fail_cached_texture(key);
                self.push_if_non_empty(fix, Vec::new(), Vec::new());
            }
            Loaded::CompiledMapSaved { .. } => {}
        }
        self.maybe_compile(&mut submit);
    }

    pub fn send(&mut self, frame: FrameId, progress: UploadProgress) -> Option<SceneUpdate> {
        if !self.can_send(progress) {
            return None;
        }
        let first = self.queue.pop_front()?;
        let mut merged_bytes = first.bytes;
        let mut batches = vec![first];
        while let Some(next) = self.queue.front() {
            let Some(next_merged) = merged_bytes.checked_add(next.bytes) else {
                break;
            };
            if next_merged > MAX_MERGE_BYTES {
                break;
            }
            if progress.pending_bytes > 0
                && progress
                    .pending_bytes
                    .checked_add(next_merged)
                    .is_none_or(|total| total > UploadProgress::MAX_PENDING_BYTES)
            {
                break;
            }
            if let Some(batch) = self.queue.pop_front() {
                merged_bytes = next_merged;
                batches.push(batch);
            }
        }
        let (changes, textures) = merge_batches(batches);
        self.in_flight = Some((frame, textures));
        Some(SceneUpdate::Add(changes))
    }

    pub fn frame_done(
        &mut self,
        frame: FrameId,
        scene: Option<&Result<(), SceneError>>,
        progress: UploadProgress,
    ) {
        if self.in_flight.as_ref().is_some_and(|(sent, _)| *sent == frame)
            && let Some((_, textures)) = self.in_flight.take()
        {
            if let Some(Ok(())) = scene {
                self.last_sent = Some(frame);
            } else {
                let error = scene.and_then(|result| result.as_ref().err()).map_or_else(
                    || "the renderer didn't apply the scene update".to_owned(),
                    ToString::to_string,
                );
                error!(frame = frame.get(), %error, "scene update was rejected");
                self.record_error(error);
                for texture in textures {
                    let fix = match texture {
                        BatchTexture::Job(job) => self.assembly.fail_texture(&job),
                        BatchTexture::Cached(key) => self.assembly.fail_cached_texture(key),
                    };
                    self.push_if_non_empty(fix, Vec::new(), Vec::new());
                }
            }
        }
        self.check_done(progress);
    }

    pub fn check_done(&mut self, progress: UploadProgress) -> bool {
        let done = self.is_done(progress);
        if done && !self.done_logged {
            self.done_logged = true;
            let dropped = self.dropped_views();
            if dropped > 0 {
                info!(
                    map = %self.file.name,
                    dropped,
                    limit = MAX_VIEWS,
                    "dropped extra saved views"
                );
            }
            info!(
                map = %self.file.name,
                errors = self.error_count(),
                elapsed_ms = self.started.elapsed().as_millis(),
                "scene loaded"
            );
        }
        done
    }

    pub fn cancel(&mut self) {
        self.cancel.cancel();
        self.queue.clear();
        self.in_flight = None;
        self.collector = None;
        self.save_reservations.clear();
    }

    pub fn is_done(&self, progress: UploadProgress) -> bool {
        self.outstanding == 0
            && self.queue.is_empty()
            && self.in_flight.is_none()
            && self.last_sent.is_none_or(|last| progress.uploaded_through >= Some(last))
    }

    pub fn can_send(&self, progress: UploadProgress) -> bool {
        if self.in_flight.is_some() {
            return false;
        }
        let Some(front) = self.queue.front() else {
            return false;
        };
        progress.pending_bytes == 0
            || progress
                .pending_bytes
                .checked_add(front.bytes)
                .is_some_and(|total| total <= UploadProgress::MAX_PENDING_BYTES)
    }

    pub fn needs_frame(&self, progress: UploadProgress) -> bool {
        self.in_flight.is_some()
            || self.can_send(progress)
            || progress.pending_bytes > 0
            || self.last_sent.is_some_and(|last| progress.uploaded_through < Some(last))
            || self.holds_compile_copy()
    }

    pub fn yield_budget_to_imports(&mut self) {
        if self.holds_compile_copy() && self.budget.has_waiters() {
            self.skip_compile_for_imports();
        }
    }

    pub fn id(&self) -> SceneId {
        self.id
    }

    pub fn submitted(&self) -> usize {
        self.submitted
    }

    pub fn waiting(&self) -> usize {
        self.outstanding
    }

    pub fn loaded(&self) -> usize {
        self.loaded
    }

    pub fn error_count(&self) -> usize {
        self.failed.len().saturating_add(self.failed_overflow)
    }

    pub fn errors(&self, limit: usize) -> Vec<String> {
        self.failed.iter().take(limit).cloned().collect()
    }

    pub fn kept_products(&self) -> &HashSet<(ProductKind, ProductKey)> {
        &self.kept_products
    }

    pub fn views(&self) -> Vec<View> {
        if self.from_compiled {
            return self.compiled_views.clone();
        }
        let mut result = Vec::new();
        if let Some(start) = self.file.start {
            result.push(views::from_map_start(start));
        }
        for model in &self.model_views {
            for view in model {
                if result.len() >= MAX_VIEWS {
                    return result;
                }
                let name = views::unique_name(&result, &view.name);
                result.push(View { name, ..view.clone() });
            }
        }
        result
    }

    #[cfg(test)]
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    fn handle_compiled_hit(
        &mut self,
        compiled: LoadedCompiledMap,
        world: &mut World,
        submit: &mut impl FnMut(SceneId, &CancelToken, Job) -> Result<(), SubmitError>,
    ) {
        self.loaded = self.loaded.saturating_add(1);
        self.from_compiled = true;
        self.compiled_views = compiled
            .map
            .views
            .into_iter()
            .take(MAX_VIEWS)
            .map(|view| View {
                name: view.name,
                position: Vec3::from_array(view.position),
                forward: Vec3::from_array(view.forward),
                fov_degrees: view.fov_degrees,
            })
            .collect();
        self.kept_products.insert((ProductKind::Map, compiled.key));
        self.kept_products.insert((ProductKind::World, compiled.map.world));

        let node_count = compiled.nodes.len();
        let mut texture_count = 0usize;
        let mut reservation = Some(compiled.reservation);
        for (node_key, node) in &compiled.nodes {
            self.kept_products.insert((ProductKind::WorldNode, *node_key));
            for texture in &node.textures {
                self.kept_products.insert((ProductKind::Texture, texture.key));
            }
            match self.assembly.add_world_node(world, node) {
                Ok((changes, texture_keys)) => {
                    for key in texture_keys {
                        texture_count = texture_count.saturating_add(1);
                        match submit(self.id, &self.cancel, Job::CachedTexture { key }) {
                            Ok(()) => {
                                self.submitted = self.submitted.saturating_add(1);
                                self.outstanding = self.outstanding.saturating_add(1);
                            }
                            Err(error) => {
                                error!(%key, %error, "failed to submit cached texture");
                                self.record_error(error.to_string());
                                let fix = self.assembly.fail_cached_texture(key);
                                self.push_if_non_empty(fix, Vec::new(), Vec::new());
                            }
                        }
                    }
                    let reservations = if is_empty_changes(&changes) {
                        Vec::new()
                    } else {
                        reservation.take().into_iter().collect()
                    };
                    self.push_if_non_empty(changes, reservations, Vec::new());
                }
                Err(error) => {
                    error!(map = %self.file.name, %error, "failed to assemble compiled world node");
                    self.record_error(error.to_string());
                }
            }
        }
        info!(
            map = %self.file.name,
            nodes = node_count,
            textures = texture_count,
            "loaded compiled map"
        );
    }

    fn start_source_import(
        &mut self,
        submit: &mut impl FnMut(SceneId, &CancelToken, Job) -> Result<(), SubmitError>,
    ) {
        self.collector = Some(CompileCollector::default());
        let models = self.file.models.clone();
        let root = self.file.root.clone();
        for message in self.file.unresolved.clone() {
            error!(map = %self.file.name, %message, "a map asset has no ID");
            self.record_error(message);
        }
        for asset in models {
            let path = asset.path.clone();
            let job = Job::Model { asset, root: root.clone() };
            match submit(self.id, &self.cancel, job) {
                Ok(()) => {
                    self.submitted = self.submitted.saturating_add(1);
                    self.outstanding = self.outstanding.saturating_add(1);
                }
                Err(error) => {
                    let model = model_path(&root, &path);
                    error!(map = %self.file.name, %model, %error, "failed to submit model");
                    self.record_error(format!("{model}: {error}"));
                }
            }
        }
    }

    fn collect_model(&mut self, import: &ModelImport) {
        if self.collector.is_none() {
            return;
        }
        if self.budget.has_waiters() {
            self.skip_compile_for_imports();
            return;
        }
        let Some(collector) = &mut self.collector else {
            return;
        };
        let Some(reservation) = self.budget.try_reserve(compile_bytes(import)) else {
            self.collector = None;
            info!(map = %self.file.name, "skipped saving the compiled map: not enough CPU budget");
            return;
        };
        collector.reservations.push(reservation);
        collector.add_model(import);
    }

    fn holds_compile_copy(&self) -> bool {
        self.collector.as_ref().is_some_and(|collector| !collector.reservations.is_empty())
    }

    fn skip_compile_for_imports(&mut self) {
        self.collector = None;
        info!(map = %self.file.name, "skipped saving the compiled map: imports needed the CPU budget");
    }

    fn maybe_compile(
        &mut self,
        submit: &mut impl FnMut(SceneId, &CancelToken, Job) -> Result<(), SubmitError>,
    ) {
        if self.outstanding != 0 {
            return;
        }
        let Some(collector) = self.collector.take() else {
            return;
        };
        let failures = self.error_count();
        if failures > 0 {
            drop(collector);
            info!(
                map = %self.file.name,
                failures,
                "skipped saving the compiled map: some imports failed"
            );
            return;
        }
        let (node, bounds_min, bounds_max, reservations) = collector.finish();
        let views = self
            .views()
            .into_iter()
            .map(|view| CompiledView {
                name: truncate_utf8(&view.name, MAX_COMPILED_STRING_BYTES),
                position: view.position.to_array(),
                forward: view.forward.to_array(),
                fov_degrees: view.fov_degrees,
            })
            .collect();
        for texture in &node.textures {
            self.kept_products.insert((ProductKind::Texture, texture.key));
        }
        let job = Job::SaveCompiledMap {
            file: self.file.clone(),
            node: Box::new(node),
            bounds_min,
            bounds_max,
            light: self.file.light,
            start: self.file.start,
            views,
        };
        match submit(self.id, &self.cancel, job) {
            Ok(()) => self.save_reservations = reservations,
            Err(error) => {
                warn!(map = %self.file.name, %error, "failed to submit compiled map save")
            }
        }
    }

    fn record_model_views(&mut self, path: &Path, cameras: &[Camera]) {
        let Some(index) = self.file.models.iter().position(|model| model.path == path) else {
            return;
        };
        let mut views = Vec::new();
        let mut dropped = 0usize;
        for camera in cameras {
            if let Some(view) = views::from_camera(camera) {
                if views.len() < MAX_VIEWS {
                    views.push(view);
                } else {
                    dropped = dropped.saturating_add(1);
                }
            }
        }
        if let Some(slot) = self.model_views.get_mut(index) {
            *slot = views;
        }
        if let Some(slot) = self.model_dropped.get_mut(index) {
            *slot = dropped;
        }
    }

    fn dropped_views(&self) -> usize {
        if self.from_compiled {
            return 0;
        }
        let start_count = usize::from(self.file.start.is_some());
        let stored: usize = self.model_views.iter().map(Vec::len).sum();
        let overflow: usize = self.model_dropped.iter().sum();
        start_count.saturating_add(stored).saturating_add(overflow).saturating_sub(MAX_VIEWS)
    }

    fn record_error(&mut self, message: String) {
        if self.failed.len() < MAX_FAILED_ERRORS {
            self.failed.push(message);
        } else {
            self.failed_overflow = self.failed_overflow.saturating_add(1);
        }
    }

    fn push_if_non_empty(
        &mut self,
        changes: SceneChanges,
        reservations: Vec<Reservation>,
        textures: Vec<BatchTexture>,
    ) {
        if is_empty_changes(&changes) {
            return;
        }
        let bytes = changes.upload_bytes();
        self.queue.push_back(Batch { changes, bytes, reservations, textures });
    }
}

fn compile_bytes(import: &ModelImport) -> u64 {
    let primitives = import.model.meshes.iter().flat_map(|mesh| &mesh.primitives);
    let collected = primitives.fold(0u64, |total, primitive| {
        let positions = byte_len(primitive.positions.len(), size_of::<[f32; 3]>());
        let attributes = byte_len(primitive.attributes.len(), size_of::<VertexAttributes>());
        let indices = byte_len(primitive.indices.len(), size_of::<u32>());
        total.saturating_add(positions).saturating_add(attributes).saturating_add(indices)
    });
    collected.saturating_mul(2)
}

fn byte_len(count: usize, size: usize) -> u64 {
    u64::try_from(count.saturating_mul(size)).unwrap_or(u64::MAX)
}

fn resolve_job(textures: &[TextureJob], index: Option<usize>) -> Option<TextureJob> {
    textures.get(index?).cloned()
}

fn sanitize_color(color: [f32; 4]) -> [f32; 4] {
    color.map(clamp_unit)
}

fn clamp_unit(value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, 1.0) } else { 1.0 }
}

fn clamp_roughness(value: f32) -> f32 {
    if value.is_finite() { value.clamp(Material::MIN_ROUGHNESS, 1.0) } else { 1.0 }
}

fn sanitize_alpha_mode(mode: AlphaMode) -> AlphaMode {
    match mode {
        AlphaMode::Opaque => AlphaMode::Opaque,
        AlphaMode::Mask { cutoff } => {
            AlphaMode::Mask { cutoff: if cutoff.is_finite() { cutoff } else { 0.5 } }
        }
        AlphaMode::Blend => AlphaMode::Blend,
    }
}

fn valid_transform(world: Mat4) -> bool {
    if !world.is_finite() {
        return false;
    }
    let (scale, rotation, translation) = world.to_scale_rotation_translation();
    scale.is_finite()
        && rotation.is_finite()
        && translation.is_finite()
        && scale.x != 0.0
        && scale.y != 0.0
        && scale.z != 0.0
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text[..end].to_owned()
}

fn model_path<'a>(root: &Path, path: &'a Path) -> path::Display<'a> {
    path.strip_prefix(root).unwrap_or(path).display()
}

fn skipped_summary(skipped: &[SkippedObject]) -> String {
    let mut summary = skipped
        .iter()
        .take(MAX_SKIPPED_REASONS)
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    let hidden = skipped.len().saturating_sub(MAX_SKIPPED_REASONS);
    if hidden > 0 {
        summary.push_str(&format!("; and {hidden} more"));
    }
    summary
}

fn is_empty_changes(changes: &SceneChanges) -> bool {
    changes.meshes.is_empty()
        && changes.textures.is_empty()
        && changes.materials.is_empty()
        && changes.objects.is_empty()
}

fn merge_batches(batches: Vec<Batch>) -> (SceneChanges, Vec<BatchTexture>) {
    let mut meshes = Vec::new();
    let mut textures = Vec::new();
    let mut materials: Vec<(MaterialId, Material)> = Vec::new();
    let mut material_index: HashMap<MaterialId, usize> = HashMap::new();
    let mut objects = Vec::new();
    let mut in_flight_textures = Vec::new();

    for batch in batches {
        let Batch { changes, reservations, textures: batch_textures, .. } = batch;
        meshes.extend(changes.meshes);
        textures.extend(changes.textures);
        for (id, material) in changes.materials {
            if let Some(&slot) = material_index.get(&id) {
                if let Some(entry) = materials.get_mut(slot) {
                    entry.1 = material;
                }
            } else {
                material_index.insert(id, materials.len());
                materials.push((id, material));
            }
        }
        objects.extend(changes.objects);
        in_flight_textures.extend(batch_textures);
        drop(reservations);
    }

    (SceneChanges { meshes, textures, materials, objects }, in_flight_textures)
}
