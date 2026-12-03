use std::{ops::Range, sync::Arc};

use egui::{Align2, Color32, Id, Painter, Pos2, Rect, Sense, Vec2};
use profiler::{CpuFrame, FrameRecord, GpuFrame, GpuPass, RecordedFrame, Span, SpanKind};

use super::{Details, LABEL_WIDTH, RULER_HEIGHT, palette};
use crate::ui::{
    components::{Dropdown, PanZoom, Tooltip},
    theme::{self, Weight},
};

const LABEL_PADDING: Vec2 = Vec2::new(8.0, 4.0);
const ROW: f32 = 19.0;
pub const MIN_LANES_HEIGHT: f32 = FIXED_LANES.len() as f32 * THREAD_ROWS as f32 * ROW;
const THREAD_ROWS: u8 = 2;
const BLOCK: f32 = 18.0;
const LABEL_FADE: Range<f32> = 12.0..22.0;
const NEIGHBOR_OPACITY: f32 = 0.4;
const MARGIN: f64 = 72.0 / 1281.0;
const TICK_LABEL_OFFSET: Vec2 = Vec2::new(5.0, 3.0);
const MAJOR_TICK: f32 = 11.0;
const MEDIUM_TICK: f32 = 6.0;
const MINOR_TICK: f32 = 3.0;
const TICK_BOTTOM: f32 = 1.0;
const MIN_MAJOR_SPACING: f32 = 70.0;
const ZOOM_PER_SCROLL: f32 = 0.002;
const ZOOM_PER_PIXEL: f32 = 0.01;
const MIN_RANGE: f64 = 1e-6;
const NANOS: f64 = 1e9;
const MAIN_THREAD: &str = "Main Thread";
const RENDER_THREAD: &str = "Render Thread";
const GPU_LANE: &str = "GPU";
const FIXED_LANES: [&str; 3] = [MAIN_THREAD, RENDER_THREAD, GPU_LANE];
const GPU_LANE_INDEX: usize = 2;
const SUBMIT_SPAN: &str = "RenderLoop.Submit";

#[derive(Clone, Copy, PartialEq, Eq)]
struct BlockKey {
    frame: RecordedFrame,
    thread: usize,
    span: usize,
}

struct Block {
    key: BlockKey,
    name: &'static str,
    current: bool,
    color: Color32,
    text: Color32,
    depth: u8,
    start: f64,
    end: f64,
}

struct Lane {
    name: Arc<str>,
    blocks: Vec<Block>,
}

#[derive(Default)]
pub struct Timeline {
    view: Option<(f64, f64)>,
    scroll: f32,
    selected: Option<(BlockKey, &'static str)>,
}

pub struct Frames<'h> {
    pub previous: Option<&'h FrameRecord>,
    pub current: &'h FrameRecord,
    pub next: Option<&'h FrameRecord>,
}

