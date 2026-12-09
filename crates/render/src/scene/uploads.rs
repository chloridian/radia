use std::{
    collections::{HashSet, VecDeque},
    ops::Range,
};

const COPY_ALIGNMENT: u64 = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UploadShape {
    Buffers([u64; 3]),
    Texture(Vec<LevelShape>),
}

impl UploadShape {
    fn total_bytes(&self) -> u64 {
        match self {
            Self::Buffers(sizes) => sizes.iter().copied().fold(0u64, u64::saturating_add),
            Self::Texture(levels) => levels
                .iter()
                .map(|level| level.bytes_per_row.saturating_mul(u64::from(level.rows)))
                .fold(0u64, u64::saturating_add),
        }
    }

    fn plan_next(
        &self,
        cursor: &mut Cursor,
        remaining: &mut u64,
        budget: u64,
    ) -> Option<(Part, u64)> {
        match (self, cursor) {
            (Self::Buffers(sizes), Cursor::Buffers { buffer, offset }) => {
                while let Some(&size) = sizes.get(*buffer) {
                    if *offset >= size {
                        *buffer = buffer.saturating_add(1);
                        *offset = 0;
                        continue;
                    }
                    let left = size.saturating_sub(*offset);
                    let take = (budget.min(left) / COPY_ALIGNMENT).saturating_mul(COPY_ALIGNMENT);
                    if take == 0 {
                        return None;
                    }
                    let start = *offset;
                    let end = start.saturating_add(take);
                    *offset = end;
                    *remaining = remaining.saturating_sub(take);
                    let index = *buffer;
                    if *offset >= size {
                        *buffer = buffer.saturating_add(1);
                        *offset = 0;
                    }
                    return Some((Part::Buffer { buffer: index, range: start..end }, take));
                }
                None
            }
            (Self::Texture(levels), Cursor::Texture { level, row }) => {
                while let Some(desc) = levels.get(*level) {
                    if *row >= desc.rows || desc.bytes_per_row == 0 {
                        *level = level.saturating_add(1);
                        *row = 0;
                        continue;
                    }
                    let left_rows = desc.rows.saturating_sub(*row);
                    let fit_rows = u32::try_from(budget / desc.bytes_per_row)
                        .unwrap_or(left_rows)
                        .min(left_rows);
                    if fit_rows == 0 {
                        return None;
                    }
                    let bytes = u64::from(fit_rows).saturating_mul(desc.bytes_per_row);
                    let start = *row;
                    let end = start.saturating_add(fit_rows);
                    *row = end;
                    *remaining = remaining.saturating_sub(bytes);
                    let index = *level;
                    if *row >= desc.rows {
                        *level = level.saturating_add(1);
                        *row = 0;
                    }
                    return Some((Part::TextureRows { level: index, rows: start..end }, bytes));
                }
                None
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LevelShape {
    pub(crate) bytes_per_row: u64,
    pub(crate) rows: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Buffer { buffer: usize, range: Range<u64> },
    TextureRows { level: usize, rows: Range<u32> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlannedWrite {
    pub(crate) item: usize,
    pub(crate) part: Part,
}

#[derive(Default)]
pub(crate) struct UploadPlan {
    pub(crate) writes: Vec<PlannedWrite>,
    pub(crate) finished: Vec<usize>,
    pub(crate) bytes: u64,
    pop_count: usize,
    front_update: Option<(Cursor, u64)>,
}

#[derive(Clone, Copy)]
enum Cursor {
    Buffers { buffer: usize, offset: u64 },
    Texture { level: usize, row: u32 },
}

struct Entry {
    key: usize,
    shape: UploadShape,
    cursor: Cursor,
    remaining: u64,
}

impl Entry {
    fn new(key: usize, shape: UploadShape) -> Self {
        let remaining = shape.total_bytes();
        let cursor = match &shape {
            UploadShape::Buffers(_) => Cursor::Buffers { buffer: 0, offset: 0 },
            UploadShape::Texture(_) => Cursor::Texture { level: 0, row: 0 },
        };
        Self { key, shape, cursor, remaining }
    }

    fn is_done(&self) -> bool {
        self.remaining == 0
    }
}

#[derive(Default)]
pub(crate) struct UploadQueue {
    entries: VecDeque<Entry>,
    pending_bytes: u64,
}

impl UploadQueue {
    pub(crate) fn push(&mut self, key: usize, shape: UploadShape) {
        let entry = Entry::new(key, shape);
        self.pending_bytes = self.pending_bytes.saturating_add(entry.remaining);
        self.entries.push_back(entry);
    }

    pub(crate) fn pending_bytes(&self) -> u64 {
        self.pending_bytes
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn plan(&self, budget: u64) -> UploadPlan {
        if budget == 0 {
            return UploadPlan::default();
        }
        let mut remaining_budget = budget;
        let mut writes = Vec::new();
        let mut finished = Vec::new();
        let mut bytes = 0u64;
        let mut pop_count = 0usize;
        let mut front_update = None;

        for entry in &self.entries {
            if entry.is_done() {
                finished.push(entry.key);
                pop_count = pop_count.saturating_add(1);
                continue;
            }
            let mut cursor = entry.cursor;
            let mut remaining = entry.remaining;
            let mut touched = false;
            while remaining > 0 {
                let Some((part, part_bytes)) =
                    entry.shape.plan_next(&mut cursor, &mut remaining, remaining_budget)
                else {
                    break;
                };
                touched = true;
                writes.push(PlannedWrite { item: entry.key, part });
                remaining_budget = remaining_budget.saturating_sub(part_bytes);
                bytes = bytes.saturating_add(part_bytes);
            }
            if remaining == 0 {
                finished.push(entry.key);
                pop_count = pop_count.saturating_add(1);
            } else {
                if touched {
                    front_update = Some((cursor, remaining));
                }
                break;
            }
        }

        UploadPlan { writes, finished, bytes, pop_count, front_update }
    }

    pub(crate) fn commit(&mut self, plan: &UploadPlan) {
        for _ in 0..plan.pop_count {
            self.entries.pop_front();
        }
        if let Some((cursor, remaining)) = plan.front_update
            && let Some(entry) = self.entries.front_mut()
        {
            entry.cursor = cursor;
            entry.remaining = remaining;
        }
        self.pending_bytes = self.pending_bytes.saturating_sub(plan.bytes);
    }

    pub(crate) fn discard(&mut self, plan: &UploadPlan) -> Vec<usize> {
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        for key in plan.writes.iter().map(|write| write.item).chain(plan.finished.iter().copied()) {
            if seen.insert(key) {
                keys.push(key);
            }
        }
        if seen.is_empty() {
            return keys;
        }
        let mut removed_bytes = 0u64;
        self.entries.retain(|entry| {
            if seen.contains(&entry.key) {
                removed_bytes = removed_bytes.saturating_add(entry.remaining);
                false
            } else {
                true
            }
        });
        self.pending_bytes = self.pending_bytes.saturating_sub(removed_bytes);
        keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_carries_leftover_bytes_to_next_frame() {
        let mut queue = UploadQueue::default();
        queue.push(7, UploadShape::Buffers([100, 100, 100]));
        assert_eq!(queue.pending_bytes(), 300);

        let mut covered = [vec![0u8; 100], vec![0u8; 100], vec![0u8; 100]];
        let mut cursor = [0u64; 3];
        let mut calls = 0;
        let mut all_finished = Vec::new();
        while !queue.is_empty() {
            calls += 1;
            let plan = queue.plan(64);
            queue.commit(&plan);
            let mut frame_bytes = 0u64;
            for write in plan.writes {
                assert_eq!(write.item, 7);
                let Part::Buffer { buffer, range } = write.part else {
                    panic!("expected buffer part");
                };
                assert!(range.start < range.end);
                assert_eq!(range.start % COPY_ALIGNMENT, 0);
                assert_eq!(range.end % COPY_ALIGNMENT, 0);
                assert_eq!(range.start, cursor[buffer]);
                cursor[buffer] = range.end;
                frame_bytes += range.end - range.start;
                for byte in &mut covered[buffer][range.start as usize..range.end as usize] {
                    *byte += 1;
                }
            }
            assert_eq!(frame_bytes, plan.bytes);
            assert!(frame_bytes <= 64);
            all_finished.extend(plan.finished);
        }
        assert_eq!(calls, 5);
        assert_eq!(all_finished, vec![7]);
        assert_eq!(queue.pending_bytes(), 0);
        for buffer in &covered {
            assert!(buffer.iter().all(|&count| count == 1));
        }
    }

    #[test]
    fn plan_splits_textures_by_block_rows() {
        let mut queue = UploadQueue::default();
        queue.push(3, UploadShape::Texture(vec![LevelShape { bytes_per_row: 32, rows: 4 }]));

        let plan = queue.plan(70);
        queue.commit(&plan);
        assert_eq!(
            plan.writes,
            vec![PlannedWrite { item: 3, part: Part::TextureRows { level: 0, rows: 0..2 } }]
        );
        assert!(plan.finished.is_empty());
        assert_eq!(plan.bytes, 64);
        assert_eq!(queue.pending_bytes(), 64);

        let plan = queue.plan(70);
        queue.commit(&plan);
        assert_eq!(
            plan.writes,
            vec![PlannedWrite { item: 3, part: Part::TextureRows { level: 0, rows: 2..4 } }]
        );
        assert_eq!(plan.finished, vec![3]);
        assert_eq!(plan.bytes, 64);
        assert_eq!(queue.pending_bytes(), 0);
        assert!(queue.is_empty());
    }

    #[test]
    fn plan_keeps_arrival_order() {
        let mut queue = UploadQueue::default();
        queue.push(10, UploadShape::Buffers([16, 0, 8]));
        queue.push(20, UploadShape::Buffers([12, 12, 12]));

        let plan = queue.plan(40);
        queue.commit(&plan);
        assert_eq!(
            plan.writes,
            vec![
                PlannedWrite { item: 10, part: Part::Buffer { buffer: 0, range: 0..16 } },
                PlannedWrite { item: 10, part: Part::Buffer { buffer: 2, range: 0..8 } },
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 0, range: 0..12 } },
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 1, range: 0..4 } },
            ]
        );
        assert_eq!(plan.finished, vec![10]);

        let plan = queue.plan(100);
        queue.commit(&plan);
        assert_eq!(
            plan.writes,
            vec![
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 1, range: 4..12 } },
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 2, range: 0..12 } },
            ]
        );
        assert_eq!(plan.finished, vec![20]);
        assert!(queue.is_empty());
    }

