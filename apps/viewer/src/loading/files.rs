use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    thread::{self, JoinHandle},
    time::Duration,
};

use assets::{
    AssetRegistry, MetaPolicy, Project, ProjectScene, ProjectSceneError, RecentProjects, Scene,
    SceneError, Wake, find_scene, list_scenes,
};
use thiserror::Error;
use tracing::{info, trace, warn};
use world::PreparedScene;

use super::project::save_recent;

pub(super) const MAX_FILE_REQUESTS: usize = 8;
const TEST_SCENE_NAME: &str = "test";
const SHADOW_TEST_SCENE_NAME: &str = "shadow_test";
const CULLING_STRESS_SCENE_NAME: &str = "culling_stress";
const SCENE_SUFFIX: &str = ".scn";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ticket(u64);

impl Ticket {
    pub(super) const fn new(value: u64) -> Self {
        Self(value)
    }

    #[cfg(test)]
    pub const fn from_raw(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneTarget {
    Name(String),
    Path(PathBuf),
}

impl SceneTarget {
    pub fn from_arg(value: &str) -> Self {
        if value != TEST_SCENE_NAME
            && value != SHADOW_TEST_SCENE_NAME
            && value != CULLING_STRESS_SCENE_NAME
            && (value.ends_with(SCENE_SUFFIX) || value.contains(['/', '\\', ':']))
        {
            Self::Path(PathBuf::from(value))
        } else {
            Self::Name(value.to_owned())
        }
    }
}

#[derive(Debug)]
pub enum OpenedScene {
    Test,
    ShadowTest,
    CullingStress,
    File { scene: Box<Scene>, entities: PreparedScene },
}

#[derive(Debug)]
pub struct OpenedProject {
    pub project: Project,
    pub scene: OpenedScene,
    pub recent_projects: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum OpenError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum RequestError {
    #[error("too many scene requests are waiting")]
    Busy,
    #[error("the scene file thread stopped")]
    Closed,
}

#[derive(Debug)]
pub(super) enum FileRequest {
    Open { ticket: Ticket, target: SceneTarget },
    OpenProject { ticket: Ticket, path: PathBuf },
    List { ticket: Ticket },
}

#[derive(Debug)]
pub(super) enum FileResult {
    Opened { ticket: Ticket, result: Result<OpenedScene, OpenError> },
    Listed { ticket: Ticket, result: Result<Vec<ProjectScene>, OpenError> },
    ProjectOpened { ticket: Ticket, result: Result<OpenedProject, OpenError> },
}

struct OpenProject {
    project: Project,
    registry: AssetRegistry,
}

impl OpenProject {
    fn scan(project: Project, meta_policy: MetaPolicy) -> Self {
        let registry = AssetRegistry::scan(&project, meta_policy);
        Self { project, registry }
    }
}

pub(super) struct SceneFiles {
    requests: SyncSender<FileRequest>,
    results: Receiver<FileResult>,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl SceneFiles {
    pub(super) fn start(
        project: Option<Project>,
        meta_policy: MetaPolicy,
        recent_projects: RecentProjects,
        recent_projects_path: Option<PathBuf>,
        wake: Wake,
    ) -> io::Result<Self> {
        let (request_tx, request_rx) = mpsc::sync_channel(MAX_FILE_REQUESTS);
        let (result_tx, result_rx) = mpsc::sync_channel(MAX_FILE_REQUESTS);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new().name("scene-files".to_owned()).spawn(move || {
            let worker = Worker {
                open: project.map(|project| OpenProject::scan(project, meta_policy)),
                meta_policy,
                recent_projects,
                recent_projects_path,
            };
            run_worker(worker, &request_rx, &result_tx, &wake, &done_tx)
        })?;
        Ok(Self { requests: request_tx, results: result_rx, done: done_rx, thread: Some(thread) })
    }

    #[cfg(test)]
    pub(super) fn without_thread() -> (Self, Receiver<FileRequest>, SyncSender<FileResult>) {
        let (request_tx, request_rx) = mpsc::sync_channel(MAX_FILE_REQUESTS);
        let (result_tx, result_rx) = mpsc::sync_channel(MAX_FILE_REQUESTS);
        let (_done_tx, done_rx) = mpsc::sync_channel(1);
        (
            Self { requests: request_tx, results: result_rx, done: done_rx, thread: None },
            request_rx,
            result_tx,
        )
    }

    pub(super) fn open(&self, ticket: Ticket, target: SceneTarget) -> Result<(), RequestError> {
        self.send(FileRequest::Open { ticket, target })
    }

    pub(super) fn open_project(&self, ticket: Ticket, path: PathBuf) -> Result<(), RequestError> {
        self.send(FileRequest::OpenProject { ticket, path })
    }

    pub(super) fn list(&self, ticket: Ticket) -> Result<(), RequestError> {
        self.send(FileRequest::List { ticket })
    }

    pub(super) fn try_recv(&self) -> Option<FileResult> {
        self.results.try_recv().ok()
    }

    #[cfg(test)]
    pub(super) fn recv_timeout(&self, limit: Duration) -> Result<FileResult, RecvTimeoutError> {
        self.results.recv_timeout(limit)
    }

    pub(super) fn close(self, limit: Duration) {
        let Self { requests, results, done, thread } = self;
        drop(requests);
        drop(results);
        let Some(thread) = thread else {
            return;
        };
        match done.recv_timeout(limit) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if thread.join().is_err() {
                    warn!("the scene file thread panicked");
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                warn!("the scene file thread didn't stop in time");
            }
        }
    }

    fn send(&self, request: FileRequest) -> Result<(), RequestError> {
        self.requests.try_send(request).map_err(|error| match error {
            TrySendError::Full(_) => RequestError::Busy,
            TrySendError::Disconnected(_) => RequestError::Closed,
        })
    }
}

struct Worker {
    open: Option<OpenProject>,
    meta_policy: MetaPolicy,
    recent_projects: RecentProjects,
    recent_projects_path: Option<PathBuf>,
}

impl Worker {
    fn handle(&mut self, request: FileRequest) -> FileResult {
        match request {
            FileRequest::Open { ticket, target } => {
                FileResult::Opened { ticket, result: open_target(self.open.as_ref(), &target) }
            }
            FileRequest::OpenProject { ticket, path } => {
                FileResult::ProjectOpened { ticket, result: self.open_project(&path) }
            }
            FileRequest::List { ticket } => {
                FileResult::Listed { ticket, result: list_project_scenes(self.open.as_ref()) }
            }
        }
    }

    fn open_project(&mut self, path: &Path) -> Result<OpenedProject, OpenError> {
        let project = Project::open(path).map_err(|error| OpenError::Invalid(error.to_string()))?;
        let open = OpenProject::scan(project, self.meta_policy);
        let startup = open.project.root().join(open.project.startup());
        let scene = read_file(&open, &startup).map_err(|error| {
            OpenError::Invalid(format!(
                "project \"{}\" has no usable startup scene: {error}",
                open.project.title()
            ))
        })?;
        info!(title = open.project.title(), root = %open.project.root().display(), "opened project");
        self.recent_projects.record(open.project.root().to_owned());
        save_recent(&self.recent_projects, self.recent_projects_path.as_deref());
        let project = open.project.clone();
        self.open = Some(open);
        Ok(OpenedProject {
            project,
            scene,
            recent_projects: self.recent_projects.entries().to_vec(),
        })
    }
}

fn run_worker(
    mut worker: Worker,
    requests: &Receiver<FileRequest>,
    results: &SyncSender<FileResult>,
    wake: &Wake,
    done: &SyncSender<()>,
) {
    while let Ok(request) = requests.recv() {
        if results.send(worker.handle(request)).is_err() {
            break;
        }
        wake();
    }
    if done.send(()).is_err() {
        trace!("the scene file thread finished after its receiver closed");
    }
}

fn open_target(open: Option<&OpenProject>, target: &SceneTarget) -> Result<OpenedScene, OpenError> {
    match target {
        SceneTarget::Name(name) if name == TEST_SCENE_NAME => Ok(OpenedScene::Test),
        SceneTarget::Name(name) if name == SHADOW_TEST_SCENE_NAME => Ok(OpenedScene::ShadowTest),
        SceneTarget::Name(name) if name == CULLING_STRESS_SCENE_NAME => {
            Ok(OpenedScene::CullingStress)
        }
        SceneTarget::Name(name) => {
            let Some(open) = open else {
                return Err(OpenError::NotFound(format!(
                    "scene \"{name}\" wasn't found because no project is open"
                )));
            };
            match find_scene(&open.project, name) {
                Ok(path) => read_file(open, &path),
                Err(ProjectSceneError::NotFound { .. }) => {
                    Err(OpenError::NotFound(format!("scene \"{name}\" isn't in the project")))
                }
                Err(error) => Err(OpenError::Invalid(error.to_string())),
            }
        }
        SceneTarget::Path(path) => match open {
            Some(open) => read_file(open, path),
            None => Err(OpenError::Invalid(format!(
                "scene {} can't be opened because no project is open",
                path.display()
            ))),
        },
    }
}

fn read_file(open: &OpenProject, path: &Path) -> Result<OpenedScene, OpenError> {
    let scene = match assets::read_scene(path, &open.project, &open.registry) {
        Ok(scene) => scene,
        Err(SceneError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            return Err(OpenError::NotFound(format!("scene {} wasn't found", path.display())));
        }
        Err(error) => return Err(OpenError::Invalid(error.to_string())),
    };
    let entities = PreparedScene::new(&scene.file).map_err(|error| {
        OpenError::Invalid(format!("scene {} can't be placed: {error}", path.display()))
    })?;
    Ok(OpenedScene::File { scene: Box::new(scene), entities })
}

fn list_project_scenes(open: Option<&OpenProject>) -> Result<Vec<ProjectScene>, OpenError> {
    match open {
        Some(open) => {
            list_scenes(&open.project).map_err(|error| OpenError::Invalid(error.to_string()))
        }
        None => Ok(Vec::new()),
    }
}
