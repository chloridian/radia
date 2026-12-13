use std::{
    sync::mpsc::{SyncSender, TrySendError},
    time::Duration,
};

use tokio::{sync::oneshot, time};
use tokio_util::sync::CancellationToken;
use tracing::trace;

use crate::{
    request::{Reply, Request, ToolError},
    server::Wake,
};

pub const QUEUE_LIMIT: usize = 32;

pub struct Pending {
    request: Request,
    reply: oneshot::Sender<Result<Reply, ToolError>>,
    cancel: CancellationToken,
}

impl Pending {
    pub fn reply(self, reply: Result<Reply, ToolError>) {
        if self.reply.send(reply).is_err() {
            trace!("an MCP caller left before its reply");
        }
    }

    #[must_use]
    pub fn request(&self) -> &Request {
        &self.request
    }

    #[must_use]
    pub fn is_abandoned(&self) -> bool {
        self.cancel.is_cancelled() || self.reply.is_closed()
    }
}

pub(crate) struct Queue {
    sender: SyncSender<Pending>,
    wake: Wake,
}

impl Queue {
    pub(crate) fn new(sender: SyncSender<Pending>, wake: Wake) -> Self {
        Self { sender, wake }
    }

    pub(crate) async fn call(
        &self,
        request: Request,
        cancel: CancellationToken,
        limit: Duration,
    ) -> Result<Reply, ToolError> {
        let (reply, answer) = oneshot::channel();
        let pending = Pending { request, reply, cancel: cancel.clone() };
        match self.sender.try_send(pending) {
            Ok(()) => (self.wake)(),
            Err(TrySendError::Full(_)) => return Err(ToolError::Busy),
            Err(TrySendError::Disconnected(_)) => return Err(ToolError::Closed),
        }
        tokio::select! {
            biased;
            answer = answer => answer.unwrap_or(Err(ToolError::Closed)),
            () = time::sleep(limit) => {
                cancel.cancel();
                Err(ToolError::TimedOut)
            }
            () = cancel.cancelled() => Err(ToolError::Closed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, mpsc};

    use tokio::task;

    use super::*;
    use crate::request::Read;

    fn queue(limit: usize) -> (Queue, mpsc::Receiver<Pending>) {
        let (sender, receiver) = mpsc::sync_channel(limit);
        (Queue::new(sender, Arc::new(|| {})), receiver)
    }

    #[tokio::test]
    async fn full_queue_returns_busy() {
        let (queue, _receiver) = queue(1);
        let state = Request::Read(Read::State { check_shaders: false });
        let waiting = queue.call(state.clone(), CancellationToken::new(), Duration::MAX);
        tokio::pin!(waiting);
        assert!(poll_once(waiting.as_mut()).await.is_none());
        let reply = queue.call(state, CancellationToken::new(), Duration::MAX).await;
        assert_eq!(reply, Err(ToolError::Busy));
    }

    #[tokio::test(start_paused = true)]
    async fn expired_and_canceled_requests_are_abandoned() {
        let (queue, receiver) = queue(2);
        let state = Request::Read(Read::State { check_shaders: false });
        let expired = queue.call(state.clone(), CancellationToken::new(), Duration::from_secs(10));
        assert_eq!(expired.await, Err(ToolError::TimedOut));
        let cancel = CancellationToken::new();
        let canceled = queue.call(state, cancel.clone(), Duration::MAX);
        tokio::pin!(canceled);
        assert!(poll_once(canceled.as_mut()).await.is_none());
        cancel.cancel();
        assert!(receiver.try_iter().all(|pending| pending.is_abandoned()));
    }

    async fn poll_once<F: Future + Unpin>(future: F) -> Option<F::Output> {
        tokio::select! {
            biased;
            output = future => Some(output),
            () = task::yield_now() => None,
        }
    }
}
