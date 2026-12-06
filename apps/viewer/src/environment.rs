use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use assets::{HdrError, MAX_HDR_BYTES};
use mcp::{EnvironmentState, Pending, ToolError};
use render::{EnvironmentMap, EnvironmentMapError, WakeMain};
use thiserror::Error;
use tracing::{trace, warn};

const MAX_ENVIRONMENT_REQUESTS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveEnvironment {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct EnvironmentUiStatus<'a> {
    pub active: Option<&'a ActiveEnvironment>,
    pub loading: Option<&'a Path>,
    pub error: Option<&'a str>,
}

#[derive(Debug, Error)]
enum EnvironmentLoadError {
    #[error("environment map {} wasn't found", path.display())]
    NotFound { path: PathBuf },
    #[error("couldn't read environment map {}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("environment map {} is larger than {} MiB", path.display(), MAX_HDR_BYTES / (1024 * 1024))]
    TooLarge { path: PathBuf },
    #[error("invalid environment map {}: {source}", path.display())]
    Decode { path: PathBuf, source: HdrError },
    #[error("invalid environment map {}: {source}", path.display())]
    Map { path: PathBuf, source: EnvironmentMapError },
}

impl EnvironmentLoadError {
    fn into_tool_error(self) -> ToolError {
        match self {
            Self::NotFound { .. } => ToolError::NotFound(self.to_string()),
            Self::TooLarge { .. } | Self::Decode { source: HdrError::TooLarge { .. }, .. } => {
                ToolError::TooLarge(self.to_string())
            }
            Self::Io { .. } | Self::Decode { .. } | Self::Map { .. } => {
                ToolError::InvalidArguments(self.to_string())
            }
        }
    }
}

struct LoadRequest {
    ticket: u64,
    path: PathBuf,
}

struct LoadResult {
    ticket: u64,
    path: PathBuf,
    result: Result<Arc<EnvironmentMap>, EnvironmentLoadError>,
}

pub struct LoadedEnvironment {
    pub map: Arc<EnvironmentMap>,
    pub state: EnvironmentState,
    pub waiter: Option<Pending>,
}

pub struct EnvironmentLoader {
    requests: SyncSender<LoadRequest>,
    results: Receiver<LoadResult>,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
    next_ticket: u64,
    latest_ticket: Option<u64>,
    waiter: Option<(u64, Pending)>,
    active: Option<ActiveEnvironment>,
    loading: Option<PathBuf>,
    error: Option<String>,
}

impl EnvironmentLoader {
    pub fn start(wake: WakeMain) -> io::Result<Self> {
        let (request_tx, request_rx) = mpsc::sync_channel(MAX_ENVIRONMENT_REQUESTS);
        let (result_tx, result_rx) = mpsc::sync_channel(MAX_ENVIRONMENT_REQUESTS);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let thread = thread::Builder::new().name("environment".to_owned()).spawn(move || {
            run_worker(&request_rx, &result_tx, &wake, &done_tx);
        })?;
        Ok(Self {
            requests: request_tx,
            results: result_rx,
            done: done_rx,
            thread: Some(thread),
            next_ticket: 1,
            latest_ticket: None,
            waiter: None,
            active: None,
            loading: None,
            error: None,
        })
    }

    pub fn request_load(
        &mut self,
        path: PathBuf,
        waiter: Option<Pending>,
    ) -> Result<(), ToolError> {
        let ticket = self.next_ticket;
        self.next_ticket = self.next_ticket.saturating_add(1);
        if let Err(error) = self.requests.try_send(LoadRequest { ticket, path: path.clone() }) {
            let tool_error = match error {
                TrySendError::Full(_) => ToolError::Busy,
                TrySendError::Disconnected(_) => ToolError::Closed,
            };
            if let Some(pending) = waiter
                && !pending.is_abandoned()
            {
                pending.reply(Err(tool_error.clone()));
            }
            return Err(tool_error);
        }
        if let Some((_, old)) = self.waiter.take()
            && !old.is_abandoned()
        {
            old.reply(Err(ToolError::Superseded));
        }
        self.latest_ticket = Some(ticket);
        self.loading = Some(path);
        self.error = None;
        if let Some(pending) = waiter {
            self.waiter = Some((ticket, pending));
        }
        Ok(())
    }

