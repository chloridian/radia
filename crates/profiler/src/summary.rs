use std::time::Duration;

use crate::{
    gpu::{GpuEntryKind, GpuFrame},
    history::FrameRecord,
};

pub const FRAME_BUDGET: Duration = Duration::from_micros(16_667);
const SPIKE_WINDOW: usize = 120;
const SPIKE_FACTOR: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    pub mean: Duration,
    pub p50: Duration,
    pub p95: Duration,
    pub p99: Duration,
    pub max: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PassMean {
    pub name: &'static str,
    pub mean: Duration,
    pub frames: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub frames: usize,
    pub frame_time: Option<Stats>,
    pub over_budget: usize,
    pub spikes: usize,
    pub input_delay: Option<Stats>,
    pub main: Option<Stats>,
    pub render: Option<Stats>,
    pub gpu: Option<Stats>,
    pub gpu_missing: usize,
    pub dropped_timings: u64,
    pub passes: Vec<PassMean>,
}

impl Stats {
    pub fn of(values: &mut [Duration]) -> Option<Self> {
        let count = u32::try_from(values.len()).ok().filter(|&count| count > 0)?;
        values.sort_unstable();
        let total: Duration = values.iter().sum();
        Some(Self {
            mean: total / count,
            p50: nearest_rank(values, 50),
            p95: nearest_rank(values, 95),
            p99: nearest_rank(values, 99),
            max: values[values.len() - 1],
        })
    }
}

impl Summary {
    pub fn of<'r>(records: impl IntoIterator<Item = &'r FrameRecord>) -> Self {
        let mut summary = Self::default();
        let mut frame_times = Vec::new();
        let mut input_delays = Vec::new();
        let mut main = Vec::new();
        let mut render = Vec::new();
        let mut gpu = Vec::new();
        let mut passes: Vec<(&'static str, Duration, usize)> = Vec::new();
        for record in records {
            summary.frames += 1;
            if let Some(time) = record.frame_time {
                if time > FRAME_BUDGET {
                    summary.over_budget += 1;
                }
                if is_spike(&frame_times, time) {
                    summary.spikes += 1;
                }
                frame_times.push(time);
            }
            input_delays.extend(record.input_delay);
            for (cpu, times) in [(&record.main, &mut main), (&record.render, &mut render)] {
                if let Some(cpu) = cpu {
                    times.push(cpu.total_work());
                    summary.dropped_timings += u64::from(cpu.dropped());
                }
            }
            match &record.gpu {
                GpuFrame::Measured(times) => {
                    gpu.push(times.span);
                    for pass in &times.passes {
                        if pass.entry.kind == GpuEntryKind::Group {
                            continue;
                        }
                        match passes.iter_mut().find(|(name, ..)| *name == pass.entry.name) {
                            Some((_, total, frames)) => {
                                *total += pass.duration;
                                *frames += 1;
                            }
                            None => passes.push((pass.entry.name, pass.duration, 1)),
                        }
                    }
                }
                GpuFrame::Missing => summary.gpu_missing += 1,
                GpuFrame::Unavailable | GpuFrame::Pending => {}
            }
        }
        summary.frame_time = Stats::of(&mut frame_times);
        summary.input_delay = Stats::of(&mut input_delays);
        summary.main = Stats::of(&mut main);
        summary.render = Stats::of(&mut render);
        summary.gpu = Stats::of(&mut gpu);
        summary.passes = passes
            .into_iter()
            .map(|(name, total, frames)| PassMean {
                name,
                mean: total / u32::try_from(frames).unwrap_or(u32::MAX),
                frames,
            })
            .collect();
        summary
    }
}

fn nearest_rank(sorted: &[Duration], percent: usize) -> Duration {
    let rank = (percent * sorted.len()).div_ceil(100).max(1);
    sorted[rank.min(sorted.len()) - 1]
}

fn is_spike(previous: &[Duration], time: Duration) -> bool {
    let window = &previous[previous.len().saturating_sub(SPIKE_WINDOW)..];
    if window.is_empty() {
        return false;
    }
    let mut sorted = window.to_vec();
    sorted.sort_unstable();
    time > nearest_rank(&sorted, 50) * SPIKE_FACTOR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        frame::{RecordedFrame, RenderFrame},
        memory::Vram,
    };

    fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    fn record(frame_time: Option<Duration>, gpu: GpuFrame) -> FrameRecord {
        FrameRecord {
            frame: RecordedFrame::FIRST,
            rendered: RenderFrame::new(1),
            frame_time,
            input_delay: None,
            main: None,
            render: None,
            workers: Vec::new(),
            gpu,
            ram: None,
            vram: Vram::default(),
        }
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        let mut values: Vec<Duration> = (1..=100).rev().map(ms).collect();
        let stats = Stats::of(&mut values).unwrap();
        assert_eq!((stats.p50, stats.p95, stats.p99, stats.max), (ms(50), ms(95), ms(99), ms(100)));
        let stats = Stats::of(&mut [ms(7)]).unwrap();
        assert_eq!((stats.mean, stats.p50, stats.p99), (ms(7), ms(7), ms(7)));
        assert_eq!(Stats::of(&mut []), None);
    }

    #[test]
    fn spikes_compare_with_recent_median() {
        let mut times = vec![ms(100); SPIKE_WINDOW];
        times.extend(vec![ms(10); SPIKE_WINDOW]);
        times.extend([ms(21), ms(20)]);
        let records: Vec<_> =
            times.into_iter().map(|time| record(Some(time), GpuFrame::Pending)).collect();
        let summary = Summary::of(&records);
        assert_eq!(summary.spikes, 1);
        assert_eq!(summary.over_budget, SPIKE_WINDOW + 2);
    }

    #[test]
    fn missing_gpu_results_are_counted_not_zero() {
        let records = [
            record(Some(ms(10)), GpuFrame::Missing),
            record(None, GpuFrame::Unavailable),
            record(Some(ms(10)), GpuFrame::Pending),
        ];
        let summary = Summary::of(&records);
        assert_eq!((summary.frames, summary.gpu_missing, summary.gpu), (3, 1, None));
        assert_eq!(summary.frame_time.map(|stats| stats.mean), Some(ms(10)));
    }
}
