use std::{collections::VecDeque, ops::Range};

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

    fn plan_next(&mut self, budget: u64) -> Option<(Part, u64)> {
        match (&self.shape, &mut self.cursor) {
            (UploadShape::Buffers(sizes), Cursor::Buffers { buffer, offset }) => {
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
                    self.remaining = self.remaining.saturating_sub(take);
                    let index = *buffer;
                    if *offset >= size {
                        *buffer = buffer.saturating_add(1);
                        *offset = 0;
                    }
                    return Some((Part::Buffer { buffer: index, range: start..end }, take));
                }
                None
            }
            (UploadShape::Texture(levels), Cursor::Texture { level, row }) => {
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
                    self.remaining = self.remaining.saturating_sub(bytes);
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

    pub(crate) fn plan(&mut self, budget: u64) -> (Vec<PlannedWrite>, Vec<usize>) {
        if budget == 0 {
            return (Vec::new(), Vec::new());
        }
        let mut remaining_budget = budget;
        let mut writes = Vec::new();
        let mut finished = Vec::new();
        while let Some(entry) = self.entries.front_mut() {
            if entry.is_done() {
                if let Some(done) = self.entries.pop_front() {
                    finished.push(done.key);
                }
                continue;
            }
            let Some((part, bytes)) = entry.plan_next(remaining_budget) else {
                break;
            };
            let item = entry.key;
            writes.push(PlannedWrite { item, part });
            remaining_budget = remaining_budget.saturating_sub(bytes);
            self.pending_bytes = self.pending_bytes.saturating_sub(bytes);
            if entry.is_done()
                && let Some(done) = self.entries.pop_front()
            {
                finished.push(done.key);
            }
        }
        (writes, finished)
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
            let (writes, finished) = queue.plan(64);
            let mut frame_bytes = 0u64;
            for write in writes {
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
            assert!(frame_bytes <= 64);
            all_finished.extend(finished);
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

        let (writes, finished) = queue.plan(70);
        assert_eq!(
            writes,
            vec![PlannedWrite { item: 3, part: Part::TextureRows { level: 0, rows: 0..2 } }]
        );
        assert!(finished.is_empty());
        assert_eq!(queue.pending_bytes(), 64);

        let (writes, finished) = queue.plan(70);
        assert_eq!(
            writes,
            vec![PlannedWrite { item: 3, part: Part::TextureRows { level: 0, rows: 2..4 } }]
        );
        assert_eq!(finished, vec![3]);
        assert_eq!(queue.pending_bytes(), 0);
        assert!(queue.is_empty());
    }

    #[test]
    fn plan_keeps_arrival_order() {
        let mut queue = UploadQueue::default();
        queue.push(10, UploadShape::Buffers([16, 0, 8]));
        queue.push(20, UploadShape::Buffers([12, 12, 12]));

        let (writes, finished) = queue.plan(40);
        assert_eq!(
            writes,
            vec![
                PlannedWrite { item: 10, part: Part::Buffer { buffer: 0, range: 0..16 } },
                PlannedWrite { item: 10, part: Part::Buffer { buffer: 2, range: 0..8 } },
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 0, range: 0..12 } },
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 1, range: 0..4 } },
            ]
        );
        assert_eq!(finished, vec![10]);

        let (writes, finished) = queue.plan(100);
        assert_eq!(
            writes,
            vec![
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 1, range: 4..12 } },
                PlannedWrite { item: 20, part: Part::Buffer { buffer: 2, range: 0..12 } },
            ]
        );
        assert_eq!(finished, vec![20]);
        assert!(queue.is_empty());
    }

    #[test]
    fn plan_stops_when_a_row_does_not_fit() {
        let cases = [(0u64, 32u64), (16, 32), (31, 32)];
        for (budget, bytes_per_row) in cases {
            let mut queue = UploadQueue::default();
            queue.push(1, UploadShape::Texture(vec![LevelShape { bytes_per_row, rows: 2 }]));
            queue.push(2, UploadShape::Buffers([4, 4, 4]));

            let (writes, finished) = queue.plan(budget);
            assert!(writes.is_empty());
            assert!(finished.is_empty());
            assert_eq!(queue.pending_bytes(), bytes_per_row * 2 + 12);
        }
    }
}