    pub fn clear(&mut self) -> EnvironmentState {
        self.latest_ticket = None;
        self.loading = None;
        self.active = None;
        self.error = None;
        if let Some((_, old)) = self.waiter.take()
            && !old.is_abandoned()
        {
            old.reply(Err(ToolError::Superseded));
        }
        self.mcp_state()
    }

    pub fn poll(&mut self) -> Option<LoadedEnvironment> {
        if self.waiter.as_ref().is_some_and(|(_, pending)| pending.is_abandoned()) {
            self.waiter = None;
        }
        let mut latest_loaded = None;
        while let Ok(message) = self.results.try_recv() {
            if self.latest_ticket != Some(message.ticket) {
                continue;
            }
            self.latest_ticket = None;
            self.loading = None;
            let waiter = self
                .waiter
                .take_if(|(ticket, _)| *ticket == message.ticket)
                .map(|(_, pending)| pending);
            match message.result {
                Ok(map) => {
                    self.active = Some(ActiveEnvironment {
                        path: message.path,
                        width: map.width(),
                        height: map.height(),
                    });
                    self.error = None;
                    let state = self.mcp_state();
                    latest_loaded = Some(LoadedEnvironment { map, state, waiter });
                }
                Err(error) => {
                    warn!(path = %message.path.display(), %error, "failed to load environment map");
                    self.error = Some(error.to_string());
                    if let Some(pending) = waiter
                        && !pending.is_abandoned()
                    {
                        pending.reply(Err(error.into_tool_error()));
                    }
                }
            }
        }
        latest_loaded
    }

    #[must_use]
    pub fn mcp_state(&self) -> EnvironmentState {
        match &self.active {
            Some(active) => EnvironmentState {
                mode: "equirectangular",
                path: Some(active.path.to_string_lossy().into_owned()),
                width: Some(active.width),
                height: Some(active.height),
            },
            None => EnvironmentState { mode: "procedural", path: None, width: None, height: None },
        }
    }

    #[must_use]
    pub fn ui_status(&self) -> EnvironmentUiStatus<'_> {
        EnvironmentUiStatus {
            active: self.active.as_ref(),
            loading: self.loading.as_deref(),
            error: self.error.as_deref(),
        }
    }

    pub fn close(mut self, limit: Duration) {
        if let Some((_, pending)) = self.waiter.take()
            && !pending.is_abandoned()
        {
            pending.reply(Err(ToolError::Closed));
        }
        let Self { requests, results, done, thread, .. } = self;
        drop(requests);
        drop(results);
        let Some(thread) = thread else {
            return;
        };
        match done.recv_timeout(limit) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if thread.join().is_err() {
                    warn!("the environment loader thread panicked");
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                warn!("the environment loader thread didn't stop in time");
            }
        }
    }
}

fn run_worker(
    requests: &Receiver<LoadRequest>,
    results: &SyncSender<LoadResult>,
    wake: &WakeMain,
    done: &SyncSender<()>,
) {
    while let Ok(request) = requests.recv() {
        let result = load_environment(&request.path);
        if results.send(LoadResult { ticket: request.ticket, path: request.path, result }).is_err()
        {
            break;
        }
        wake();
    }
    if done.send(()).is_err() {
        trace!("the environment loader thread finished after its receiver closed");
    }
}

fn load_environment(path: &Path) -> Result<Arc<EnvironmentMap>, EnvironmentLoadError> {
    let file = File::open(path).map_err(|source| {
        if source.kind() == io::ErrorKind::NotFound {
            EnvironmentLoadError::NotFound { path: path.to_owned() }
        } else {
            EnvironmentLoadError::Io { path: path.to_owned(), source }
        }
    })?;
    let mut bytes = Vec::new();
    file.take(MAX_HDR_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| EnvironmentLoadError::Io { path: path.to_owned(), source })?;
    if bytes.len() > MAX_HDR_BYTES {
        return Err(EnvironmentLoadError::TooLarge { path: path.to_owned() });
    }
    let decoded = assets::decode_environment_map(&bytes)
        .map_err(|source| EnvironmentLoadError::Decode { path: path.to_owned(), source })?;
    let map = EnvironmentMap::new(decoded.width, decoded.height, decoded.rgba16f)
        .map_err(|source| EnvironmentLoadError::Map { path: path.to_owned(), source })?;
    Ok(Arc::new(map))
}
