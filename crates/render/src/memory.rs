use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use thiserror::Error;

pub(crate) const MIB: u64 = 1024 * 1024;
pub(crate) const VRAM_TARGET: u64 = 4608 * MIB;
const RENDER_TARGETS_LIMIT: u64 = 768 * MIB;
const GEOMETRY_LIMIT: u64 = 512 * MIB;
const TEXTURES_LIMIT: u64 = 1536 * MIB;
const DEFAULT_CATEGORY_LIMIT: u64 = 64 * MIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryCategory {
    RenderTargets,
    Scene,
    Geometry,
    Textures,
    CaptureReadback,
    SceneUploads,
    OtherUploads,
    Overlay,
}

impl MemoryCategory {
    pub const ALL: [Self; 8] = [
        Self::RenderTargets,
        Self::Scene,
        Self::Geometry,
        Self::Textures,
        Self::CaptureReadback,
        Self::SceneUploads,
        Self::OtherUploads,
        Self::Overlay,
    ];

    #[must_use]
    pub fn limit(self) -> u64 {
        match self {
            Self::RenderTargets => RENDER_TARGETS_LIMIT,
            Self::Geometry => GEOMETRY_LIMIT,
            Self::Textures => TEXTURES_LIMIT,
            Self::Scene
            | Self::CaptureReadback
            | Self::SceneUploads
            | Self::OtherUploads
            | Self::Overlay => DEFAULT_CATEGORY_LIMIT,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::RenderTargets => 0,
            Self::Scene => 1,
            Self::Geometry => 2,
            Self::Textures => 3,
            Self::CaptureReadback => 4,
            Self::SceneUploads => 5,
            Self::OtherUploads => 6,
            Self::Overlay => 7,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct GpuSerial(u64);

#[derive(Debug, Clone, Default)]
pub(crate) struct Submissions {
    submitted: GpuSerial,
    completed: Arc<AtomicU64>,
}

impl Submissions {
    pub(crate) fn submit(
        &mut self,
        queue: &wgpu::Queue,
        commands: impl IntoIterator<Item = wgpu::CommandBuffer>,
    ) -> (GpuSerial, wgpu::SubmissionIndex) {
        let index = queue.submit(commands);
        self.submitted = GpuSerial(self.submitted.0 + 1);
        let serial = self.submitted;
        let completed = Arc::clone(&self.completed);
        queue.on_submitted_work_done(move || {
            completed.fetch_max(serial.0, Ordering::AcqRel);
        });
        (serial, index)
    }

    pub(crate) fn last_submitted(&self) -> GpuSerial {
        self.submitted
    }

    pub(crate) fn completed(&self) -> GpuSerial {
        GpuSerial(self.completed.load(Ordering::Acquire))
    }
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum MemoryError {
    #[error(
        "{name} needs {bytes} bytes, but {category:?} memory has {used} of {limit} bytes in use"
    )]
    CategoryFull { name: &'static str, category: MemoryCategory, bytes: u64, used: u64, limit: u64 },
    #[error("{name} needs {bytes} bytes, but GPU memory has {used} of {limit} bytes in use")]
    TotalFull { name: &'static str, bytes: u64, used: u64, limit: u64 },
}

#[must_use]
#[derive(Debug)]
pub struct Reservation {
    category: MemoryCategory,
    bytes: u64,
}

#[derive(Debug, Default)]
pub(crate) struct GpuMemory {
    device_limit: Option<u64>,
    used: [u64; MemoryCategory::ALL.len()],
    releasing: VecDeque<(GpuSerial, MemoryCategory, u64)>,
}

impl GpuMemory {
    pub(crate) fn limit(&self) -> u64 {
        self.device_limit.map_or(VRAM_TARGET, |limit| limit.min(VRAM_TARGET))
    }

    pub(crate) fn set_device_limit(&mut self, limit: Option<u64>) {
        self.device_limit = limit;
    }

    pub(crate) fn used(&self, category: MemoryCategory) -> u64 {
        self.used[category.index()]
    }

    pub(crate) fn total(&self) -> u64 {
        self.used.iter().sum()
    }

    pub(crate) fn available(&self, category: MemoryCategory) -> u64 {
        let category_free = category.limit().saturating_sub(self.used(category));
        let total_free = self.limit().saturating_sub(self.total());
        category_free.min(total_free)
    }

    pub(crate) fn reserve(
        &mut self,
        name: &'static str,
        category: MemoryCategory,
        bytes: u64,
    ) -> Result<Reservation, MemoryError> {
        let used = self.used(category);
        let limit = category.limit();
        if used.checked_add(bytes).is_none_or(|after| after > limit) {
            return Err(MemoryError::CategoryFull { name, category, bytes, used, limit });
        }
        let total = self.total();
        let limit = self.limit();
        if total.checked_add(bytes).is_none_or(|after| after > limit) {
            return Err(MemoryError::TotalFull { name, bytes, used: total, limit });
        }
        self.used[category.index()] = used + bytes;
        Ok(Reservation { category, bytes })
    }

    pub(crate) fn release_unused(&mut self, reservation: Reservation) {
        self.used[reservation.category.index()] -= reservation.bytes;
    }

    pub(crate) fn release_after(&mut self, reservation: Reservation, serial: GpuSerial) {
        let position = self.releasing.partition_point(|(waiting, ..)| *waiting <= serial);
        self.releasing.insert(position, (serial, reservation.category, reservation.bytes));
    }

    pub(crate) fn completed(&mut self, serial: GpuSerial) {
        while let Some((waiting, category, bytes)) = self.releasing.front().copied()
            && waiting <= serial
        {
            self.releasing.pop_front();
            self.used[category.index()] -= bytes;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn failed_reservation_keeps_totals() {
        let mut memory = GpuMemory::default();
        let kept = memory.reserve("kept", MemoryCategory::Scene, 60 * MIB).unwrap();
        let error = memory.reserve("too big", MemoryCategory::Scene, 8 * MIB).unwrap_err();
        assert_matches!(error, MemoryError::CategoryFull { .. });
        let error = memory.reserve("overflow", MemoryCategory::Scene, u64::MAX).unwrap_err();
        assert_matches!(error, MemoryError::CategoryFull { .. });
        assert_eq!(memory.used(MemoryCategory::Scene), 60 * MIB);
        assert_eq!(memory.total(), 60 * MIB);
        memory.release_unused(kept);
        assert_eq!(memory.total(), 0);
    }

    #[test]
    fn released_memory_stays_counted_until_gpu_finishes() {
        let mut memory = GpuMemory::default();
        let first = memory.reserve("first", MemoryCategory::RenderTargets, 100).unwrap();
        let second = memory.reserve("second", MemoryCategory::RenderTargets, 10).unwrap();
        memory.release_after(second, GpuSerial(5));
        memory.release_after(first, GpuSerial(3));
        memory.completed(GpuSerial(2));
        assert_eq!(memory.total(), 110);
        memory.completed(GpuSerial(4));
        assert_eq!(memory.total(), 10);
        memory.completed(GpuSerial(5));
        assert_eq!(memory.total(), 0);
    }

    #[test]
    fn lower_limit_rejects_new_and_keeps_existing() {
        let mut memory = GpuMemory::default();
        let existing =
            memory.reserve("existing", MemoryCategory::RenderTargets, 512 * MIB).unwrap();
        memory.set_device_limit(Some(256 * MIB));
        let error = memory.reserve("new", MemoryCategory::Scene, MIB).unwrap_err();
        assert_matches!(error, MemoryError::TotalFull { .. });
        assert_eq!(memory.total(), 512 * MIB);
        memory.release_unused(existing);
        assert!(memory.reserve("new", MemoryCategory::Scene, MIB).is_ok());
    }

    #[test]
    fn available_respects_category_and_total_limits() {
        let cases = [
            (None, None, MemoryCategory::SceneUploads, 64 * MIB),
            (
                None,
                Some((MemoryCategory::SceneUploads, 16 * MIB)),
                MemoryCategory::SceneUploads,
                48 * MIB,
            ),
            (
                Some(20 * MIB),
                Some((MemoryCategory::RenderTargets, 10 * MIB)),
                MemoryCategory::SceneUploads,
                10 * MIB,
            ),
        ];
        for (device_limit, reserved, category, expected) in cases {
            let mut memory = GpuMemory::default();
            memory.set_device_limit(device_limit);
            let held = reserved.map(|(cat, bytes)| memory.reserve("held", cat, bytes).unwrap());
            assert_eq!(memory.available(category), expected);
            if let Some(reservation) = held {
                memory.release_unused(reservation);
            }
        }
    }
}
