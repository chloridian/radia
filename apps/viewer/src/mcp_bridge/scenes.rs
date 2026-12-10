use std::mem;

use mcp::{Page, Pending, QUEUE_LIMIT, Reply, ToolError};

use super::scene_status;
use crate::loading::{LoadPhase, OpenId, SceneStatus, Ticket};

pub trait Responder {
    fn is_abandoned(&self) -> bool;
    fn reply(self, reply: Result<Reply, ToolError>);
}

impl Responder for Pending {
    fn is_abandoned(&self) -> bool {
        Self::is_abandoned(self)
    }

    fn reply(self, reply: Result<Reply, ToolError>) {
        Self::reply(self, reply);
    }
}

pub struct SceneRequests<P = Pending> {
    opens: Vec<(Ticket, P, bool)>,
    lists: Vec<(Ticket, P, Page)>,
    loads: Vec<(OpenId, P)>,
    captures: Vec<P>,
}

impl<P: Responder> SceneRequests<P> {
    pub fn can_open(&mut self) -> bool {
        self.prune();
        self.opens.len() < QUEUE_LIMIT
    }

    pub fn can_list(&mut self) -> bool {
        self.prune();
        self.lists.len() < QUEUE_LIMIT
    }

    pub fn push_open(&mut self, ticket: Ticket, pending: P, wait: bool) {
        self.prune();
        if pending.is_abandoned() {
            return;
        }
        if self.opens.len() >= QUEUE_LIMIT {
            pending.reply(Err(ToolError::Busy));
            return;
        }
        self.opens.push((ticket, pending, wait));
    }

    pub fn push_list(&mut self, ticket: Ticket, pending: P, page: Page) {
        self.prune();
        if pending.is_abandoned() {
            return;
        }
        if self.lists.len() >= QUEUE_LIMIT {
            pending.reply(Err(ToolError::Busy));
            return;
        }
        self.lists.push((ticket, pending, page));
    }

    pub fn push_load(&mut self, open: OpenId, pending: P) {
        self.prune();
        if pending.is_abandoned() {
            return;
        }
        if self.loads.len() >= QUEUE_LIMIT {
            pending.reply(Err(ToolError::Busy));
            return;
        }
        self.loads.push((open, pending));
    }

    pub fn push_capture(&mut self, pending: P) {
        self.prune();
        if pending.is_abandoned() {
            return;
        }
        if self.captures.len() >= QUEUE_LIMIT {
            pending.reply(Err(ToolError::Busy));
            return;
        }
        self.captures.push(pending);
    }

    pub fn take_ready_captures(&mut self, loading: bool) -> Vec<P> {
        self.prune();
        if loading {
            return Vec::new();
        }
        mem::take(&mut self.captures)
    }

    pub fn take_open(&mut self, ticket: Ticket) -> Option<(P, bool)> {
        self.prune();
        let index = self.opens.iter().position(|(stored, _, _)| *stored == ticket)?;
        let (_, pending, wait) = self.opens.swap_remove(index);
        Some((pending, wait))
    }

    pub fn take_list(&mut self, ticket: Ticket) -> Option<(P, Page)> {
        self.prune();
        let index = self.lists.iter().position(|(stored, _, _)| *stored == ticket)?;
        let (_, pending, page) = self.lists.swap_remove(index);
        Some((pending, page))
    }

    pub fn finish_loads(&mut self, status: Option<&SceneStatus>) {
        self.prune();
        let Some(status) = status else {
            return;
        };
        let mut remaining = Vec::with_capacity(self.loads.len());
        for (open, pending) in mem::take(&mut self.loads) {
            if pending.is_abandoned() {
                continue;
            }
            if open != status.open {
                pending.reply(Err(ToolError::Superseded));
            } else if matches!(status.phase, LoadPhase::Loaded | LoadPhase::Failed) {
                pending.reply(Ok(Reply::Scene(Box::new(scene_status(status)))));
            } else {
                remaining.push((open, pending));
            }
        }
        self.loads = remaining;
    }

    pub fn close(&mut self) {
        for (_, pending, _) in self.opens.drain(..) {
            if !pending.is_abandoned() {
                pending.reply(Err(ToolError::Closed));
            }
        }
        for (_, pending, _) in self.lists.drain(..) {
            if !pending.is_abandoned() {
                pending.reply(Err(ToolError::Closed));
            }
        }
        for (_, pending) in self.loads.drain(..) {
            if !pending.is_abandoned() {
                pending.reply(Err(ToolError::Closed));
            }
        }
        for pending in self.captures.drain(..) {
            if !pending.is_abandoned() {
                pending.reply(Err(ToolError::Closed));
            }
        }
    }

    fn prune(&mut self) {
        self.opens.retain(|(_, pending, _)| !pending.is_abandoned());
        self.lists.retain(|(_, pending, _)| !pending.is_abandoned());
        self.loads.retain(|(_, pending)| !pending.is_abandoned());
        self.captures.retain(|pending| !pending.is_abandoned());
    }
}

