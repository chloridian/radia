mod files;
#[cfg(test)]
mod files_tests;
mod load;
#[cfg(test)]
mod load_tests;
#[cfg(test)]
mod mod_tests;
mod project;
#[cfg(test)]
mod project_tests;
#[cfg(test)]
mod test_dir;

#[cfg(test)]
use std::sync::mpsc::SyncSender;
use std::{
    num::NonZero,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError},
    },
    thread,
    time::Duration,
};

use anyhow::Context;
use assets::{
    AssetWorkers, Cache, CancelToken, CloseOutcome, CpuBudget, Importer, Job, Loaded, MapFile,
    MetaPolicy, Project, ProjectMap, RecentMap, SceneId, Wake,
};
#[cfg(test)]
use files::FileRequest;
use files::{FileResult, MapFiles, OpenedProject};
pub use files::{MapTarget, OpenError, OpenedMap, RequestError, Ticket};
use load::SceneLoad;
use render::{FrameId, SceneChanges, SceneError, SceneUpdate, UploadProgress};
use tracing::{debug, error, info, warn};
use world::World;

use crate::views::{self, MAX_VIEWS, View};

const GIB: u64 = 1 << 30;
const DISK_CACHE_BUDGET_BYTES: u64 = 16 * GIB;
const MIN_CPU_BUDGET: u64 = GIB;
const MAX_CPU_BUDGET: u64 = 8 * GIB;
const DEFAULT_CPU_BUDGET: u64 = 2 * GIB;
const MAX_RECEIVE_PER_PUMP: usize = 64;
const MAX_STATUS_ERRORS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OpenId(u64);

impl OpenId {
    #[cfg(test)]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadPhase {
    Loading,
    Loaded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapStatus {
    pub open: OpenId,
    pub name: String,
    pub path: Option<PathBuf>,
    pub scene: Option<SceneId>,
    pub phase: LoadPhase,
    pub jobs_submitted: usize,
    pub jobs_waiting: usize,
    pub jobs_loaded: usize,
    pub error_count: usize,
    pub errors: Vec<String>,
    pub upload_pending_bytes: u64,
    pub cpu_budget_in_use_bytes: u64,
    pub cpu_budget_bytes: u64,
}

#[derive(Debug)]
pub enum FileEvent {
    Opened {
        ticket: Ticket,
        map: OpenedMap,
        recent: Vec<RecentMap>,
    },
    OpenFailed {
        ticket: Ticket,
        error: OpenError,
    },
    Superseded {
        ticket: Ticket,
    },
    Listed {
        ticket: Ticket,
        result: Result<Vec<ProjectMap>, OpenError>,
        recent: Vec<RecentMap>,
    },
    ProjectOpened {
        ticket: Ticket,
        project: Project,
        map: Option<OpenedMap>,
        recent_projects: Vec<PathBuf>,
        recent_maps: Vec<RecentMap>,
    },
    ProjectOpenFailed {
        ticket: Ticket,
        error: OpenError,
    },
}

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
    open: OpenId,
    file: MapFile,
    load: Option<SceneLoad>,
    replace: ReplaceState,
    last_progress: UploadProgress,
}

enum ActiveScene {
    None,
    Test {
        open: OpenId,
        name: &'static str,
        changes: SceneChanges,
        views: Vec<View>,
        state: TestSceneState,
    },
    File(Box<FileScene>),
}

pub struct Loader {
    workers: AssetWorkers,
    loaded: Receiver<Loaded>,
    files: MapFiles,
    project: Option<Project>,
    recent_projects: Vec<PathBuf>,
    budget: CpuBudget,
    wake: Wake,
    next_scene: u64,
    next_open: u64,
    next_ticket: u64,
    latest_open: Option<Ticket>,
    evicted_on_startup: bool,
    active: ActiveScene,
}