impl Timeline {
    pub fn selected_span(&self) -> Option<&'static str> {
        self.selected.filter(|(key, _)| key.thread != GPU_LANE_INDEX).map(|(_, name)| name)
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    pub fn show(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        frames: Option<&Frames<'_>>,
        menu: &mut Dropdown,
        details: &mut Details,
    ) {
        let Some((frames, zero)) = frames.and_then(|frames| Some((frames, zero(frames.current)?)))
        else {
            let names = FIXED_LANES.map(Arc::from);
            paint_frame(ui, rect, &names, &[lane_height(THREAD_ROWS); FIXED_LANES.len()], 0.0);
            super::details_menu(ui, rect, menu, details);
            return;
        };
        let length = frame_length(frames, zero);
        let lanes = lanes(frames, zero);
        let heights: Vec<f32> = lanes
            .iter()
            .enumerate()
            .map(|(index, lane)| {
                let deepest = lane.blocks.iter().map(|block| block.depth.saturating_add(1)).max();
                let least = if index < FIXED_LANES.len() { THREAD_ROWS } else { 1 };
                lane_height(deepest.unwrap_or(0).max(least))
            })
            .collect();
        let names: Vec<Arc<str>> = lanes.iter().map(|lane| Arc::clone(&lane.name)).collect();
        let plot = Rect::from_min_max(Pos2::new(rect.left() + LABEL_WIDTH, rect.top()), rect.max);
        let lanes_rect =
            Rect::from_min_max(Pos2::new(plot.left(), plot.top() + RULER_HEIGHT), plot.max);
        let labels_rect = Rect::from_min_max(
            Pos2::new(rect.left(), rect.top() + RULER_HEIGHT),
            Pos2::new(plot.left(), rect.bottom()),
        );
        let fitted = (-length * MARGIN, length * (1.0 + MARGIN));
        let response = ui.interact(plot, Id::unique("profiler timeline"), Sense::click_and_drag());
        let labels = ui.interact(labels_rect, Id::unique("profiler thread labels"), Sense::hover());
        let navigation = PanZoom::read(ui, &response);
        if navigation.reset {
            self.view = None;
            self.scroll = 0.0;
        }
        let (mut start, mut end) = self.view.unwrap_or(fitted);
        if end - start < MIN_RANGE {
            end = start + MIN_RANGE;
        }
        let width = f64::from(plot.width().max(1.0));
        let per_pixel = (end - start) / width;
        let shift = f64::from(navigation.pan.x + navigation.scroll.x) * per_pixel;
        start -= shift;
        end -= shift;
        let wheel_zoom = (-navigation.scroll.y * ZOOM_PER_SCROLL).exp() / navigation.pinch;
        let factor = f64::from(wheel_zoom * (-navigation.zoom * ZOOM_PER_PIXEL).exp());
        if factor != 1.0
            && let Some(anchor) = navigation.anchor
        {
            let span = (end - start).max(MIN_RANGE);
            let at = start + f64::from(anchor.x - plot.left()) * per_pixel;
            let range = (span * factor).max(MIN_RANGE);
            let share = (at - start) / span;
            start = at - share * range;
            end = start + range;
        }
        (start, end) = confine(start, end, extent(&lanes, fitted));
        if end - start < MIN_RANGE {
            end = start + MIN_RANGE;
        }
        if (start, end) != self.view.unwrap_or(fitted) {
            self.view = Some((start, end));
        }
        let mut vertical = navigation.pan.y;
        if labels.hovered() {
            vertical += ui.input(|input| input.smooth_scroll_delta().y);
        }
        let content: f32 = heights.iter().sum();
        let overflow = (content - lanes_rect.height()).max(0.0);
        self.scroll = (self.scroll - vertical).clamp(0.0, overflow);
        paint_frame(ui, rect, &names, &heights, self.scroll);
        let painter = ui.painter_at(plot);
        let span = (end - start).max(MIN_RANGE);
        let x_of = |time: f64| plot.left() + ((time - start) / span) as f32 * plot.width();
        ruler(&painter, plot, start, end, &x_of);
        let grid = ui.painter_at(lanes_rect);
        for boundary in [0.0, length] {
            grid.vline(
                x_of(boundary).floor() + 0.5,
                lanes_rect.y_range(),
                theme::line(palette::FRAME_BOUNDARY),
            );
        }
        let click = response.clicked().then(|| response.interact_pointer_pos()).flatten();
        if click.is_some() {
            self.selected = None;
        }
        let hover = (!response.dragged()).then(|| response.hover_pos()).flatten();
        let mut selected = None;
        let mut hovered = None;
        let mut top = lanes_rect.top() - self.scroll;
        for (lane_blocks, height) in lanes.iter().zip(heights) {
            let lane =
                Rect::from_min_size(Pos2::new(plot.left(), top), Vec2::new(plot.width(), height));
            let clip = lane.intersect(lanes_rect);
            let painter = ui.painter_at(clip);
            if clip.is_positive() {
                painter.hline(
                    lane.x_range(),
                    lane.bottom() - 0.5,
                    theme::line(theme::BORDER_SUBTLE),
                );
            }
            for block in &lane_blocks.blocks {
                let shape = block_rect(block, lane, &x_of);
                let visible = shape.intersect(clip);
                if visible.is_positive() {
                    paint_block(&painter, block, shape);
                }
                if click.is_some_and(|click| visible.contains(click)) {
                    self.selected = Some((block.key, block.name));
                }
                if hover.is_some_and(|pointer| visible.contains(pointer)) {
                    hovered = Some((block, shape));
                }
                if self.selected.is_some_and(|(key, _)| key == block.key) {
                    selected = Some((block, shape));
                }
            }
            top += height;
        }
        if let Some((block, shape)) = selected.or(hovered) {
            let visible = shape.intersect(lanes_rect);
            let points = visible.is_positive()
                && lanes_rect.y_range().contains(shape.top())
                && lanes_rect.y_range().contains(shape.bottom());
            let anchor = if points {
                visible
            } else {
                Rect::from_min_size(
                    lanes_rect.clamp(Pos2::new(shape.center().x, shape.bottom())),
                    Vec2::ZERO,
                )
            };
            block_tooltip(ui, block, &lanes, anchor, points);
        }
        super::details_menu(ui, rect, menu, details);
    }
}