impl<P> Default for SceneRequests<P> {
    fn default() -> Self {
        Self { opens: Vec::new(), lists: Vec::new(), loads: Vec::new(), captures: Vec::new() }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        assert_matches,
        sync::mpsc::{self, Receiver, SyncSender},
    };

    use mcp::SceneLoadStatus;

    use super::*;

    struct TestPending {
        sender: SyncSender<Result<Reply, ToolError>>,
        abandoned: bool,
    }

    impl TestPending {
        fn pair() -> (Self, Receiver<Result<Reply, ToolError>>) {
            let (sender, receiver) = mpsc::sync_channel(1);
            (Self { sender, abandoned: false }, receiver)
        }
    }

    impl Responder for TestPending {
        fn is_abandoned(&self) -> bool {
            self.abandoned
        }

        fn reply(self, reply: Result<Reply, ToolError>) {
            drop(self.sender.send(reply));
        }
    }

    fn scene_status_for(open: u64, phase: LoadPhase) -> SceneStatus {
        SceneStatus {
            open: OpenId::new(open),
            name: "sponza".to_owned(),
            path: None,
            load: None,
            phase,
            jobs_submitted: 1,
            jobs_waiting: usize::from(phase == LoadPhase::Loading),
            jobs_loaded: usize::from(phase == LoadPhase::Loaded),
            error_count: 0,
            errors: Vec::new(),
            upload_pending_bytes: 0,
            cpu_budget_in_use_bytes: 0,
            cpu_budget_bytes: 1024,
        }
    }

    #[test]
    fn waiting_open_is_superseded_by_newer_scene() {
        let mut requests = SceneRequests::default();
        let (pending, reply_rx) = TestPending::pair();
        requests.push_load(OpenId::new(1), pending);

        let newer = scene_status_for(2, LoadPhase::Loading);
        requests.finish_loads(Some(&newer));

        assert_eq!(reply_rx.try_recv(), Ok(Err(ToolError::Superseded)));
    }

    #[test]
    fn waiting_open_replies_when_loaded() {
        let mut requests = SceneRequests::default();
        let (pending, reply_rx) = TestPending::pair();
        requests.push_load(OpenId::new(1), pending);

        let loading = scene_status_for(1, LoadPhase::Loading);
        requests.finish_loads(Some(&loading));
        assert!(reply_rx.try_recv().is_err());

        let loaded = scene_status_for(1, LoadPhase::Loaded);
        requests.finish_loads(Some(&loaded));
        let reply = reply_rx.try_recv().expect("expected loaded reply");
        assert_matches!(reply, Ok(Reply::Scene(state)) if state.name == "sponza" && state.status == SceneLoadStatus::Loaded);
    }

    #[test]
    fn full_list_replies_busy() {
        let mut requests = SceneRequests::default();
        let page = Page { offset: 0, limit: 10 };
        let mut receivers = Vec::with_capacity(QUEUE_LIMIT);
        for index in 0..QUEUE_LIMIT {
            let (pending, rx) = TestPending::pair();
            requests.push_list(Ticket::from_raw(index as u64 + 1), pending, page);
            receivers.push(rx);
        }

        let (extra, extra_rx) = TestPending::pair();
        requests.push_list(Ticket::from_raw(QUEUE_LIMIT as u64 + 1), extra, page);
        assert_eq!(extra_rx.try_recv(), Ok(Err(ToolError::Busy)));
        assert!(receivers.iter().all(|rx| rx.try_recv().is_err()));
    }

    #[test]
    fn parked_captures_wait_while_loading() {
        let mut requests = SceneRequests::default();
        let (pending, reply_rx) = TestPending::pair();
        requests.push_capture(pending);

        assert!(requests.take_ready_captures(true).is_empty());
        assert!(reply_rx.try_recv().is_err());

        let ready = requests.take_ready_captures(false);
        assert_eq!(ready.len(), 1);
        assert!(requests.take_ready_captures(false).is_empty());
    }

    #[test]
    fn full_capture_list_replies_busy() {
        let mut requests = SceneRequests::default();
        let mut receivers = Vec::with_capacity(QUEUE_LIMIT);
        for _ in 0..QUEUE_LIMIT {
            let (pending, rx) = TestPending::pair();
            requests.push_capture(pending);
            receivers.push(rx);
        }

        let (extra, extra_rx) = TestPending::pair();
        requests.push_capture(extra);
        assert_eq!(extra_rx.try_recv(), Ok(Err(ToolError::Busy)));
        assert!(receivers.iter().all(|rx| rx.try_recv().is_err()));
    }

    #[test]
    fn close_replies_to_parked_captures() {
        let mut requests = SceneRequests::default();
        let (pending, reply_rx) = TestPending::pair();
        requests.push_capture(pending);

        requests.close();
        assert_eq!(reply_rx.try_recv(), Ok(Err(ToolError::Closed)));
    }
}