    #[test]
    fn plan_stops_when_a_row_does_not_fit() {
        let cases = [(0u64, 32u64), (16, 32), (31, 32)];
        for (budget, bytes_per_row) in cases {
            let mut queue = UploadQueue::default();
            queue.push(1, UploadShape::Texture(vec![LevelShape { bytes_per_row, rows: 2 }]));
            queue.push(2, UploadShape::Buffers([4, 4, 4]));

            let plan = queue.plan(budget);
            queue.commit(&plan);
            assert!(plan.writes.is_empty());
            assert!(plan.finished.is_empty());
            assert_eq!(plan.bytes, 0);
            assert_eq!(queue.pending_bytes(), bytes_per_row * 2 + 12);
        }
    }

    #[test]
    fn plan_leaves_queue_unchanged_until_commit() {
        let mut queue = UploadQueue::default();
        queue.push(1, UploadShape::Buffers([16, 0, 8]));
        queue.push(2, UploadShape::Buffers([12, 12, 12]));

        let first = queue.plan(40);
        assert_eq!(queue.pending_bytes(), 60);
        assert!(!queue.is_empty());

        let second = queue.plan(40);
        assert_eq!(second.writes, first.writes);
        assert_eq!(second.finished, first.finished);
        assert_eq!(second.bytes, first.bytes);
        assert_eq!(queue.pending_bytes(), 60);

        queue.commit(&first);
        assert_eq!(queue.pending_bytes(), 20);
    }

    #[test]
    fn discard_removes_touched_items_and_keeps_later_items() {
        let mut queue = UploadQueue::default();
        queue.push(1, UploadShape::Buffers([64, 64, 64]));
        queue.push(2, UploadShape::Buffers([16, 16, 16]));

        let plan = queue.plan(80);
        assert!(!plan.writes.is_empty());
        assert!(plan.finished.is_empty());

        let discarded = queue.discard(&plan);
        assert_eq!(discarded, vec![1]);
        assert_eq!(queue.pending_bytes(), 48);

        let next = queue.plan(100);
        queue.commit(&next);
        assert_eq!(
            next.writes,
            vec![
                PlannedWrite { item: 2, part: Part::Buffer { buffer: 0, range: 0..16 } },
                PlannedWrite { item: 2, part: Part::Buffer { buffer: 1, range: 0..16 } },
                PlannedWrite { item: 2, part: Part::Buffer { buffer: 2, range: 0..16 } },
            ]
        );
        assert_eq!(next.finished, vec![2]);
        assert_eq!(queue.pending_bytes(), 0);
        assert!(queue.is_empty());
    }
}