impl Loader {
    pub fn start(
        wake: Wake,
        requested_project: Option<&Path>,
        meta_policy: MetaPolicy,
    ) -> anyhow::Result<Self> {
        let worker_count =
            thread::available_parallelism().map_or(1, NonZero::get).saturating_sub(2).max(1);
        let budget_bytes = cpu_budget_bytes(profiler::physical_memory());
        let budget = CpuBudget::new(budget_bytes);
        let (cache, cache_root) = open_cache();
        let importer = Importer::new(cache, budget.clone());
        let recent_projects_path =
            cache_root.as_ref().map(|root| root.join("recent_projects.json"));
        let (project, recent_projects) =
            project::open_launch_project(requested_project, recent_projects_path.as_deref())
                .context("opening the project")?;
        let recent_maps_path = cache_root.as_ref().map(|root| root.join("recent_maps.json"));
        let recent_project_roots = recent_projects.entries().to_vec();
        let files = MapFiles::start(
            project.clone(),
            meta_policy,
            recent_maps_path,
            recent_projects,
            recent_projects_path,
            Arc::clone(&wake),
        )
        .context("starting the map file thread")?;
        let (workers, loaded) = match AssetWorkers::start(importer, worker_count, Arc::clone(&wake))
        {
            Ok(started) => started,
            Err(error) => {
                files.close(Duration::from_secs(1));
                return Err(error).context("starting the asset workers");
            }
        };
        let cpu_budget_mib = budget_bytes / (1 << 20);
        match &cache_root {
            Some(root) => info!(
                workers = worker_count,
                cpu_budget_mib,
                cache = %root.display(),
                "asset loader started"
            ),
            None => info!(workers = worker_count, cpu_budget_mib, "asset loader started"),
        }
        Ok(Self {
            workers,
            loaded,
            files,
            project,
            recent_projects: recent_project_roots,
            budget,
            wake,
            next_scene: 1,
            next_open: 1,
            next_ticket: 1,
            latest_open: None,
            evicted_on_startup: false,
            active: ActiveScene::None,
        })
    }

    #[cfg(test)]
    fn for_test(budget: CpuBudget) -> (Self, Receiver<FileRequest>, SyncSender<FileResult>) {
        let wake: Wake = Arc::new(|| {});
        let importer = Importer::new(None, budget.clone());
        let (workers, loaded) = AssetWorkers::start(importer, 1, Arc::clone(&wake))
            .expect("starting test asset workers failed");
        let (files, request_rx, result_tx) = MapFiles::without_thread();
        let loader = Self {
            workers,
            loaded,
            files,
            project: None,
            recent_projects: Vec::new(),
            budget,
            wake,
            next_scene: 1,
            next_open: 1,
            next_ticket: 1,
            latest_open: None,
            evicted_on_startup: false,
            active: ActiveScene::None,
        };
        (loader, request_rx, result_tx)
    }

    pub fn project(&self) -> Option<&Project> {
        self.project.as_ref()
    }

    pub fn recent_projects(&self) -> &[PathBuf] {
        &self.recent_projects
    }

    pub fn request_open_project(&mut self, path: PathBuf) -> Result<Ticket, RequestError> {
        let ticket = self.next_ticket();
        self.files.open_project(ticket, path)?;
        self.latest_open = Some(ticket);
        Ok(ticket)
    }

    pub fn request_open(&mut self, target: MapTarget) -> Result<Ticket, RequestError> {
        let ticket = self.next_ticket();
        self.files.open(ticket, target)?;
        self.latest_open = Some(ticket);
        Ok(ticket)
    }

    pub fn request_list(&mut self) -> Result<Ticket, RequestError> {
        let ticket = self.next_ticket();
        self.files.list(ticket)?;
        Ok(ticket)
    }

    pub fn next_file_result(&mut self) -> Option<FileEvent> {
        let result = self.files.try_recv()?;
        let event = classify_file_result(&mut self.latest_open, result);
        if let FileEvent::ProjectOpened { project, recent_projects, .. } = &event {
            self.project = Some(project.clone());
            self.recent_projects.clone_from(recent_projects);
        }
        Some(event)
    }

    pub fn open_test(&mut self, changes: SceneChanges, views: Vec<View>) -> OpenId {
        self.open_procedural("test", changes, views)
    }

    pub fn open_procedural(
        &mut self,
        name: &'static str,
        changes: SceneChanges,
        mut views: Vec<View>,
    ) -> OpenId {
        self.cancel_active();
        let open = self.next_open_id();
        views.truncate(MAX_VIEWS);
        self.active =
            ActiveScene::Test { open, name, changes, views, state: TestSceneState::Pending };
        open
    }

