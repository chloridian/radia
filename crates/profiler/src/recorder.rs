use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use tracing::warn;

use crate::{
    cpu::CpuFrame,
    frame::{RecordedFrame, RenderFrame},
    gpu::GpuFrame,
    history::{FrameRecord, History},
    memory::{self, Vram},
    workers::Workers,
};

const RAM_INTERVAL: Duration = Duration::from_millis(500);
const RECENT_FRAMES: usize = 30;

#[derive(Debug)]
pub struct RenderProfile {
    pub render: CpuFrame,
    pub gpu: GpuFrame,
    pub gpu_results: Vec<(RenderFrame, GpuFrame)>,
    pub vram: Vram,
}

struct Sent {
    frame: RenderFrame,
    main: CpuFrame,
    input_applied: Instant,
}

#[derive(Clone, Copy)]
struct RamSample {
    read_at: Instant,
    bytes: Option<u64>,
}

pub struct Profiler {
    history: History,
    next_frame: RecordedFrame,
    recording: bool,
    recent: VecDeque<Duration>,
    sent: Option<Sent>,
    last_present: Option<Instant>,
    ram: Option<RamSample>,
    workers: Workers,
}

impl Profiler {
    fn with_workers(workers: Workers) -> Self {
        Self {
            history: History::default(),
            next_frame: RecordedFrame::FIRST,
            recording: false,
            recent: VecDeque::with_capacity(RECENT_FRAMES),
            sent: None,
            last_present: None,
            ram: None,
            workers,
        }
    }

    pub fn set_recording(&mut self, recording: bool) {
        self.recording = recording;
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.next_frame = RecordedFrame::FIRST;
    }

    pub fn sent(&mut self, frame: RenderFrame, main: CpuFrame, input_applied: Instant) {
        if self.sent.is_some() {
            warn!(frame = frame.get(), "a frame was sent before the last one finished");
        }
        self.sent = Some(Sent { frame, main, input_applied });
    }

    pub fn frame_done(
        &mut self,
        frame: RenderFrame,
        presented: Option<Instant>,
        profile: RenderProfile,
        now: Instant,
    ) {
        let sent = self.sent.take_if(|sent| sent.frame == frame);
        let frame_time =
            presented.zip(self.last_present).map(|(at, last)| at.saturating_duration_since(last));
        let input_delay = presented
            .zip(sent.as_ref())
            .map(|(at, sent)| at.saturating_duration_since(sent.input_applied));
        self.last_present = presented.or(self.last_present);
        let ram = self.read_ram(now);
        if let Some(time) = frame_time {
            if self.recent.len() == RECENT_FRAMES {
                self.recent.pop_front();
            }
            self.recent.push_back(time);
        }
        if self.recording {
            let mut record = FrameRecord {
                frame: self.next_frame,
                rendered: frame,
                frame_time,
                input_delay,
                main: sent.map(|sent| sent.main),
                render: Some(profile.render),
                workers: Vec::new(),
                gpu: profile.gpu,
                ram,
                vram: profile.vram,
            };
            self.workers.place_pending(&mut record);
            self.history.push(record);
            self.next_frame = self.next_frame.next();
        }
        self.workers.update(&mut self.history, now);
        for (frame, gpu) in profile.gpu_results {
            self.history.gpu_arrived(frame, gpu);
        }
    }

    #[must_use]
    pub fn recording(&self) -> bool {
        self.recording
    }

    #[must_use]
    pub fn history(&self) -> &History {
        &self.history
    }

    #[must_use]
    pub fn recent_frame_time(&self) -> Option<Duration> {
        let count = u32::try_from(self.recent.len()).ok().filter(|&count| count > 0)?;
        Some(self.recent.iter().sum::<Duration>() / count)
    }

    fn read_ram(&mut self, now: Instant) -> Option<u64> {
        if let Some(sample) = self.ram
            && now.duration_since(sample.read_at) < RAM_INTERVAL
        {
            return sample.bytes;
        }
        let bytes = memory::process_memory();
        self.ram = Some(RamSample { read_at: now, bytes });
        bytes
    }
}

