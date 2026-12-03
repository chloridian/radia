use std::{cmp::Reverse, mem, time::Duration};

use crate::cpu::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    pub name: &'static str,
    pub wait: bool,
    pub depth: u8,
    pub total: Duration,
    pub own: Duration,
    pub calls: u32,
}

struct Merged {
    node: Node,
    children: Vec<usize>,
}

pub fn hierarchy(spans: &[Span]) -> Vec<Node> {
    let (mut merged, roots) = build_tree(spans);
    compute_own_times(&mut merged);
    flatten_sorted(&mut merged, roots)
}

fn build_tree(spans: &[Span]) -> (Vec<Merged>, Vec<usize>) {
    let mut merged: Vec<Merged> = Vec::with_capacity(spans.len());
    let mut roots = Vec::new();
    let mut path: Vec<usize> = Vec::new();
    for span in spans {
        path.truncate(usize::from(span.depth));
        let siblings = match path.last() {
            Some(&parent) => &merged[parent].children,
            None => &roots,
        };
        let existing = siblings.iter().copied().find(|&index| {
            let node = &merged[index].node;
            node.name == span.name() && node.wait == span.is_wait()
        });
        let index = match existing {
            Some(index) => {
                let node = &mut merged[index].node;
                node.total += span.duration();
                node.calls += 1;
                index
            }
            None => {
                let index = merged.len();
                let depth = u8::try_from(path.len()).unwrap_or(u8::MAX);
                let node = Node {
                    name: span.name(),
                    wait: span.is_wait(),
                    depth,
                    total: span.duration(),
                    own: Duration::ZERO,
                    calls: 1,
                };
                merged.push(Merged { node, children: Vec::new() });
                match path.last() {
                    Some(&parent) => merged[parent].children.push(index),
                    None => roots.push(index),
                }
                index
            }
        };
        path.push(index);
    }
    (merged, roots)
}

fn compute_own_times(merged: &mut [Merged]) {
    for index in 0..merged.len() {
        let children: Duration =
            merged[index].children.iter().map(|&child| merged[child].node.total).sum();
        let node = &mut merged[index].node;
        node.own = node.total.saturating_sub(children);
    }
}

fn flatten_sorted(merged: &mut [Merged], mut roots: Vec<usize>) -> Vec<Node> {
    let mut ordered = Vec::with_capacity(merged.len());
    sort_indices(merged, &mut roots);
    let mut stack: Vec<usize> = roots.into_iter().rev().collect();
    while let Some(index) = stack.pop() {
        ordered.push(merged[index].node);
        let mut children = mem::take(&mut merged[index].children);
        sort_indices(merged, &mut children);
        stack.extend(children.into_iter().rev());
    }
    ordered
}

fn sort_indices(merged: &[Merged], indices: &mut [usize]) {
    indices.sort_by_key(|&index| {
        let node = &merged[index].node;
        (node.wait, Reverse(node.total))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{Category, Marker, SpanKind};

    static RECORD: Marker = Marker::Work { name: "Renderer.Record", category: None };
    static OTHER_RECORD: Marker = Marker::Work { name: "Renderer.Record", category: None };
    static PASS: Marker = Marker::Work { name: "DrawOpaqueObjects", category: None };
    static OVERLAY: Marker = Marker::Work { name: "Overlay.Draw", category: None };
    static PRESENT: Marker = Marker::Wait { name: "Surface.Present" };

    #[test]
    fn repeated_spans_merge_and_keep_their_own_time() {
        let span = |marker: &'static Marker, depth, duration: u32| Span {
            marker,
            start: 0,
            duration: duration * 1_000_000,
            depth,
            kind: match marker {
                Marker::Work { .. } => SpanKind::Work(Category::Rendering),
                Marker::Wait { .. } => SpanKind::Wait,
            },
        };
        let spans = [
            span(&RECORD, 0, 10),
            span(&PASS, 1, 2),
            span(&PASS, 1, 3),
            span(&PRESENT, 0, 20),
            span(&OVERLAY, 0, 7),
            span(&OTHER_RECORD, 0, 4),
            span(&PASS, 1, 4),
        ];
        let ms = Duration::from_millis;
        let nodes: Vec<_> = hierarchy(&spans)
            .iter()
            .map(|node| (node.name, node.depth, node.total, node.own, node.calls))
            .collect();
        assert_eq!(
            nodes,
            [
                ("Renderer.Record", 0, ms(14), ms(5), 2),
                ("DrawOpaqueObjects", 1, ms(9), ms(9), 3),
                ("Overlay.Draw", 0, ms(7), ms(7), 1),
                ("Surface.Present", 0, ms(20), ms(20), 1),
            ]
        );
    }
}
