use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::{Duration, Instant},
};

use crate::{
    cpu::{self, Span, WorkerSpans},
    history::{FrameRecord, History},
};

const CHANNEL_MESSAGES: usize = 64;
const PENDING_FOR: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerSpan {
    pub thread: Arc<str>,
    pub span: Span,
}

impl WorkerSpan {
    pub(crate) fn clipped(&self, (start, end): (u64, u64)) -> Option<Self> {
        let from = self.span.start.max(start);
        let to = self.span.end().min(end);
        (from < to || (from == to && self.span.duration == 0)).then(|| {
            let duration = u32::try_from(to - from).unwrap_or(u32::MAX);
            Self {
                thread: Arc::clone(&self.thread),
                span: Span { start: from, duration, ..self.span },
            }
        })
    }
}

struct Pending {
    arrived: Instant,
    span: WorkerSpan,
}

pub(crate) struct Workers {
    receiver: Option<Receiver<WorkerSpans>>,
    pending: Vec<Pending>,
}

impl Workers {
    pub(crate) fn connect() -> Self {
        let (sender, receiver) = mpsc::sync_channel(CHANNEL_MESSAGES);
        let receiver = cpu::connect_workers(sender).then_some(receiver);
        Self { receiver, pending: Vec::new() }
    }

    pub(crate) fn place_pending(&self, record: &mut FrameRecord) {
        let Some(range) = record.range() else {
            return;
        };
        record
            .workers
            .extend(self.pending.iter().filter_map(|pending| pending.span.clipped(range)));
    }

    pub(crate) fn update(&mut self, history: &mut History, now: Instant) {
        if let Some(receiver) = &self.receiver {
            for message in receiver.try_iter() {
                for &span in &message.spans {
                    let span = WorkerSpan { thread: Arc::clone(&message.thread), span };
                    history.place_worker(&span);
                    self.pending.push(Pending { arrived: now, span });
                }
            }
        }
        let newest = history.records().back().and_then(FrameRecord::range).map(|(_, end)| end);
        self.pending.retain(|pending| {
            now.saturating_duration_since(pending.arrived) < PENDING_FOR
                && newest.is_none_or(|end| pending.span.span.end() > end)
        });
    }

    #[cfg(test)]
    pub(crate) fn receive(&mut self, message: WorkerSpans, history: &mut History, now: Instant) {
        let (sender, receiver) = mpsc::sync_channel(1);
        sender.try_send(message).unwrap();
        let previous = self.receiver.replace(receiver);
        self.update(history, now);
        self.receiver = previous;
    }

    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.pending.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn detached() -> Self {
        Self { receiver: None, pending: Vec::new() }
    }
}