impl Block {
    fn duration(&self) -> f64 {
        self.end - self.start
    }
}

fn lane_height(rows: u8) -> f32 {
    f32::from(rows) * ROW
}

fn block_tooltip(ui: &egui::Ui, block: &Block, lanes: &[Lane], anchor: Rect, points: bool) {
    let value = super::milliseconds(block.duration());
    let mut details = Vec::new();
    let is_gpu = block.key.thread == GPU_LANE_INDEX;
    let matching: Vec<&Block> = lanes
        .iter()
        .flat_map(|lane| &lane.blocks)
        .filter(|other| {
            other.current
                && other.name == block.name
                && (other.key.thread == GPU_LANE_INDEX) == is_gpu
        })
        .collect();
    if block.current && matching.len() > 1 {
        details.push(("Current frame accumulated time:".to_owned(), theme::TEXT_TERTIARY));
        if is_gpu {
            details.push((
                format!(
                    "{} for {} on GPU",
                    super::milliseconds(total(&matching)),
                    instances(matching.len())
                ),
                theme::TEXT_SECONDARY,
            ));
        } else {
            let on_thread: Vec<&Block> = matching
                .iter()
                .copied()
                .filter(|other| other.key.thread == block.key.thread)
                .collect();
            let threads = (0..lanes.len())
                .filter(|&thread| matching.iter().any(|other| other.key.thread == thread))
                .count();
            details.push((
                format!(
                    "{} for {} on thread '{}'",
                    super::milliseconds(total(&on_thread)),
                    instances(on_thread.len()),
                    lanes[block.key.thread].name
                ),
                theme::TEXT_SECONDARY,
            ));
            details.push((
                format!(
                    "{} for {} over {}",
                    super::milliseconds(total(&matching)),
                    instances(matching.len()),
                    threads_label(threads)
                ),
                theme::TEXT_SECONDARY,
            ));
        }
    }
    let tooltip = Tooltip { title: block.name, subtitle: None, value: &value, details: &details };
    tooltip.show(ui.ctx(), Id::unique("profiler block tooltip"), anchor, points);
}

fn total(blocks: &[&Block]) -> f64 {
    blocks.iter().map(|block| block.duration()).sum()
}

fn instances(count: usize) -> String {
    if count == 1 { "1 instance".to_owned() } else { format!("{count} instances") }
}

fn threads_label(count: usize) -> String {
    if count == 1 { "1 thread".to_owned() } else { format!("{count} threads") }
}