impl Default for Profiler {
    fn default() -> Self {
        Self::with_workers(Workers::connect())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::cpu::{Marker, Span, SpanKind, WorkerSpans};

    static RENDER: Marker = Marker::Work { name: "RenderLoop", category: None };
    static BUILD: Marker = Marker::Work { name: "ShaderReload.Build", category: None };

    fn span(marker: &'static Marker, start: u64, end: u64) -> Span {
        let duration = u32::try_from(end - start).unwrap();
        Span { marker, start, duration, depth: 0, kind: SpanKind::Wait }
    }

    fn profile(gpu_results: Vec<(RenderFrame, GpuFrame)>) -> RenderProfile {
        RenderProfile {
            render: CpuFrame::default(),
            gpu: GpuFrame::Pending,
            gpu_results,
            vram: Vram::default(),
        }
    }

    fn profiler() -> Profiler {
        Profiler::with_workers(Workers::detached())
    }

    #[test]
    fn resumed_recording_continues_numbering_and_matches_gpu_results() {
        let mut profiler = profiler();
        let now = Instant::now();
        profiler.set_recording(true);
        profiler.frame_done(RenderFrame::new(10), None, profile(Vec::new()), now);
        profiler.set_recording(false);
        profiler.frame_done(RenderFrame::new(11), None, profile(Vec::new()), now);
        profiler.set_recording(true);
        profiler.frame_done(
            RenderFrame::new(12),
            None,
            profile(vec![(RenderFrame::new(10), GpuFrame::Missing)]),
            now,
        );
        let frames: Vec<(RecordedFrame, RenderFrame)> = profiler
            .history()
            .records()
            .iter()
            .map(|record| (record.frame, record.rendered))
            .collect();
        assert_eq!(
            frames,
            [
                (RecordedFrame::new(1), RenderFrame::new(10)),
                (RecordedFrame::new(2), RenderFrame::new(12)),
            ]
        );
        assert_eq!(
            profiler.history().get(RecordedFrame::new(1)).map(|record| &record.gpu),
            Some(&GpuFrame::Missing)
        );
        assert_eq!(
            profiler.history().get(RecordedFrame::new(2)).map(|record| &record.gpu),
            Some(&GpuFrame::Pending)
        );
    }

    #[test]
    fn gpu_results_fill_pending_frames_after_recording_stops() {
        let mut profiler = profiler();
        let now = Instant::now();
        profiler.set_recording(true);
        profiler.frame_done(RenderFrame::new(10), None, profile(Vec::new()), now);
        profiler.set_recording(false);
        profiler.frame_done(
            RenderFrame::new(11),
            None,
            profile(vec![(RenderFrame::new(10), GpuFrame::Missing)]),
            now,
        );
        assert_eq!(profiler.history().records().len(), 1);
        assert_eq!(
            profiler.history().get(RecordedFrame::new(1)).map(|record| &record.gpu),
            Some(&GpuFrame::Missing)
        );
    }

    #[test]
    fn worker_spans_are_cut_into_every_frame_they_overlap() {
        let mut profiler = profiler();
        let now = Instant::now();
        profiler.set_recording(true);
        let rendered = |profiler: &mut Profiler, frame, start, end| {
            let render = CpuFrame::new(vec![span(&RENDER, start, end)]);
            let profile = RenderProfile { render, ..profile(Vec::new()) };
            profiler.frame_done(RenderFrame::new(frame), None, profile, now);
        };
        rendered(&mut profiler, 1, 0, 100);
        rendered(&mut profiler, 2, 100, 200);
        let message = WorkerSpans {
            thread: Arc::from("Shader Reload"),
            spans: [span(&BUILD, 50, 150), span(&BUILD, 180, 260)].into(),
        };
        profiler.workers.receive(message, &mut profiler.history, now);
        rendered(&mut profiler, 3, 200, 300);
        let placed: Vec<Vec<(u64, u64)>> = profiler
            .history()
            .records()
            .iter()
            .map(|record| record.workers.iter().map(|w| (w.span.start, w.span.end())).collect())
            .collect();
        assert_eq!(placed, [vec![(50, 100)], vec![(100, 150), (180, 200)], vec![(200, 260)]]);
        assert!(profiler.workers.is_idle());
    }

    #[test]
    fn unplaced_worker_spans_expire() {
        let mut profiler = profiler();
        let now = Instant::now();
        let message = WorkerSpans {
            thread: Arc::from("Shader Reload"),
            spans: [span(&BUILD, 50, 150)].into(),
        };
        profiler.workers.receive(message, &mut profiler.history, now);
        assert!(!profiler.workers.is_idle());
        profiler.workers.update(&mut profiler.history, now + Duration::from_secs(2));
        assert!(profiler.workers.is_idle());
    }
}
