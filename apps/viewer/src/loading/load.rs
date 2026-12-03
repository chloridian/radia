use std::{
    collections::{HashMap, VecDeque},
    path::{self, Path},
    time::Instant,
};

use assets::{
    Camera, CancelToken, ImportError, Job, Loaded, MapFile, Reservation, SceneId, SubmitError,
    TextureJob,
};
use render::{
    FrameId, Material, MaterialId, SceneChanges, SceneError, SceneUpdate, UploadProgress,
};
use tracing::{error, info};
use world::World;

use crate::{
    scene::{ModelParts, SceneAssembly, SkippedObject},
    views::{self, MAX_VIEWS, View},
};

const MAX_MERGE_BYTES: u64 = 64 << 20;
const MAX_FAILED_ERRORS: usize = 256;
const MAX_SKIPPED_REASONS: usize = 8;

struct Batch {
    changes: SceneChanges,
    bytes: u64,
    reservations: Vec<Reservation>,
    textures: Vec<TextureJob>,
}

pub struct SceneLoad {
    id: SceneId,
    cancel: CancelToken,
    file: MapFile,
    assembly: SceneAssembly,
    model_views: Vec<Vec<View>>,
    model_dropped: Vec<usize>,
    submitted: usize,
    outstanding: usize,
    loaded: usize,
    queue: VecDeque<Batch>,
    in_flight: Option<(FrameId, Vec<TextureJob>)>,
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
        let models = load.file.models.clone();
        let folder = load.file.folder.clone();
        for path in models {
            let job = Job::Model { path: path.clone(), folder: folder.clone() };
            match submit(load.id, &load.cancel, job) {
                Ok(()) => {
                    load.submitted = load.submitted.saturating_add(1);
                    load.outstanding = load.outstanding.saturating_add(1);
                }
                Err(error) => {
                    let model = model_path(&folder, &path);
                    error!(map = %load.file.name, %model, %error, "failed to submit model");
                    load.record_error(format!("{model}: {error}"));
                }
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
            Loaded::Model { scene, .. } | Loaded::Texture { scene, .. } => *scene,
        };
        if scene != self.id {
            return;
        }
        self.outstanding = self.outstanding.saturating_sub(1);
        match loaded {
            Loaded::Model { path, result: Ok(import), .. } => {
                self.loaded = self.loaded.saturating_add(1);
                self.record_model_views(&path, &import.model.cameras);
                match self.assembly.add_model(world, ModelParts::from(&import)) {
                    Ok(model_changes) => {
                        if !model_changes.skipped.is_empty() {
                            info!(
                                map = %self.file.name,
                                model = %model_path(&self.file.folder, &path),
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
                        let model = model_path(&self.file.folder, &path);
                        error!(map = %self.file.name, %model, %error, "failed to assemble model");
                        self.record_error(format!("{model}: {error}"));
                    }
                }
            }
            Loaded::Model { result: Err(ImportError::Canceled), .. }
            | Loaded::Texture { result: Err(ImportError::Canceled), .. } => {}
            Loaded::Model { path, result: Err(error), .. } => {
                let model = model_path(&self.file.folder, &path);
                error!(map = %self.file.name, %model, %error, "failed to import model");
                self.record_error(error.to_string());
            }
            Loaded::Texture { job, result: Ok(import), .. } => {
                self.loaded = self.loaded.saturating_add(1);
                if let Some(changes) = self.assembly.add_texture(&job, import.texture) {
                    self.push_if_non_empty(changes, vec![import.reservation], vec![job]);
                }
            }
            Loaded::Texture { job, result: Err(error), .. } => {
                error!(?job, %error, "failed to import texture");
                self.record_error(error.to_string());
                let fix = self.assembly.fail_texture(&job);
                self.push_if_non_empty(fix, Vec::new(), Vec::new());
            }
        }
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
                for job in textures {
                    let fix = self.assembly.fail_texture(&job);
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

    pub fn views(&self) -> Vec<View> {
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

    fn record_model_views(&mut self, path: &Path, cameras: &[Camera]) {
        let Some(index) = self.file.models.iter().position(|model| model == path) else {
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
        textures: Vec<TextureJob>,
    ) {
        if is_empty_changes(&changes) {
            return;
        }
        let bytes = changes.upload_bytes();
        self.queue.push_back(Batch { changes, bytes, reservations, textures });
    }
}

fn model_path<'a>(folder: &Path, path: &'a Path) -> path::Display<'a> {
    path.strip_prefix(folder).unwrap_or(path).display()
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

fn merge_batches(batches: Vec<Batch>) -> (SceneChanges, Vec<TextureJob>) {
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