fn paint_frame(ui: &egui::Ui, rect: Rect, names: &[Arc<str>], heights: &[f32], scroll: f32) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, theme::BG_CANVAS);
    let column = Rect::from_min_max(rect.min, Pos2::new(rect.left() + LABEL_WIDTH, rect.bottom()));
    painter.rect_filled(column, 0.0, theme::BG_PANEL);
    painter.vline(column.right() - 0.5, column.y_range(), theme::line(theme::BORDER_SUBTLE));
    let ruler = Rect::from_min_max(rect.min, Pos2::new(rect.right(), rect.top() + RULER_HEIGHT));
    painter.rect_filled(ruler, 0.0, theme::BG_PANEL);
    painter.hline(ruler.x_range(), ruler.bottom() - 0.5, theme::line(theme::BORDER_SUBTLE));
    painter.vline(column.right() - 0.5, ruler.y_range(), theme::line(theme::BORDER_SUBTLE));
    let labels = Rect::from_min_max(
        Pos2::new(rect.left(), ruler.bottom()),
        Pos2::new(column.right() - 1.0, rect.bottom()),
    );
    let painter = ui.painter_at(labels);
    let mut top = labels.top() - scroll;
    for (name, height) in names.iter().zip(heights) {
        let lane =
            Rect::from_min_size(Pos2::new(labels.left(), top), Vec2::new(labels.width(), *height));
        painter.hline(lane.x_range(), lane.bottom() - 0.5, theme::line(theme::BORDER_SUBTLE));
        painter.text(
            lane.min + LABEL_PADDING,
            Align2::LEFT_TOP,
            name.as_ref(),
            theme::weighted(theme::SIZE_SM, Weight::Medium),
            theme::TEXT_PRIMARY,
        );
        top += height;
    }
}

fn block_rect(block: &Block, lane: Rect, x_of: &impl Fn(f64) -> f32) -> Rect {
    let left = x_of(block.start).round();
    let right = (x_of(block.end).round() - 1.0).max(left + 1.0);
    let top = lane.top() + f32::from(block.depth) * ROW;
    Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, top + BLOCK))
}

fn paint_block(painter: &Painter, block: &Block, shape: Rect) {
    painter.rect_filled(shape, 0.0, block.color);
    let opacity =
        ((shape.width() - LABEL_FADE.start) / (LABEL_FADE.end - LABEL_FADE.start)).clamp(0.0, 1.0);
    if opacity > 0.0 {
        let font = theme::weighted(theme::SIZE_XS, Weight::Medium);
        let color = block.text.gamma_multiply(opacity);
        let label = format!("{} ({:.2}ms)", block.name, block.duration() * 1000.0);
        let galley = painter.layout_no_wrap(label, font, color);
        let position = shape.center() - galley.size() / 2.0;
        let clip = shape.intersect(painter.clip_rect());
        painter.with_clip_rect(clip).galley(position.round(), galley, color);
    }
}

fn ruler(painter: &Painter, plot: Rect, start: f64, end: f64, x_of: &impl Fn(f64) -> f32) {
    let per_pixel_ms = (end - start).max(MIN_RANGE) * 1000.0 / f64::from(plot.width().max(1.0));
    let (major, minors) = major_step(per_pixel_ms * f64::from(MIN_MAJOR_SPACING));
    let minor = major / f64::from(minors);
    let decimals = decimals(major);
    let bottom = plot.top() + RULER_HEIGHT - TICK_BOTTOM;
    let first = (start * 1000.0 / minor).floor() as i64;
    let last = (end * 1000.0 / minor).ceil() as i64;
    let grid_top = plot.top() + RULER_HEIGHT;
    for step in first..=last {
        let ms = step as f64 * minor;
        let x = x_of(ms / 1000.0).floor() + 0.5;
        let position = step.rem_euclid(i64::from(minors));
        if position == 0 {
            painter.vline(x, bottom - MAJOR_TICK..=bottom, theme::line(theme::TEXT_TERTIARY));
            painter.vline(x, grid_top..=plot.bottom(), theme::line(palette::GRID));
            let label = format!("{ms:.decimals$}ms");
            painter.text(
                Pos2::new(x - 0.5, plot.top()) + TICK_LABEL_OFFSET,
                Align2::LEFT_TOP,
                label,
                theme::font(theme::SIZE_MD),
                theme::TEXT_TERTIARY,
            );
        } else {
            let medium = minors % 2 == 0 && position == i64::from(minors / 2);
            let height = if medium { MEDIUM_TICK } else { MINOR_TICK };
            painter.vline(x, bottom - height..=bottom, theme::line(theme::BORDER_STRONG));
        }
    }
}

