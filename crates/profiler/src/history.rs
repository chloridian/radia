use std::{collections::VecDeque, time::Duration};

use crate::{
    cpu::CpuFrame,
    frame::{RecordedFrame, RenderFrame},
    gpu::GpuFrame,
    memory::Vram,
    workers::WorkerSpan,
};

pub const HISTORY_FRAMES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRecord {
    pub frame: RecordedFrame,
    pub rendered: RenderFrame,
    pub frame_time: Option<Duration>,
    pub input_delay: Option<Duration>,
    pub main: Option<CpuFrame>,
    pub render: Option<CpuFrame>,
    pub workers: Vec<WorkerSpan>,
    pub gpu: GpuFrame,
    pub ram: Option<u64>,
    pub vram: Vram,
}

impl FrameRecord {
    pub fn range(&self) -> Option<(u64, u64)> {
        let frames = || [&self.main, &self.render].into_iter().flatten();
        Some((
            frames().filter_map(CpuFrame::start).min()?,
            frames().filter_map(CpuFrame::end).max()?,
        ))
    }
}

pub struct History {
    records: VecDeque<FrameRecord>,
    revision: u64,
}

impl History {
    pub fn push(&mut self, record: FrameRecord) {
        if self.records.len() == HISTORY_FRAMES {
            self.records.pop_front();
        }
        self.records.push_back(record);
        self.revision += 1;
    }

    pub fn clear(&mut self) {
        self.records.clear();
        self.revision += 1;
    }

    pub fn gpu_arrived(&mut self, rendered: RenderFrame, gpu: GpuFrame) -> bool {
        let Ok(index) = self.records.binary_search_by_key(&rendered, |record| record.rendered)
        else {
            return false;
        };
        let record = &mut self.records[index];
        if record.gpu != GpuFrame::Pending {
            return false;
        }
        record.gpu = gpu;
        self.revision += 1;
        true
    }

    pub(crate) fn place_worker(&mut self, span: &WorkerSpan) {
        let mut placed = false;
        for record in self.records.iter_mut().rev() {
            let Some(range) = record.range() else {
                continue;
            };
            if span.span.end() < range.0 {
                continue;
            }
            if range.1 < span.span.start {
                break;
            }
            if let Some(clipped) = span.clipped(range) {
                record.workers.push(clipped);
                placed = true;
            }
        }
        if placed {
            self.revision += 1;
        }
    }

    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn records(&self) -> &VecDeque<FrameRecord> {
        &self.records
    }

    #[must_use]
    pub fn get(&self, frame: RecordedFrame) -> Option<&FrameRecord> {
        self.records.get(self.index(frame)?)
    }

    fn index(&self, frame: RecordedFrame) -> Option<usize> {
        self.records.binary_search_by_key(&frame, |record| record.frame).ok()
    }
}

impl Default for History {
    fn default() -> Self {
        Self { records: VecDeque::with_capacity(HISTORY_FRAMES), revision: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(frame: u64) -> FrameRecord {
        FrameRecord {
            frame: RecordedFrame::new(frame),
            rendered: RenderFrame::new(frame),
            frame_time: Some(Duration::from_millis(10)),
            input_delay: None,
            main: None,
            render: None,
            workers: Vec::new(),
            gpu: GpuFrame::Pending,
            ram: None,
            vram: Vram::default(),
        }
    }

    #[test]
    fn gpu_results_fill_only_pending_frames() {
        let mut history = History::default();
        for frame in 1..=HISTORY_FRAMES as u64 + 5 {
            history.push(record(frame));
        }
        assert!(!history.gpu_arrived(RenderFrame::new(2), GpuFrame::Missing));
        assert!(history.gpu_arrived(RenderFrame::new(100), GpuFrame::Missing));
        assert!(!history.gpu_arrived(RenderFrame::new(100), GpuFrame::Unavailable));
        assert_eq!(
            history.get(RecordedFrame::new(100)).map(|record| &record.gpu),
            Some(&GpuFrame::Missing)
        );
    }
}
