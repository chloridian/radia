use std::{
    mem,
    sync::mpsc::{self, Receiver, Sender},
};

use profiler::{GpuEntry, GpuEntryKind, GpuFrame, GpuMarker, GpuTimes, PassStats, RenderFrame};
use tracing::debug;

use crate::{device::Gpu, frame::FrameId, graph::MAX_PASSES};

const OVERLAY_PASSES: usize = 2;
const TIMED_PASSES: usize = MAX_PASSES + OVERLAY_PASSES;
const MAX_ENTRIES: usize = TIMED_PASSES * 2;
const QUERIES_PER_PASS: usize = 2;
const SLOT_QUERIES: u32 = (TIMED_PASSES * QUERIES_PER_PASS) as u32;
const SLOT_BYTES: u64 = SLOT_QUERIES as u64 * wgpu::QUERY_SIZE as u64;
const READBACK_SLOTS: u32 = 4;
const TIMESTAMP_BYTES: usize = size_of::<u64>();

pub(crate) struct FrameQueries {
    set: wgpu::QuerySet,
    slot: usize,
    first: u32,
    entries: Vec<GpuEntry>,
    measured: u32,
}

impl FrameQueries {
    pub(crate) fn group(&mut self, name: &'static str, depth: u8) {
        if self.entries.len() < MAX_ENTRIES {
            let stats = PassStats::default();
            self.entries.push(GpuEntry { name, kind: GpuEntryKind::Group, depth, stats });
        }
    }

    pub(crate) fn pass(
        &mut self,
        pass: GpuMarker,
        depth: u8,
    ) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let used = self.measured * QUERIES_PER_PASS as u32;
        if used >= SLOT_QUERIES || self.entries.len() >= MAX_ENTRIES {
            return None;
        }
        let kind = GpuEntryKind::Pass(pass.category);
        self.entries.push(GpuEntry { name: pass.name, kind, depth, stats: PassStats::default() });
        self.measured += 1;
        let begin = self.first + used;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: Some(begin),
            end_of_pass_write_index: Some(begin + 1),
        })
    }

    pub(crate) fn stats(&mut self, stats: PassStats) {
        if let Some(entry) = self.entries.last_mut() {
            entry.stats = stats;
        }
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.measured = 0;
    }

    pub(crate) fn forget_last(&mut self) {
        if let Some(entry) = self.entries.pop()
            && entry.kind != GpuEntryKind::Group
        {
            self.measured -= 1;
        }
    }
}

enum Slot {
    Free(Vec<GpuEntry>),
    Recording,
    Waiting { frame: RenderFrame, entries: Vec<GpuEntry>, measured: u32 },
}

struct Readback {
    resolve: wgpu::Buffer,
    buffer: wgpu::Buffer,
    slot: Slot,
}

pub(crate) struct GpuTimer {
    set: wgpu::QuerySet,
    readbacks: Vec<Readback>,
    timestamps: Vec<u64>,
    mapped: Receiver<(usize, bool)>,
    mapped_sender: Sender<(usize, bool)>,
    period: f32,
}

impl GpuTimer {
    pub(crate) fn new(gpu: &Gpu) -> Option<Self> {
        if !gpu.capabilities.timestamps {
            return None;
        }
        let set = gpu.device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("pass timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: SLOT_QUERIES * READBACK_SLOTS,
        });
        let buffer = |label, usage| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: SLOT_BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        let readbacks = (0..READBACK_SLOTS)
            .map(|_| Readback {
                resolve: buffer(
                    "timestamp resolve",
                    wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                ),
                buffer: buffer(
                    "timestamp readback",
                    wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                ),
                slot: Slot::Free(Vec::with_capacity(MAX_ENTRIES)),
            })
            .collect();
        let (mapped_sender, mapped) = mpsc::channel();
        Some(Self {
            set,
            readbacks,
            timestamps: Vec::with_capacity(SLOT_QUERIES as usize),
            mapped,
            mapped_sender,
            period: gpu.queue.get_timestamp_period(),
        })
    }

    pub(crate) fn begin(&mut self) -> Option<FrameQueries> {
        let (slot, readback) = self
            .readbacks
            .iter_mut()
            .enumerate()
            .find(|(_, readback)| matches!(readback.slot, Slot::Free(_)))?;
        let first = u32::try_from(slot).ok()? * SLOT_QUERIES;
        let Slot::Free(mut entries) = mem::replace(&mut readback.slot, Slot::Recording) else {
            return None;
        };
        entries.clear();
        Some(FrameQueries { set: self.set.clone(), slot, first, entries, measured: 0 })
    }

    pub(crate) fn resolve(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        frame: FrameId,
        queries: FrameQueries,
    ) -> GpuFrame {
        let FrameQueries { slot, first, entries, measured, .. } = queries;
        let Some(readback) = self.readbacks.get_mut(slot) else {
            return GpuFrame::Missing;
        };
        if measured == 0 {
            readback.slot = Slot::Free(entries);
            return GpuFrame::Missing;
        }
        let count = (measured * QUERIES_PER_PASS as u32).min(SLOT_QUERIES);
        let bytes = u64::from(count) * u64::from(wgpu::QUERY_SIZE);
        encoder.resolve_query_set(&self.set, first..first + count, &readback.resolve, 0);
        encoder.copy_buffer_to_buffer(&readback.resolve, 0, &readback.buffer, 0, bytes);
        let sender = self.mapped_sender.clone();
        encoder.map_buffer_on_submit(
            &readback.buffer,
            wgpu::MapMode::Read,
            0..bytes,
            move |result| {
                if sender.send((slot, result.is_ok())).is_err() {
                    debug!("timestamps arrived after the GPU timer closed");
                }
            },
        );
        readback.slot = Slot::Waiting { frame: frame.into(), entries, measured };
        GpuFrame::Pending
    }

    pub(crate) fn collect(&mut self, gpu: &Gpu, results: &mut Vec<(RenderFrame, GpuFrame)>) {
        gpu.poll_now();
        while let Ok((slot, mapped)) = self.mapped.try_recv() {
            let Some(readback) = self.readbacks.get_mut(slot) else {
                continue;
            };
            let Slot::Waiting { frame, mut entries, measured } =
                mem::replace(&mut readback.slot, Slot::Free(Vec::new()))
            else {
                continue;
            };
            let times = if mapped { self.read(slot, &entries, measured) } else { None };
            results.push((frame, times.map_or(GpuFrame::Missing, GpuFrame::Measured)));
            entries.clear();
            self.readbacks[slot].slot = Slot::Free(entries);
        }
    }

    fn read(&mut self, slot: usize, entries: &[GpuEntry], measured: u32) -> Option<GpuTimes> {
        let buffer = &self.readbacks[slot].buffer;
        let bytes = u64::from(measured) * QUERIES_PER_PASS as u64 * u64::from(wgpu::QUERY_SIZE);
        self.timestamps.clear();
        match buffer.get_mapped_range(0..bytes) {
            Ok(view) => {
                let (chunks, _) = view.as_chunks::<TIMESTAMP_BYTES>();
                self.timestamps.extend(chunks.iter().map(|&chunk| u64::from_le_bytes(chunk)));
            }
            Err(error) => debug!("reading GPU timestamps failed: {error}"),
        }
        buffer.unmap();
        GpuTimes::from_timestamps(entries, &self.timestamps, self.period)
    }
}
