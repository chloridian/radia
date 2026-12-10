use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    thread::{self, JoinHandle},
    time::Duration,
};

use assets::{
    AssetRegistry, MapError, MapFile, MetaPolicy, Project, ProjectMap, ProjectMapError, RecentMap,
    RecentMaps, Wake, find_map, list_maps,
};
use thiserror::Error;
use tracing::{trace, warn};

pub(super) const MAX_FILE_REQUESTS: usize = 8;
const TEST_MAP_NAME: &str = "test";
const SHADOW_TEST_MAP_NAME: &str = "shadow_test";
const CULLING_STRESS_MAP_NAME: &str = "culling_stress";
const MAP_SUFFIX: &str = ".map";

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
pub enum MapTarget {
    Name(String),
    Path(PathBuf),
}

impl MapTarget {
    pub fn from_arg(value: &str) -> Self {
        if value != TEST_MAP_NAME
            && value != SHADOW_TEST_MAP_NAME
            && value != CULLING_STRESS_MAP_NAME
            && (value.ends_with(MAP_SUFFIX) || value.contains(['/', '\\', ':']))
        {
            Self::Path(PathBuf::from(value))
        } else {
            Self::Name(value.to_owned())
        }
    }
}

#[derive(Debug)]
pub enum OpenedMap {
    Test,
    ShadowTest,
    CullingStress,
    File(Box<MapFile>),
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
    #[error("too many map requests are waiting")]
    Busy,
    #[error("the map file thread stopped")]
    Closed,
}

#[derive(Debug)]
pub(super) enum FileRequest {
    Open { ticket: Ticket, target: MapTarget },
    List { ticket: Ticket },
}

#[derive(Debug)]
pub(super) enum FileResult {
    Opened { ticket: Ticket, result: Result<OpenedMap, OpenError>, recent: Vec<RecentMap> },
    Listed { ticket: Ticket, result: Result<Vec<ProjectMap>, OpenError>, recent: Vec<RecentMap> },
}

struct OpenProject {
    project: Project,
    registry: AssetRegistry,
}

pub(super) struct MapFiles {
    requests: SyncSender<FileRequest>,
    results: Receiver<FileResult>,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl MapFiles {
    pub(super) fn start(
        project: Option<Project>,
        meta_policy: MetaPolicy,
        recent_path: Option<PathBuf>,
        wake: Wake,
    ) -> io::Result<Self> {
        let (request_tx, request_rx) = mpsc::sync_channel(MAX_FILE_REQUESTS);
        let (result_tx, result_rx) = mpsc::sync_channel(MAX_FILE_REQUESTS);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new().name("map-files".to_owned()).spawn(move || {
            run_worker(
                project,
                meta_policy,
                recent_path.as_deref(),
                &request_rx,
                &result_tx,
                &wake,
                &done_tx,
            )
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

    pub(super) fn open(&self, ticket: Ticket, target: MapTarget) -> Result<(), RequestError> {
        self.send(FileRequest::Open { ticket, target })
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
                    warn!("the map file thread panicked");
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                warn!("the map file thread didn't stop in time");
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

fn run_worker(
    project: Option<Project>,
    meta_policy: MetaPolicy,
    recent_path: Option<&Path>,
    requests: &Receiver<FileRequest>,
    results: &SyncSender<FileResult>,
    wake: &Wake,
    done: &SyncSender<()>,
) {
    let open = project.map(|project| {
        let registry = AssetRegistry::scan(&project, meta_policy);
        OpenProject { project, registry }
    });
    let mut recent = recent_path.map(RecentMaps::load).unwrap_or_default();
    while let Ok(request) = requests.recv() {
        let result = match request {
            FileRequest::Open { ticket, target } => {
                let result = open_target(open.as_ref(), &target);
                if let Ok(OpenedMap::File(ref file)) = result {
                    recent.record(file.name.clone(), file.path.clone());
                    if let Some(path) = recent_path
                        && let Err(error) = recent.save(path)
                    {
                        warn!(path = %path.display(), %error, "couldn't save recent maps");
                    }
                }
                FileResult::Opened { ticket, result, recent: recent.entries().to_vec() }
            }
            FileRequest::List { ticket } => FileResult::Listed {
                ticket,
                result: list_project_maps(open.as_ref()),
                recent: recent.entries().to_vec(),
            },
        };
        if results.send(result).is_err() {
            break;
        }
        wake();
    }
    if done.send(()).is_err() {
        trace!("the map file thread finished after its receiver closed");
    }
}

fn open_target(open: Option<&OpenProject>, target: &MapTarget) -> Result<OpenedMap, OpenError> {
    match target {
        MapTarget::Name(name) if name == TEST_MAP_NAME => Ok(OpenedMap::Test),
        MapTarget::Name(name) if name == SHADOW_TEST_MAP_NAME => Ok(OpenedMap::ShadowTest),
        MapTarget::Name(name) if name == CULLING_STRESS_MAP_NAME => Ok(OpenedMap::CullingStress),
        MapTarget::Name(name) => {
            let Some(open) = open else {
                return Err(OpenError::NotFound(format!(
                    "map \"{name}\" wasn't found because no project is open"
                )));
            };
            match find_map(&open.project, name) {
                Ok(path) => read_file(open, &path),
                Err(ProjectMapError::NotFound { .. }) => {
                    Err(OpenError::NotFound(format!("map \"{name}\" isn't in the project")))
                }
                Err(error) => Err(OpenError::Invalid(error.to_string())),
            }
        }
        MapTarget::Path(path) => match open {
            Some(open) => read_file(open, path),
            None => Err(OpenError::Invalid(format!(
                "map {} can't be opened because no project is open",
                path.display()
            ))),
        },
    }
}

fn read_file(open: &OpenProject, path: &Path) -> Result<OpenedMap, OpenError> {
    match assets::read_map(path, &open.project, &open.registry) {
        Ok(file) => Ok(OpenedMap::File(Box::new(file))),
        Err(MapError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
            Err(OpenError::NotFound(format!("map {} wasn't found", path.display())))
        }
        Err(error) => Err(OpenError::Invalid(error.to_string())),
    }
}

fn list_project_maps(open: Option<&OpenProject>) -> Result<Vec<ProjectMap>, OpenError> {
    match open {
        Some(open) => {
            list_maps(&open.project).map_err(|error| OpenError::Invalid(error.to_string()))
        }
        None => Ok(Vec::new()),
    }
}
