mod load;
#[cfg(test)]
mod load_tests;
mod source;
#[cfg(test)]
mod source_tests;

use std::{
    num::NonZero,
    path::PathBuf,
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    thread,
    time::Duration,
};

use anyhow::Context;
use assets::{
    AssetWorkers, Cache, CloseOutcome, CpuBudget, Importer, Loaded, MapFile, SceneId, Wake,
};
use load::SceneLoad;
use render::{FrameId, SceneChanges, SceneError, SceneUpdate, UploadProgress};
pub use source::{MapSource, default_library, resolve};
use tracing::{error, info, warn};
use world::World;

const GIB: u64 = 1 << 30;
const MIN_CPU_BUDGET: u64 = GIB;
const MAX_CPU_BUDGET: u64 = 8 * GIB;
const DEFAULT_CPU_BUDGET: u64 = 2 * GIB;
const MAX_RECEIVE_PER_PUMP: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum TestSceneState {
    Pending,
    Loading(FrameId),
    Uploading(FrameId),
    Loaded,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplaceState {
    Pending,
    Sent(FrameId),
    Accepted,
    Failed,
}

struct FileScene {
    file: MapFile,
    load: Option<SceneLoad>,
    replace: ReplaceState,
    last_progress: UploadProgress,
}

enum ActiveScene {
    None,
    Test { changes: SceneChanges, state: TestSceneState },
    File(Box<FileScene>),
}

pub struct Loader {
    workers: AssetWorkers,
    loaded: Receiver<Loaded>,
    wake: Wake,
    next_scene: u64,
    active: ActiveScene,
}

impl Loader {
    pub fn start(wake: Wake) -> anyhow::Result<Self> {
        let worker_count =
            thread::available_parallelism().map_or(1, NonZero::get).saturating_sub(2).max(1);
        let budget_bytes = cpu_budget_bytes(profiler::physical_memory());
        let (cache, cache_root) = open_cache();
        let importer = Importer::new(cache, CpuBudget::new(budget_bytes));
        let (workers, loaded) = AssetWorkers::start(importer, worker_count, Arc::clone(&wake))
            .context("starting the asset workers")?;
        info!(
            workers = worker_count,
            cpu_budget_bytes = budget_bytes,
            cache_root = ?cache_root,
            "asset loader started"
        );
        Ok(Self { workers, loaded, wake, next_scene: 1, active: ActiveScene::None })
    }

    pub fn open_test(&mut self, changes: SceneChanges) {
        self.cancel_active();
        self.active = ActiveScene::Test { changes, state: TestSceneState::Pending };
    }

    pub fn open_map(&mut self, file: MapFile, world: &mut World) {
        self.cancel_active();
        let id = self.next_scene_id();
        let load = SceneLoad::start(id, file.clone(), world, |scene, cancel, job| {
            self.workers.submit(scene, cancel, job)
        });
        self.active = ActiveScene::File(Box::new(FileScene {
            file,
            load: Some(load),
            replace: ReplaceState::Pending,
            last_progress: UploadProgress::default(),
        }));
    }

    pub fn pump(&mut self, world: &mut World) {
        let mut received = 0usize;
        while received < MAX_RECEIVE_PER_PUMP {
            match self.loaded.try_recv() {
                Ok(loaded) => {
                    received = received.saturating_add(1);
                    if let ActiveScene::File(scene) = &mut self.active
                        && let Some(load) = &mut scene.load
                    {
                        load.handle(loaded, world, |id, cancel, job| {
                            self.workers.submit(id, cancel, job)
                        });
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        if received == MAX_RECEIVE_PER_PUMP {
            (self.wake)();
        }
    }

    pub fn next_update(&mut self, frame: FrameId) -> Option<SceneUpdate> {
        match &mut self.active {
            ActiveScene::None => None,
            ActiveScene::Test { changes, state } => {
                if *state == TestSceneState::Pending {
                    *state = TestSceneState::Loading(frame);
                    Some(SceneUpdate::Replace(changes.clone()))
                } else {
                    None
                }
            }
            ActiveScene::File(scene) => match scene.replace {
                ReplaceState::Pending => {
                    scene.replace = ReplaceState::Sent(frame);
                    Some(SceneUpdate::Replace(SceneChanges::default()))
                }
                ReplaceState::Sent(_) | ReplaceState::Failed => None,
                ReplaceState::Accepted => scene.load.as_mut()?.send(frame, scene.last_progress),
            },
        }
    }

    pub fn frame_done(
        &mut self,
        frame: FrameId,
        scene_result: Option<&Result<(), SceneError>>,
        uploads: UploadProgress,
    ) {
        match &mut self.active {
            ActiveScene::None => {}
            ActiveScene::Test { state, .. } => {
                match scene_result {
                    Some(Ok(())) => {
                        if *state == TestSceneState::Loading(frame) {
                            info!(frame = frame.get(), "scene accepted");
                            *state = TestSceneState::Uploading(frame);
                        }
                    }
                    Some(Err(error)) => {
                        error!(frame = frame.get(), "the scene failed to load: {error}");
                        *state = TestSceneState::Failed;
                    }
                    None => {}
                }
                if let TestSceneState::Uploading(upload_frame) = *state
                    && uploads.uploaded_through >= Some(upload_frame)
                {
                    info!(frame = frame.get(), "scene loaded");
                    *state = TestSceneState::Loaded;
                }
            }
            ActiveScene::File(scene) => {
                scene.last_progress = uploads;
                if scene.replace == ReplaceState::Sent(frame) {
                    match scene_result {
                        Some(Ok(())) => {
                            info!(frame = frame.get(), "scene accepted");
                            scene.replace = ReplaceState::Accepted;
                            if let Some(load) = &mut scene.load {
                                load.check_done(uploads);
                            }
                        }
                        Some(Err(error)) => {
                            error!(frame = frame.get(), "the scene failed to load: {error}");
                            scene.replace = ReplaceState::Failed;
                        }
                        None => {}
                    }
                } else if scene.replace == ReplaceState::Accepted
                    && let Some(load) = &mut scene.load
                {
                    load.frame_done(frame, scene_result, uploads);
                }
            }
        }
    }

    pub fn device_recovering(&mut self) {
        match &mut self.active {
            ActiveScene::None => {}
            ActiveScene::Test { state, .. } => {
                if matches!(*state, TestSceneState::Loading(_) | TestSceneState::Uploading(_)) {
                    error!("the GPU device was lost while loading the scene");
                    *state = TestSceneState::Failed;
                }
            }
            ActiveScene::File(scene) => {
                if let Some(load) = &mut scene.load {
                    load.cancel();
                }
                scene.load = None;
                scene.last_progress = UploadProgress::default();
            }
        }
    }

    pub fn device_ready(&mut self, recovered: bool, world: &mut World) {
        match &mut self.active {
            ActiveScene::None => {}
            ActiveScene::Test { state, .. } => {
                if *state == TestSceneState::Loaded {
                    *state = TestSceneState::Pending;
                }
            }
            ActiveScene::File(_) if recovered => {
                let id = self.next_scene_id();
                if let ActiveScene::File(scene) = &mut self.active {
                    let load =
                        SceneLoad::start(id, scene.file.clone(), world, |scene_id, cancel, job| {
                            self.workers.submit(scene_id, cancel, job)
                        });
                    scene.load = Some(load);
                    scene.replace = ReplaceState::Pending;
                    scene.last_progress = UploadProgress::default();
                }
            }
            ActiveScene::File(_) => {}
        }
    }

    pub fn needs_frame(&self) -> bool {
        match &self.active {
            ActiveScene::None => false,
            ActiveScene::Test { state, .. } => matches!(
                *state,
                TestSceneState::Pending | TestSceneState::Loading(_) | TestSceneState::Uploading(_)
            ),
            ActiveScene::File(scene) => match scene.replace {
                ReplaceState::Pending | ReplaceState::Sent(_) => true,
                ReplaceState::Failed => false,
                ReplaceState::Accepted => {
                    scene.last_progress.pending_bytes > 0
                        || scene
                            .load
                            .as_ref()
                            .is_some_and(|load| load.needs_frame(scene.last_progress))
                }
            },
        }
    }

    pub fn cancel_active(&mut self) {
        if let ActiveScene::File(scene) = &mut self.active
            && let Some(load) = &mut scene.load
        {
            load.cancel();
        }
    }

    pub fn close(mut self, limit: Duration) {
        self.cancel_active();
        if self.workers.close(limit) == CloseOutcome::TimedOut {
            warn!("the asset workers didn't stop in time");
        }
    }

    fn next_scene_id(&mut self) -> SceneId {
        let id = SceneId(self.next_scene);
        self.next_scene = self.next_scene.saturating_add(1);
        id
    }
}

fn cpu_budget_bytes(physical: Option<u64>) -> u64 {
    physical.map_or(DEFAULT_CPU_BUDGET, |bytes| (bytes / 4).clamp(MIN_CPU_BUDGET, MAX_CPU_BUDGET))
}

fn open_cache() -> (Option<Cache>, Option<PathBuf>) {
    let Some(root) = assets::default_root() else {
        warn!("asset cache root unavailable");
        return (None, None);
    };
    match Cache::open(root.clone()) {
        Ok(cache) => (Some(cache), Some(root)),
        Err(error) => {
            warn!(path = %root.display(), %error, "asset cache unavailable");
            (None, None)
        }
    }
}