fn major_step(rough_ms: f64) -> (f64, u32) {
    let magnitude = 10_f64.powf(rough_ms.max(1e-6).log10().floor());
    [(1.0, 4), (2.0, 4), (5.0, 5), (10.0, 4)]
        .into_iter()
        .map(|(step, minors)| (step * magnitude, minors))
        .find(|&(step, _)| step >= rough_ms)
        .unwrap_or((10.0 * magnitude, 4))
}

fn decimals(step_ms: f64) -> usize {
    if step_ms >= 1.0 { 0 } else { (-step_ms.log10()).ceil() as usize }
}

fn lanes(frames: &Frames<'_>, zero: u64) -> Vec<Lane> {
    let neighbors = [(frames.previous, false), (Some(frames.current), true), (frames.next, false)];
    let mut lanes: Vec<Lane> = FIXED_LANES
        .into_iter()
        .map(|name| Lane { name: Arc::from(name), blocks: Vec::new() })
        .collect();
    for (record, current) in neighbors {
        let Some(record) = record else {
            continue;
        };
        let place = Place { zero, frame: record.frame, current };
        for (thread, cpu) in [&record.main, &record.render].into_iter().enumerate() {
            if let Some(cpu) = cpu {
                let blocks = &mut lanes[thread].blocks;
                for (index, span) in cpu.spans().iter().enumerate() {
                    blocks.push(place.block(span, thread, index));
                }
            }
        }
        if let GpuFrame::Measured(times) = &record.gpu {
            let origin = gpu_origin(record, zero);
            let blocks = &mut lanes[GPU_LANE_INDEX].blocks;
            for (index, pass) in times.passes.iter().enumerate() {
                blocks.push(place.gpu_block(pass, origin, index));
            }
        }
        for (index, worker) in record.workers.iter().enumerate() {
            let thread = match lanes.iter().position(|lane| lane.name == worker.thread) {
                Some(thread) => thread,
                None => {
                    lanes.push(Lane { name: Arc::clone(&worker.thread), blocks: Vec::new() });
                    lanes.len() - 1
                }
            };
            lanes[thread].blocks.push(place.block(&worker.span, thread, index));
        }
    }
    lanes
}

struct Place {
    zero: u64,
    frame: RecordedFrame,
    current: bool,
}

impl Place {
    fn block(&self, span: &Span, thread: usize, index: usize) -> Block {
        let opacity = if self.current { 1.0 } else { NEIGHBOR_OPACITY };
        let (color, text) = match span.kind {
            SpanKind::Work(category) => (palette::category(category), palette::BLOCK_TEXT),
            SpanKind::Wait => (palette::WAITING, theme::TEXT_TERTIARY),
        };
        let start = seconds(span.start, self.zero);
        Block {
            key: BlockKey { frame: self.frame, thread, span: index },
            name: span.name(),
            current: self.current,
            color: color.gamma_multiply(opacity),
            text: text.gamma_multiply(opacity),
            depth: span.depth,
            start,
            end: start + span.duration().as_secs_f64(),
        }
    }

    fn gpu_block(&self, pass: &GpuPass, origin: f64, index: usize) -> Block {
        let opacity = if self.current { 1.0 } else { NEIGHBOR_OPACITY };
        let color = pass.category().map_or(palette::GPU_OTHERS, palette::gpu_category);
        let start = origin + pass.start.as_secs_f64();
        Block {
            key: BlockKey { frame: self.frame, thread: GPU_LANE_INDEX, span: index },
            name: pass.entry.name,
            current: self.current,
            color: color.gamma_multiply(opacity),
            text: palette::BLOCK_TEXT.gamma_multiply(opacity),
            depth: pass.entry.depth,
            start,
            end: start + pass.duration.as_secs_f64(),
        }
    }
}

fn gpu_origin(record: &FrameRecord, zero: u64) -> f64 {
    let Some(render) = &record.render else {
        return 0.0;
    };
    let nanos = render
        .spans()
        .iter()
        .find(|span| span.name() == SUBMIT_SPAN)
        .map(|span| span.start)
        .or_else(|| render.start());
    nanos.map_or(0.0, |start| seconds(start, zero))
}

