use std::{ops::AddAssign, time::Duration};

const TIMESTAMPS_PER_PASS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GpuCategory {
    Opaque,
    Transparent,
    ShadowsAndDepth,
    GlobalIllumination,
    PostProcessing,
    Ui,
    Other,
}

impl GpuCategory {
    pub const ALL: [Self; 7] = [
        Self::Opaque,
        Self::Transparent,
        Self::ShadowsAndDepth,
        Self::GlobalIllumination,
        Self::PostProcessing,
        Self::Ui,
        Self::Other,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Opaque => "Opaque",
            Self::Transparent => "Transparent",
            Self::ShadowsAndDepth => "Shadows/Depth",
            Self::GlobalIllumination => "Global Illumination",
            Self::PostProcessing => "Post-processing",
            Self::Ui => "User Interface",
            Self::Other => "Other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuMarker {
    pub name: &'static str,
    pub category: GpuCategory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PassStats {
    pub draw_calls: u32,
    pub batches: u32,
    pub pipeline_switches: u32,
    pub triangles: u64,
    pub vertices: u64,
}

impl AddAssign for PassStats {
    fn add_assign(&mut self, other: Self) {
        self.draw_calls = self.draw_calls.saturating_add(other.draw_calls);
        self.batches = self.batches.saturating_add(other.batches);
        self.pipeline_switches = self.pipeline_switches.saturating_add(other.pipeline_switches);
        self.triangles = self.triangles.saturating_add(other.triangles);
        self.vertices = self.vertices.saturating_add(other.vertices);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuEntryKind {
    Pass(GpuCategory),
    Group,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuEntry {
    pub name: &'static str,
    pub kind: GpuEntryKind,
    pub depth: u8,
    pub stats: PassStats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuPass {
    pub entry: GpuEntry,
    pub start: Duration,
    pub duration: Duration,
}

impl GpuPass {
    #[must_use]
    pub fn category(&self) -> Option<GpuCategory> {
        match self.entry.kind {
            GpuEntryKind::Pass(category) => Some(category),
            GpuEntryKind::Group => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuTimes {
    pub passes: Vec<GpuPass>,
    pub span: Duration,
}

impl GpuTimes {
    #[must_use]
    pub fn from_timestamps(
        entries: &[GpuEntry],
        timestamps: &[u64],
        nanoseconds_per_tick: f32,
    ) -> Option<Self> {
        let measured = entries.iter().filter(|entry| entry.kind != GpuEntryKind::Group).count();
        if measured == 0
            || timestamps.len() != measured * TIMESTAMPS_PER_PASS
            || !nanoseconds_per_tick.is_finite()
            || nanoseconds_per_tick < 0.0
        {
            return None;
        }
        let (pairs, _) = timestamps.as_chunks::<TIMESTAMPS_PER_PASS>();
        if pairs.iter().any(|&[begin, end]| end < begin) {
            return None;
        }
        let first = pairs.iter().map(|&[begin, _]| begin).min()?;
        let last = pairs.iter().map(|&[_, end]| end).max()?;
        let ticks = |begin: u64, end: u64| {
            let elapsed = end.checked_sub(begin)?;
            let nanos = elapsed as f64 * f64::from(nanoseconds_per_tick);
            nanos.is_finite().then_some(Duration::from_nanos(nanos as u64))
        };
        let mut ranges = Vec::with_capacity(entries.len());
        let mut pair = pairs.iter();
        for entry in entries {
            ranges.push(match entry.kind {
                GpuEntryKind::Pass(_) => pair.next().map(|&[begin, end]| (begin, end)),
                GpuEntryKind::Group => None,
            });
        }
        let mut passes = Vec::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            let (range, stats) = match entry.kind {
                GpuEntryKind::Pass(_) => (ranges[index], entry.stats),
                GpuEntryKind::Group => group_range(entries, &ranges, index),
            };
            let Some((begin, end)) = range else {
                continue;
            };
            passes.push(GpuPass {
                entry: GpuEntry { stats, ..*entry },
                start: ticks(first, begin)?,
                duration: ticks(begin, end)?,
            });
        }
        Some(Self { passes, span: ticks(first, last)? })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpuFrame {
    Unavailable,
    Pending,
    Missing,
    Measured(GpuTimes),
}

fn group_range(
    entries: &[GpuEntry],
    ranges: &[Option<(u64, u64)>],
    group: usize,
) -> (Option<(u64, u64)>, PassStats) {
    let depth = entries[group].depth;
    let mut range: Option<(u64, u64)> = None;
    let mut stats = PassStats::default();
    for (entry, child) in entries.iter().zip(ranges).skip(group + 1) {
        if entry.depth <= depth {
            break;
        }
        if let Some((begin, end)) = *child {
            stats += entry.stats;
            range =
                Some(range.map_or((begin, end), |(first, last)| (first.min(begin), last.max(end))));
        }
    }
    (range, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &'static str, kind: GpuEntryKind, depth: u8, draw_calls: u32) -> GpuEntry {
        GpuEntry { name, kind, depth, stats: PassStats { draw_calls, ..PassStats::default() } }
    }

    type Expected = Option<[(u128, u128, u32); 4]>;

    #[test]
    fn timestamps_become_pass_times_or_none() {
        let entries = [
            entry("ViewerLoop", GpuEntryKind::Group, 0, 0),
            entry("OpaquePass", GpuEntryKind::Pass(GpuCategory::Opaque), 1, 3),
            entry("ToneMappingPass", GpuEntryKind::Pass(GpuCategory::PostProcessing), 1, 1),
            entry("OverlayPass", GpuEntryKind::Pass(GpuCategory::Ui), 0, 5),
        ];
        let cases: [(&[u64], Expected); 4] = [
            (&[10, 30, 40, 45, 50, 52], Some([(0, 35, 4), (0, 20, 3), (30, 5, 1), (40, 2, 5)])),
            (&[10, 30, 40, 35, 50, 52], None),
            (&[10, 30], None),
            (&[], None),
        ];
        for (timestamps, expected) in cases {
            let times = GpuTimes::from_timestamps(&entries, timestamps, 1_000_000.0);
            let actual = times.map(|times| {
                assert_eq!(times.span.as_millis(), 42);
                let mut passes = times.passes.iter().map(|pass| {
                    (pass.start.as_millis(), pass.duration.as_millis(), pass.entry.stats.draw_calls)
                });
                [(); 4].map(|()| passes.next().unwrap())
            });
            assert_eq!(actual, expected, "{timestamps:?}");
        }
    }
}
