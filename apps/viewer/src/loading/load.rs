use std::{
    collections::{HashMap, VecDeque},
    time::Instant,
};

use assets::{
    CancelToken, ImportError, Job, Loaded, MapFile, Reservation, SceneId, SubmitError, TextureJob,
};
use render::{
    FrameId, Material, MaterialId, SceneChanges, SceneError, SceneUpdate, UploadProgress,
};
use tracing::{debug, error, info};
use world::World;

use crate::scene::{ModelParts, SceneAssembly};

const MAX_MERGE_BYTES: u64 = 64 << 20;
const MAX_FAILED_ERRORS: usize = 256;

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
    outstanding: usize,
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
        let mut load = Self {
            id,
            cancel,
            file,
            assembly: SceneAssembly::new(),
            outstanding: 0,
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
                Ok(()) => load.outstanding = load.outstanding.saturating_add(1),
                Err(error) => {
                    error!(path = %path.display(), %error, "failed to submit model");
                    load.record_error(format!("{}: {error}", path.display()));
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
                match self.assembly.add_model(world, ModelParts::from(&import)) {
                    Ok(model_changes) => {
                        for skipped in &model_changes.skipped {
                            debug!(path = %path.display(), ?skipped, "skipped object");
                        }
                        if !model_changes.skipped.is_empty() {
                            info!(
                                path = %path.display(),
                                count = model_changes.skipped.len(),
                                "skipped objects in model"
                            );
                        }
                        for job in model_changes.texture_jobs {
                            match submit(self.id, &self.cancel, Job::Texture(job.clone())) {
                                Ok(()) => self.outstanding = self.outstanding.saturating_add(1),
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
                        error!(path = %path.display(), %error, "failed to assemble model");
                        self.record_error(format!("{}: {error}", path.display()));
                    }
                }
            }
            Loaded::Model { result: Err(ImportError::Canceled), .. }
            | Loaded::Texture { result: Err(ImportError::Canceled), .. } => {}
            Loaded::Model { path, result: Err(error), .. } => {
                error!(path = %path.display(), %error, "failed to import model");
                self.record_error(error.to_string());
            }
            Loaded::Texture { job, result: Ok(import), .. } => {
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

    fn error_count(&self) -> usize {
        self.failed.len().saturating_add(self.failed_overflow)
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