fn extent(lanes: &[Lane], fitted: (f64, f64)) -> (f64, f64) {
    lanes
        .iter()
        .flat_map(|lane| &lane.blocks)
        .fold(fitted, |(first, last), block| (first.min(block.start), last.max(block.end)))
}

fn confine(start: f64, end: f64, (first, last): (f64, f64)) -> (f64, f64) {
    let range = (end - start).max(MIN_RANGE);
    if range >= last - first {
        return (first, last.max(first + MIN_RANGE));
    }
    let start = start.max(first).min(last - range);
    (start, start + range)
}

fn zero(record: &FrameRecord) -> Option<u64> {
    [&record.main, &record.render].into_iter().flatten().filter_map(CpuFrame::start).min()
}

fn frame_length(frames: &Frames<'_>, zero: u64) -> f64 {
    if let Some(next) = frames.next.and_then(self::zero) {
        let length = seconds(next, zero);
        if length > 0.0 {
            return length.max(MIN_RANGE);
        }
    }
    let last = [&frames.current.main, &frames.current.render]
        .into_iter()
        .flatten()
        .filter_map(CpuFrame::end)
        .map(|end| seconds(end, zero))
        .fold(0.0, f64::max);
    frames.current.frame_time.map_or(last, |time| time.as_secs_f64().max(last)).max(MIN_RANGE)
}

fn seconds(nanos: u64, zero: u64) -> f64 {
    (i128::from(nanos) - i128::from(zero)) as f64 / NANOS
}

#[cfg(test)]
mod tests {
    use std::{thread, time::Duration};

    use profiler::{GpuCategory, GpuEntry, GpuEntryKind, GpuTimes, PassStats, RenderFrame, Vram};

    use super::*;

    fn cpu_frame(build: impl FnOnce() + Send) -> CpuFrame {
        thread::scope(|scope| {
            scope
                .spawn(|| {
                    profiler::frame_thread();
                    build();
                    profiler::end_frame()
                })
                .join()
                .expect("profiler thread panicked")
        })
    }

    #[test]
    fn gpu_lane_places_passes_from_submit_span_and_uses_gpu_palette() {
        let render = cpu_frame(|| {
            profiler::scope!("RenderLoop", rendering);
            {
                profiler::scope!("Renderer.Record");
            }
            {
                profiler::scope!("RenderLoop.Submit");
            }
        });
        let submit = render.spans().iter().find(|span| span.name() == SUBMIT_SPAN).unwrap().start;
        let zero = render.start().unwrap();
        let record = FrameRecord {
            frame: RecordedFrame::FIRST,
            rendered: RenderFrame::new(1),
            frame_time: Some(Duration::from_millis(16)),
            input_delay: None,
            main: None,
            render: Some(render),
            workers: Vec::new(),
            gpu: GpuFrame::Measured(GpuTimes {
                span: Duration::from_millis(5),
                passes: vec![GpuPass {
                    entry: GpuEntry {
                        name: "DrawOpaqueObjects",
                        kind: GpuEntryKind::Pass(GpuCategory::Opaque),
                        depth: 1,
                        stats: PassStats::default(),
                    },
                    start: Duration::from_millis(1),
                    duration: Duration::from_millis(3),
                }],
            }),
            ram: None,
            vram: Vram::default(),
        };
        let frames = Frames { previous: None, current: &record, next: None };
        let built = lanes(&frames, zero);
        assert_eq!(built.len(), 3);
        assert_eq!(built[GPU_LANE_INDEX].name.as_ref(), GPU_LANE);
        let block = &built[GPU_LANE_INDEX].blocks[0];
        let expected_start = seconds(submit, zero) + 0.001;
        assert_eq!(block.name, "DrawOpaqueObjects");
        assert_eq!(block.depth, 1);
        assert_eq!(block.color, palette::gpu_category(GpuCategory::Opaque));
        assert!((block.start - expected_start).abs() < 1e-9);
        assert!((block.duration() - 0.003).abs() < 1e-9);
    }
}