    pub fn views(&self) -> Vec<View> {
        match &self.active {
            ActiveScene::None => Vec::new(),
            ActiveScene::Test { views, .. } => views.clone(),
            ActiveScene::File(scene) => match &scene.load {
                Some(load) => load.views(),
                None => scene.file.start.into_iter().map(views::from_map_start).collect(),
            },
        }
    }

    pub fn open_map(&mut self, file: MapFile, world: &mut World) -> OpenId {
        self.cancel_active();
        let open = self.next_open_id();
        let id = self.next_scene_id();
        let load =
            SceneLoad::start(id, file.clone(), self.budget.clone(), world, |scene, cancel, job| {
                self.workers.submit(scene, cancel, job)
            });
        self.active = ActiveScene::File(Box::new(FileScene {
            open,
            file,
            load: Some(load),
            replace: ReplaceState::Pending,
            last_progress: UploadProgress::default(),
        }));
        open
    }

    pub fn status(&self) -> Option<MapStatus> {
        let phase = self.phase()?;
        let cpu_budget_in_use_bytes = self.budget.in_use();
        let cpu_budget_bytes = self.budget.total();
        match &self.active {
            ActiveScene::None => None,
            ActiveScene::Test { open, name, .. } => Some(MapStatus {
                open: *open,
                name: (*name).to_owned(),
                path: None,
                scene: None,
                phase,
                jobs_submitted: 0,
                jobs_waiting: 0,
                jobs_loaded: 0,
                error_count: 0,
                errors: Vec::new(),
                upload_pending_bytes: 0,
                cpu_budget_in_use_bytes,
                cpu_budget_bytes,
            }),
            ActiveScene::File(scene) => {
                let (jobs_submitted, jobs_waiting, jobs_loaded, error_count, errors) =
                    match &scene.load {
                        Some(load) => (
                            load.submitted(),
                            load.waiting(),
                            load.loaded(),
                            load.error_count(),
                            load.errors(MAX_STATUS_ERRORS),
                        ),
                        None => (0, 0, 0, 0, Vec::new()),
                    };
                Some(MapStatus {
                    open: scene.open,
                    name: scene.file.name.clone(),
                    path: Some(scene.file.path.clone()),
                    scene: scene.load.as_ref().map(SceneLoad::id),
                    phase,
                    jobs_submitted,
                    jobs_waiting,
                    jobs_loaded,
                    error_count,
                    errors,
                    upload_pending_bytes: scene.last_progress.pending_bytes,
                    cpu_budget_in_use_bytes,
                    cpu_budget_bytes,
                })
            }
        }
    }

    pub fn is_loading(&self) -> bool {
        self.latest_open.is_some() || self.phase() == Some(LoadPhase::Loading)
    }

