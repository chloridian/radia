mod convert;
mod scenes;

use std::{collections::VecDeque, net::SocketAddr, time::Duration};

pub use convert::{
    capture_target, cvar_states, cvar_value, cvar_values, objects, pass_ms, profile, resources,
    saved_views, scene_list, scene_status, scene_target, stats_ms, vram_state,
};
use mcp::{
    Change, ChangeId, ChangeStatus, McpServer, Pending, QUEUE_LIMIT, Reply, Request, ToolError,
};
use render::WakeMain;
pub use scenes::SceneRequests;
use tracing::{error, warn};

const CLOSE_LIMIT: Duration = Duration::from_secs(1);
const KEPT_RESULTS: usize = 256;

enum Server {
    Off,
    Running(McpServer),
    Failed(String),
}

pub struct McpBridge {
    server: Server,
    wake: WakeMain,
    changes: VecDeque<Pending>,
    results: VecDeque<(ChangeId, ChangeStatus)>,
    quit: bool,
}

impl McpBridge {
    pub fn start(wake: WakeMain, enabled: bool) -> Self {
        let server = match enabled.then(|| McpServer::start(WakeMain::clone(&wake))) {
            None => Server::Off,
            Some(Ok(server)) => Server::Running(server),
            Some(Err(error)) => {
                warn!(%error, "the MCP server couldn't start");
                Server::Failed(error.to_string())
            }
        };
        Self {
            server,
            wake,
            changes: VecDeque::with_capacity(QUEUE_LIMIT),
            results: VecDeque::with_capacity(KEPT_RESULTS),
            quit: false,
        }
    }

    pub fn error(&self) -> Option<&str> {
        match &self.server {
            Server::Off | Server::Running(_) => None,
            Server::Failed(error) => Some(error),
        }
    }

    pub fn address(&self) -> Option<SocketAddr> {
        match &self.server {
            Server::Running(server) => Some(server.address()),
            Server::Off | Server::Failed(_) => None,
        }
    }

    pub fn quit_requested(&self) -> bool {
        self.quit
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty()
    }

    pub fn close(&mut self) {
        for pending in self.changes.drain(..) {
            pending.reply(Err(ToolError::Closed));
        }
        if let Server::Running(server) = &mut self.server {
            server.close(CLOSE_LIMIT);
        }
    }

    pub fn answer(&mut self, mut benchmark_running: bool, mut handle: impl FnMut(Pending) -> bool) {
        profiler::scope!("MCPBridge.Answer");
        let Server::Running(server) = &self.server else {
            return;
        };
        let mut drained = 0;
        let mut abandoned = Vec::new();
        while drained < QUEUE_LIMIT
            && let Some(pending) = server.next()
        {
            drained += 1;
            if pending.is_abandoned() {
                continue;
            }
            match pending.request() {
                &Request::Change(id, _) if benchmark_running => {
                    record_result(
                        &mut self.results,
                        id,
                        ChangeStatus::NotApplied { reason: "a benchmark is running".to_owned() },
                    );
                    pending.reply(Err(ToolError::BenchmarkRunning));
                }
                Request::Change(..) if self.changes.len() == QUEUE_LIMIT => {
                    pending.reply(Err(ToolError::Busy));
                }
                Request::Change(..) => self.changes.push_back(pending),
                &Request::GetChange(id) => pending.reply(Ok(Reply::Change(id, self.status(id)))),
                Request::Quit => {
                    self.quit = true;
                    pending.reply(Ok(Reply::Quitting));
                }
                Request::Read(_)
                | Request::ListScenes(_)
                | Request::OpenScene { .. }
                | Request::SetEnvironment { .. }
                | Request::Capture(_)
                | Request::ReadPixels(_)
                | Request::CompareCaptures(_)
                | Request::SetRecording(_)
                | Request::StartBenchmark
                | Request::GetBenchmark
                | Request::CancelBenchmark
                | Request::SimulateDeviceLoss => {
                    let was_running = benchmark_running;
                    benchmark_running = handle(pending);
                    if !was_running && benchmark_running {
                        reject_queued_changes(&mut self.changes, &mut self.results);
                    }
                }
            }
        }
        self.changes.retain(|pending| {
            let keep = !pending.is_abandoned();
            if !keep {
                abandoned.extend(change_id(pending));
            }
            keep
        });
        for id in abandoned {
            record_result(&mut self.results, id, not_started());
        }
        if let Server::Running(server) = &self.server
            && let Some(reason) = server.exited()
        {
            error!(%reason, "the MCP server stopped");
            self.server = Server::Failed(reason.to_owned());
        } else if drained == QUEUE_LIMIT {
            (self.wake)();
        }
    }

    pub fn apply_changes(
        &mut self,
        frame: u64,
        mut apply: impl FnMut(&Change) -> Result<(), String>,
    ) {
        while let Some(pending) = self.changes.pop_front() {
            let Request::Change(id, change) = pending.request() else {
                continue;
            };
            let id = *id;
            let status = if pending.is_abandoned() {
                not_started()
            } else {
                match apply(change) {
                    Ok(()) => ChangeStatus::Applied { frame },
                    Err(error) => ChangeStatus::Failed { error },
                }
            };
            record_result(&mut self.results, id, status.clone());
            pending.reply(Ok(Reply::Change(id, status)));
        }
    }

    fn status(&self, id: ChangeId) -> ChangeStatus {
        if self.changes.iter().any(|pending| change_id(pending) == Some(id)) {
            return ChangeStatus::Waiting;
        }
        self.results
            .iter()
            .find(|(done, _)| *done == id)
            .map_or(ChangeStatus::Unknown, |(_, status)| status.clone())
    }
}

fn record_result(
    results: &mut VecDeque<(ChangeId, ChangeStatus)>,
    id: ChangeId,
    status: ChangeStatus,
) {
    if results.len() == KEPT_RESULTS {
        results.pop_front();
    }
    results.push_back((id, status));
}

fn reject_queued_changes(
    changes: &mut VecDeque<Pending>,
    results: &mut VecDeque<(ChangeId, ChangeStatus)>,
) {
    while let Some(pending) = changes.pop_front() {
        if let Some(id) = change_id(&pending) {
            record_result(
                results,
                id,
                ChangeStatus::NotApplied { reason: "a benchmark is running".to_owned() },
            );
        }
        pending.reply(Err(ToolError::BenchmarkRunning));
    }
}

fn change_id(pending: &Pending) -> Option<ChangeId> {
    match pending.request() {
        Request::Change(id, _) => Some(*id),
        _ => None,
    }
}

fn not_started() -> ChangeStatus {
    ChangeStatus::NotApplied { reason: "canceled or timed out before it started".to_owned() }
}