    pub fn pump(&mut self, world: &mut World) {
        let mut received = 0usize;
        while received < MAX_RECEIVE_PER_PUMP {
            match self.loaded.try_recv() {
                Ok(loaded) => {
                    received = received.saturating_add(1);
                    self.handle_loaded(loaded, world);
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        if received == MAX_RECEIVE_PER_PUMP {
            (self.wake)();
        }
        if let ActiveScene::File(scene) = &mut self.active
            && let Some(load) = &mut scene.load
        {
            load.yield_budget_to_imports();
        }
    }

    pub fn next_update(&mut self, frame: FrameId) -> Option<SceneUpdate> {
        match &mut self.active {
            ActiveScene::None => None,
            ActiveScene::Test { changes, state, .. } => {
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
                            debug!(frame = frame.get(), "scene accepted");
                            *state = TestSceneState::Uploading(frame);
                        }
                    }
                    Some(Err(error)) => {
                        error!(frame = frame.get(), %error, "the scene failed to load");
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
                            debug!(frame = frame.get(), "scene accepted");
                            scene.replace = ReplaceState::Accepted;
                            if let Some(load) = &mut scene.load {
                                load.check_done(uploads);
                            }
                        }
                        Some(Err(error)) => {
                            error!(frame = frame.get(), %error, "the scene failed to load");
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
        self.maybe_evict_startup();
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
                    if let Some(load) = &mut scene.load {
                        load.cancel();
                    }
                    let load = SceneLoad::start(
                        id,
                        scene.file.clone(),
                        self.budget.clone(),
                        world,
                        |scene_id, cancel, job| self.workers.submit(scene_id, cancel, job),
                    );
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
        self.files.close(limit);
        if self.workers.close(limit) == CloseOutcome::TimedOut {
            warn!("the asset workers didn't stop in time");
        }
    }

    #[cfg(test)]
    fn active_cancel_token(&self) -> Option<&CancelToken> {
        match &self.active {
            ActiveScene::File(scene) => scene.load.as_ref().map(SceneLoad::cancel_token),
            ActiveScene::None | ActiveScene::Test { .. } => None,
        }
    }

    fn phase(&self) -> Option<LoadPhase> {
        match &self.active {
            ActiveScene::None => None,
            ActiveScene::Test { state, .. } => Some(match *state {
                TestSceneState::Loaded => LoadPhase::Loaded,
                TestSceneState::Failed => LoadPhase::Failed,
                TestSceneState::Pending
                | TestSceneState::Loading(_)
                | TestSceneState::Uploading(_) => LoadPhase::Loading,
            }),
            ActiveScene::File(scene) => Some(if scene.replace == ReplaceState::Failed {
                LoadPhase::Failed
            } else if scene.replace == ReplaceState::Accepted
                && scene.load.as_ref().is_some_and(|load| load.is_done(scene.last_progress))
            {
                LoadPhase::Loaded
            } else {
                LoadPhase::Loading
            }),
        }
    }

    fn handle_loaded(&mut self, loaded: Loaded, world: &mut World) {
        if let ActiveScene::File(scene) = &mut self.active
            && let Some(load) = &mut scene.load
        {
            load.handle(loaded, world, |id, cancel, job| self.workers.submit(id, cancel, job));
            if scene.replace == ReplaceState::Accepted {
                load.check_done(scene.last_progress);
            }
        }
        self.maybe_evict_startup();
    }

    fn maybe_evict_startup(&mut self) {
        if self.evicted_on_startup {
            return;
        }
        let ActiveScene::File(scene) = &self.active else {
            return;
        };
        if scene.replace != ReplaceState::Accepted {
            return;
        }
        let Some(load) = &scene.load else {
            return;
        };
        if !load.is_done(scene.last_progress) {
            return;
        }
        self.evicted_on_startup = true;
        let keep = load.kept_products().clone();
        let scene_id = load.id();
        let cancel = CancelToken::new();
        if let Err(error) = self.workers.submit(
            scene_id,
            &cancel,
            Job::EvictCache { budget_bytes: DISK_CACHE_BUDGET_BYTES, keep },
        ) {
            warn!(%error, "failed to submit startup cache eviction");
        }
    }

    fn next_scene_id(&mut self) -> SceneId {
        let id = SceneId(self.next_scene);
        self.next_scene = self.next_scene.saturating_add(1);
        id
    }

    fn next_open_id(&mut self) -> OpenId {
        let id = OpenId(self.next_open);
        self.next_open = self.next_open.saturating_add(1);
        id
    }

    fn next_ticket(&mut self) -> Ticket {
        let ticket = Ticket::new(self.next_ticket);
        self.next_ticket = self.next_ticket.saturating_add(1);
        ticket
    }
}

fn classify_file_result(latest_open: &mut Option<Ticket>, result: FileResult) -> FileEvent {
    match result {
        FileResult::Opened { ticket, result, recent } => {
            if *latest_open != Some(ticket) {
                return FileEvent::Superseded { ticket };
            }
            *latest_open = None;
            match result {
                Ok(map) => FileEvent::Opened { ticket, map, recent },
                Err(error) => FileEvent::OpenFailed { ticket, error },
            }
        }
        FileResult::Listed { ticket, result, recent } => {
            FileEvent::Listed { ticket, result, recent }
        }
        FileResult::ProjectOpened { ticket, result } => {
            let current = *latest_open == Some(ticket);
            if current {
                *latest_open = None;
            }
            match result {
                Ok(OpenedProject { project, map, recent_projects, recent_maps }) => {
                    FileEvent::ProjectOpened {
                        ticket,
                        project,
                        map: current.then_some(map),
                        recent_projects,
                        recent_maps,
                    }
                }
                Err(error) => FileEvent::ProjectOpenFailed { ticket, error },
            }
        }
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
