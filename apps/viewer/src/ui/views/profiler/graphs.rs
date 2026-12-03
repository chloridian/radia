use std::{collections::VecDeque, ops::Range, slice, sync::Arc, time::Duration};

use egui::{Align2, Color32, Galley, Id, Mesh, Painter, Pos2, Rect, Sense, Shape, Vec2};
use profiler::{
    Category, FrameRecord, GpuCategory, GpuFrame, HISTORY_FRAMES, PassStats, RecordedFrame,
    RenderFrame, SpanKind,
};

use super::palette;
use crate::ui::{
    components::PanZoom,
    theme::{self, Weight},
};

const GUIDES: [(Duration, &str); 3] = [
    (Duration::from_micros(16_667), "16.7ms"),
    (Duration::from_micros(33_333), "33.3ms"),
    (Duration::from_micros(66_667), "66.7ms"),
];
const LEGEND_WIDTH: f32 = 175.0;
const HEADER_HEIGHT: f32 = 26.0;
const HEADER_PADDING: f32 = 8.0;
const LEGEND_LEFT: f32 = 10.0;
const LEGEND_ROW: f32 = 18.0;
const LEGEND_PADDING: f32 = 8.0;
const SWATCH: f32 = 8.0;
const GUIDE_TEXT: f32 = 10.0;
const GUIDE_LABEL_GAP: f32 = 6.0;
const GUIDE_LABEL_RIGHT: f32 = 6.0;
const TAG_PADDING: Vec2 = Vec2::new(6.0, 2.0);
const TAG_GAP: f32 = 4.0;
const TAG_EDGE: f32 = 2.0;
const TAG_SPACING: f32 = 1.0;
const DIMMED: f32 = 0.3;
const HEADROOM: f64 = 1.1;
const MIN_TIMED_CEILING: Duration = Duration::from_micros(23_333);
const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * MIB;

const CPU_LEGEND: [(&str, Color32); 6] = [
    (Category::Rendering.label(), palette::CAT_RENDERING),
    (Category::Scripts.label(), palette::CAT_SCRIPTS),
    (Category::Streaming.label(), palette::CAT_STREAMING),
    (Category::Networking.label(), palette::CAT_NETWORKING),
    (Category::Ui.label(), palette::CAT_UI),
    (Category::Others.label(), palette::CAT_OTHERS),
];
const GPU_LEGEND: [(&str, Color32); 7] = [
    (GpuCategory::Opaque.label(), palette::GPU_OPAQUE),
    (GpuCategory::Transparent.label(), palette::GPU_TRANSPARENT),
    (GpuCategory::ShadowsAndDepth.label(), palette::GPU_SHADOWS),
    (GpuCategory::GlobalIllumination.label(), palette::GPU_GI),
    (GpuCategory::PostProcessing.label(), palette::GPU_POST),
    (GpuCategory::Ui.label(), palette::GPU_UI),
    (GpuCategory::Others.label(), palette::GPU_OTHERS),
];
const MEMORY_LEGEND: [(&str, Color32); 7] = [
    ("GPU Memory", palette::MEM_GPU),
    ("Process Memory", palette::MEM_PROCESS),
    ("Streaming Memory", palette::CAT_STREAMING),
    ("Texture Memory", palette::MEM_TEXTURE),
    ("Mesh Memory", palette::CAT_UI),
    ("Material Count", palette::GPU_POST),
    ("Object Count", palette::CAT_SCRIPTS),
];
const RENDERING_LEGEND: [(&str, Color32); 5] = [
    ("Batches", palette::GPU_GI),
    ("Draw Calls", palette::CAT_RENDERING),
    ("Pipeline Switches", palette::GPU_POST),
    ("Triangles", theme::TEXT_SECONDARY),
    ("Vertices", palette::GPU_TRANSPARENT),
];
const MODULES: [Module; 4] = [
    Module { title: "CPU Usage", height: 146.0, legend: &CPU_LEGEND, chart: Chart::Cpu },
    Module { title: "GPU Usage", height: 164.0, legend: &GPU_LEGEND, chart: Chart::Gpu },
    Module { title: "Memory", height: 164.0, legend: &MEMORY_LEGEND, chart: Chart::Memory },
    Module {
        title: "Rendering",
        height: 128.0,
        legend: &RENDERING_LEGEND,
        chart: Chart::Rendering,
    },
];

#[derive(Clone, Copy)]
enum Chart {
    Cpu,
    Gpu,
    Memory,
    Rendering,
}

struct Module {
    title: &'static str,
    height: f32,
    legend: &'static [(&'static str, Color32)],
    chart: Chart,
}

struct Series {
    color: Color32,
    values: Vec<f64>,
    format: fn(f64) -> String,
}

struct FrameSummary {
    frame: RecordedFrame,
    rendered: RenderFrame,
    cpu: [f64; Category::ALL.len()],
    gpu: [f64; 7],
    rendering: PassStats,
    gpu_pending: bool,
    gpu_memory: f64,
    process_memory: f64,
}

#[derive(Default)]
struct SeriesCache {
    frames: VecDeque<FrameSummary>,
    pending_gpu: usize,
    parents: Vec<SpanKind>,
}

struct SpanCache {
    span: &'static str,
    color: Option<Color32>,
    frames: VecDeque<(RecordedFrame, RenderFrame, f64)>,
    parents: Vec<(bool, SpanKind)>,
}

struct Window<'h> {
    records: &'h VecDeque<FrameRecord>,
    summaries: &'h VecDeque<FrameSummary>,
    columns: Vec<Column>,
    column_of: Vec<usize>,
}

struct Column {
    frames: Range<usize>,
    left: f32,
    right: f32,
}

#[derive(Default)]
pub struct Graphs {
    scroll: f32,
    cache: SeriesCache,
    span: Option<SpanCache>,
}

impl Graphs {
    pub fn content_height() -> f32 {
        MODULES.iter().map(|module| module.height).sum()
    }

    pub fn show(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        records: &VecDeque<FrameRecord>,
        shown: Option<RecordedFrame>,
        span: Option<&'static str>,
    ) -> Option<RecordedFrame> {
        let grab = ui.style().interaction.resize_grab_radius_side;
        let hit = rect.with_max_y(rect.bottom() - grab);
        let response = ui.interact(hit, Id::unique("profiler graphs"), Sense::click_and_drag());
        let navigation = PanZoom::read(ui, &response);
        let overflow = (Self::content_height() - rect.height()).max(0.0);
        self.scroll = (self.scroll - navigation.scroll.y).clamp(0.0, overflow);
        self.cache.sync(records);
        let highlight = match span {
            Some(span) => {
                let cache = match &mut self.span {
                    Some(cache) if cache.span == span => cache,
                    slot => slot.insert(SpanCache::new(span)),
                };
                cache.sync(records);
                cache.series()
            }
            None => {
                self.span = None;
                None
            }
        };
        let pixel = 1.0 / ui.pixels_per_point();
        let chart_right = (rect.right() / pixel).floor() * pixel;
        let window = Window::new(
            records,
            &self.cache.frames,
            rect.left() + LEGEND_WIDTH,
            chart_right,
            pixel,
        );
        let mut selected = None;
        if navigation.select
            && let Some(pointer) = response.interact_pointer_pos()
            && pointer.x > rect.left() + LEGEND_WIDTH
        {
            selected = window.frame_at(pointer.x);
        }
        let shown = shown.and_then(|frame| {
            window.records.binary_search_by_key(&frame, |record| record.frame).ok()
        });
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::BG_CANVAS);
        let mut top = rect.top() - self.scroll;
        for (index, module) in MODULES.iter().enumerate() {
            let area = Rect::from_min_size(
                Pos2::new(rect.left(), top),
                Vec2::new(rect.width(), module.height),
            );
            if area.intersects(rect) {
                let border = index + 1 < MODULES.len();
                let highlight =
                    matches!(module.chart, Chart::Cpu).then_some(highlight.as_ref()).flatten();
                paint_module(&painter, area, module, border, &window, shown, highlight);
            }
            top += module.height;
        }
        selected
    }
}

impl SeriesCache {
    fn sync(&mut self, records: &VecDeque<FrameRecord>) {
        let Some(first) = records.front() else {
            self.frames.clear();
            self.pending_gpu = 0;
            return;
        };
        while let Some(front) = self.frames.front()
            && front.rendered < first.rendered
        {
            if self.frames.pop_front().is_some_and(|entry| entry.gpu_pending) {
                self.pending_gpu -= 1;
            }
        }
        let aligned = self.frames.len() <= records.len()
            && self
                .frames
                .front()
                .is_none_or(|entry| entry.frame == first.frame && entry.rendered == first.rendered)
            && self.frames.back().is_none_or(|entry| {
                let record = &records[self.frames.len() - 1];
                entry.frame == record.frame && entry.rendered == record.rendered
            });
        if !aligned {
            self.frames.clear();
            self.pending_gpu = 0;
        }
        if self.pending_gpu > 0 {
            for (entry, record) in self.frames.iter_mut().zip(records.iter()) {
                if entry.gpu_pending && record.gpu != GpuFrame::Pending {
                    (entry.gpu, entry.rendering) = gpu_totals(record);
                    entry.gpu_pending = false;
                    self.pending_gpu -= 1;
                    if self.pending_gpu == 0 {
                        break;
                    }
                }
            }
        }
        for record in records.iter().skip(self.frames.len()) {
            let cpu = cpu_totals(record, &mut self.parents);
            let (gpu, rendering) = gpu_totals(record);
            let gpu_pending = record.gpu == GpuFrame::Pending;
            if gpu_pending {
                self.pending_gpu += 1;
            }
            let (gpu_memory, process_memory) = memory_totals(record);
            self.frames.push_back(FrameSummary {
                frame: record.frame,
                rendered: record.rendered,
                cpu,
                gpu,
                rendering,
                gpu_pending,
                gpu_memory,
                process_memory,
            });
        }
    }
}

impl SpanCache {
    fn new(span: &'static str) -> Self {
        Self { span, color: None, frames: VecDeque::new(), parents: Vec::new() }
    }

    fn sync(&mut self, records: &VecDeque<FrameRecord>) {
        let Some(first) = records.front() else {
            self.frames.clear();
            self.color = None;
            return;
        };
        while self.frames.front().is_some_and(|&(_, rendered, _)| rendered < first.rendered) {
            self.frames.pop_front();
        }
        let aligned = self.frames.len() <= records.len()
            && self.frames.front().is_none_or(|&(frame, rendered, _)| {
                frame == first.frame && rendered == first.rendered
            })
            && self.frames.back().is_none_or(|&(frame, rendered, _)| {
                let record = &records[self.frames.len() - 1];
                frame == record.frame && rendered == record.rendered
            });
        if !aligned {
            self.frames.clear();
            self.color = None;
        }
        for record in records.iter().skip(self.frames.len()) {
            let value = span_total(record, self.span, &mut self.color, &mut self.parents);
            self.frames.push_back((record.frame, record.rendered, value));
        }
    }

    fn series(&self) -> Option<Series> {
        self.color.map(|color| Series {
            color,
            values: self.frames.iter().map(|&(_, _, value)| value).collect(),
            format: milliseconds,
        })
    }
}

impl<'h> Window<'h> {
    fn new(
        records: &'h VecDeque<FrameRecord>,
        summaries: &'h VecDeque<FrameSummary>,
        left: f32,
        right: f32,
        pixel: f32,
    ) -> Self {
        let pixels = ((right - left) / pixel).floor().max(1.0) as u64;
        let history = HISTORY_FRAMES as u64;
        let span = |frame: RecordedFrame| {
            let value = frame.get();
            let start = value.saturating_mul(pixels) / history;
            let end = value.saturating_add(1).saturating_mul(pixels) / history;
            (start, end.max(start + 1))
        };
        let newest = records.back().map_or(0, |record| span(record.frame).1);
        let x = |column: u64| right - newest.saturating_sub(column) as f32 * pixel;
        let mut columns: Vec<Column> = Vec::new();
        let mut column_of = Vec::with_capacity(records.len());
        let mut current = None;
        for (index, record) in records.iter().enumerate() {
            let (start, end) = span(record.frame);
            match columns.last_mut() {
                Some(column) if current == Some(start) => {
                    column.frames.end = index + 1;
                    column.right = x(end);
                }
                _ => {
                    columns.push(Column { frames: index..index + 1, left: x(start), right: x(end) })
                }
            }
            current = Some(start);
            column_of.push(columns.len() - 1);
        }
        Self { records, summaries, columns, column_of }
    }

    fn x(&self, index: usize) -> f32 {
        let column = &self.columns[self.column_of[index]];
        (column.left + column.right) / 2.0
    }

    fn frame_at(&self, x: f32) -> Option<RecordedFrame> {
        if self.columns.first().is_some_and(|first| x <= first.left) {
            return self.records.front().map(|record| record.frame);
        }
        if self.columns.last().is_some_and(|last| x >= last.right) {
            return self.records.back().map(|record| record.frame);
        }
        let column = self.columns.partition_point(|column| column.right <= x);
        let column = self.columns.get(column).or(self.columns.last())?;
        let slowest = column.frames.clone().max_by_key(|&index| self.records[index].frame_time);
        slowest.map(|index| self.records[index].frame)
    }

    fn peak(&self, values: &[f64], column: &Column) -> f64 {
        values[column.frames.clone()].iter().copied().fold(0.0, f64::max)
    }
}

fn paint_module(
    painter: &Painter,
    area: Rect,
    module: &Module,
    border: bool,
    window: &Window<'_>,
    shown: Option<usize>,
    highlight: Option<&Series>,
) {
    let bottom = if border { area.bottom() - 1.0 } else { area.bottom() };
    let body = Rect::from_min_max(area.min, Pos2::new(area.right(), bottom));
    painter.rect_filled(area, 0.0, theme::BG_PANEL);
    if border {
        painter.hline(area.x_range(), area.bottom() - 0.5, theme::line(theme::BORDER_SUBTLE));
    }
    let legend = Rect::from_min_max(body.min, Pos2::new(body.left() + LEGEND_WIDTH, body.bottom()));
    painter.vline(legend.right() - 0.5, legend.y_range(), theme::line(theme::BORDER_SUBTLE));
    let header = Rect::from_min_max(
        legend.min,
        Pos2::new(legend.right() - 1.0, legend.top() + HEADER_HEIGHT),
    );
    painter.text(
        Pos2::new(header.left() + HEADER_PADDING, header.center().y),
        Align2::LEFT_CENTER,
        module.title,
        theme::weighted(theme::SIZE_SM, Weight::SemiBold),
        theme::TEXT_PRIMARY,
    );
    let mut row = header.bottom();
    for &(name, color) in module.legend {
        let left = legend.left() + LEGEND_LEFT + LEGEND_PADDING;
        let middle = row + LEGEND_ROW / 2.0;
        let swatch =
            Rect::from_min_size(Pos2::new(left, middle - SWATCH / 2.0), Vec2::splat(SWATCH));
        painter.rect_filled(swatch, theme::RADIUS_SM, color);
        painter.text(
            Pos2::new(swatch.right() + LEGEND_PADDING, middle),
            Align2::LEFT_CENTER,
            name,
            theme::font(theme::SIZE_SM),
            theme::TEXT_SECONDARY,
        );
        row += LEGEND_ROW;
    }
    let chart = Rect::from_min_max(Pos2::new(legend.right(), body.top()), body.max);
    painter.rect_filled(chart, 0.0, theme::BG_CANVAS);
    let painter = painter.with_clip_rect(chart.intersect(painter.clip_rect()));
    let (mut series, timed) = match module.chart {
        Chart::Cpu => (cpu_series(window.summaries), true),
        Chart::Gpu => (gpu_series(window.summaries), true),
        Chart::Memory => (memory_series(window.summaries), false),
        Chart::Rendering => (rendering_series(window.summaries), false),
    };
    if highlight.is_some() {
        for series in &mut series {
            series.color = series.color.gamma_multiply(DIMMED);
        }
    }
    let tops = match module.chart {
        Chart::Cpu | Chart::Gpu => stack(&series),
        Chart::Memory => series.iter().map(|series| series.values.clone()).collect(),
        Chart::Rendering => series.iter().map(|series| normalized(&series.values)).collect(),
    };
    let peak = tops.iter().flatten().copied().fold(0.0, f64::max);
    let ceiling = if timed {
        if peak > 0.0 {
            (peak * HEADROOM)
                .clamp(MIN_TIMED_CEILING.as_secs_f64(), GUIDES[2].0.as_secs_f64() * HEADROOM)
        } else {
            0.0
        }
    } else {
        peak * HEADROOM
    };
    let y = |value: f64| {
        let share = if ceiling > 0.0 { (value / ceiling) as f32 } else { 0.0 };
        chart.bottom() - share * chart.height()
    };
    if timed {
        paint_bands(&painter, window, &series, &tops, &y);
        if let Some(highlight) = highlight {
            let values = slice::from_ref(&highlight.values);
            paint_bands(&painter, window, slice::from_ref(highlight), values, &y);
        }
        if ceiling > 0.0 {
            for (time, label) in GUIDES {
                let time = time.as_secs_f64();
                guide(&painter, chart, y(time), label);
            }
        }
    } else {
        for (series, tops) in series.iter().zip(&tops) {
            let points: Vec<Pos2> = window
                .columns
                .iter()
                .map(|column| {
                    let value = window.peak(tops, column);
                    Pos2::new((column.left + column.right) / 2.0, y(value).floor() + 0.5)
                })
                .collect();
            painter.add(Shape::line(points, theme::line(series.color)));
        }
    }
    if let Some(index) = shown.filter(|&index| index < window.records.len()) {
        let tagged: Vec<(&Series, &[f64])> = match highlight {
            Some(highlight) => vec![(highlight, &highlight.values)],
            None => series.iter().zip(&tops).map(|(series, tops)| (series, &tops[..])).collect(),
        };
        let tags = tagged
            .into_iter()
            .map(|(series, tops)| {
                let anchor = y(tops.iter().sum::<f64>() / tops.len().max(1) as f64);
                (anchor, (series.format)(series.values[index]), series.color)
            })
            .collect();
        let x = window.x(index).floor();
        painter.vline(x + 0.5, chart.y_range(), theme::line(theme::ACCENT));
        paint_tags(&painter, chart, x, tags);
    }
}

fn stack(series: &[Series]) -> Vec<Vec<f64>> {
    let mut tops: Vec<Vec<f64>> = Vec::with_capacity(series.len());
    for series in series {
        let top = match tops.last() {
            Some(below) => {
                below.iter().zip(&series.values).map(|(below, value)| below + value).collect()
            }
            None => series.values.clone(),
        };
        tops.push(top);
    }
    tops
}

fn paint_bands(
    painter: &Painter,
    window: &Window<'_>,
    series: &[Series],
    tops: &[Vec<f64>],
    y: &impl Fn(f64) -> f32,
) {
    let count = window.columns.len();
    let mut mesh = Mesh::default();
    mesh.reserve_vertices(count * series.len() * 4);
    mesh.reserve_triangles(count * series.len() * 2);
    for column in &window.columns {
        let mut bottom = 0.0;
        for (series, tops) in series.iter().zip(tops) {
            let top = window.peak(tops, column).max(bottom);
            if top > bottom {
                let rect = Rect::from_min_max(
                    Pos2::new(column.left, y(top)),
                    Pos2::new(column.right, y(bottom)),
                );
                mesh.add_colored_rect(rect, series.color);
            }
            bottom = top;
        }
    }
    painter.add(Shape::mesh(mesh));
}

fn guide(painter: &Painter, chart: Rect, y: f32, label: &str) {
    let label =
        painter.layout_no_wrap(label.into(), theme::font(GUIDE_TEXT), theme::TEXT_SECONDARY);
    let label_top = y - label.size().y / 2.0;
    if label_top < chart.top() {
        return;
    }
    let label_left = chart.right() - GUIDE_LABEL_RIGHT - label.size().x;
    let y = y.floor() + 0.5;
    painter.hline(chart.left()..=label_left - GUIDE_LABEL_GAP, y, theme::line(palette::GUIDE));
    painter.galley(Pos2::new(label_left, label_top), label, Color32::WHITE);
}

fn paint_tags(painter: &Painter, chart: Rect, x: f32, tags: Vec<(f32, String, Color32)>) {
    let tags: Vec<(f32, Arc<Galley>, Color32)> = tags
        .into_iter()
        .map(|(anchor, text, color)| {
            (anchor, painter.layout_no_wrap(text, theme::font(theme::SIZE_XS), color), color)
        })
        .collect();
    let size = |galley: &Galley| galley.size() + TAG_PADDING * 2.0;
    let widest = tags.iter().map(|(_, galley, _)| size(galley).x).fold(0.0, f32::max);
    let left_fits = x - TAG_GAP - widest >= chart.left();
    let right_fits = x + 1.0 + TAG_GAP + widest <= chart.right();
    let mut sides: [Vec<(f32, Arc<Galley>, Color32)>; 2] = [Vec::new(), Vec::new()];
    for (index, (anchor, galley, color)) in tags.into_iter().enumerate() {
        let right = match (left_fits, right_fits) {
            (true, true) => index % 2 == 1,
            (left, _) => !left,
        };
        let top = anchor - size(&galley).y / 2.0;
        sides[usize::from(right)].push((top, galley, color));
    }
    for (side, mut tags) in sides.into_iter().enumerate() {
        tags.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut floor = f32::NEG_INFINITY;
        for (top, galley, _) in &mut tags {
            *top = top.max(floor);
            floor = *top + size(galley).y + TAG_SPACING;
        }
        let mut ceiling = chart.bottom() - TAG_EDGE;
        for (top, galley, _) in tags.iter_mut().rev() {
            *top = top.min(ceiling - size(galley).y);
            ceiling = *top - TAG_SPACING;
        }
        let mut floor = chart.top() + TAG_EDGE;
        for (top, galley, _) in &mut tags {
            *top = top.max(floor);
            floor = *top + size(galley).y + TAG_SPACING;
        }
        for (top, galley, color) in tags {
            let size = size(&galley);
            let left = if side == 1 { x + 1.0 + TAG_GAP } else { x - TAG_GAP - size.x };
            let rect = Rect::from_min_size(Pos2::new(left, top), size);
            painter.rect_filled(rect, theme::RADIUS_SM, palette::TAG);
            painter.galley(rect.min + TAG_PADDING, galley, color);
        }
    }
}

fn span_total(
    record: &FrameRecord,
    target: &str,
    color: &mut Option<Color32>,
    parents: &mut Vec<(bool, SpanKind)>,
) -> f64 {
    let mut total = 0.0;
    for cpu in [&record.main, &record.render].into_iter().flatten() {
        parents.clear();
        for span in cpu.spans() {
            parents.truncate(usize::from(span.depth));
            let seconds = span.duration().as_secs_f64();
            let parent = parents.last().copied();
            let target = !span.is_wait() && span.name() == target;
            let inside = parent.is_some_and(|(inside, _)| inside) || target;
            if let SpanKind::Work(category) = span.kind
                && inside
            {
                if target {
                    color.get_or_insert_with(|| palette::category(category));
                }
                total += seconds;
            }
            if let Some((true, SpanKind::Work(_))) = parent {
                total -= seconds;
            }
            parents.push((inside, span.kind));
        }
    }
    total.max(0.0)
}

fn cpu_totals(record: &FrameRecord, parents: &mut Vec<SpanKind>) -> [f64; Category::ALL.len()] {
    let mut totals = [0.0; Category::ALL.len()];
    for cpu in [&record.main, &record.render].into_iter().flatten() {
        parents.clear();
        for span in cpu.spans() {
            parents.truncate(usize::from(span.depth));
            let seconds = span.duration().as_secs_f64();
            if let SpanKind::Work(category) = span.kind {
                totals[category as usize] += seconds;
            }
            if let Some(&SpanKind::Work(category)) = parents.last() {
                totals[category as usize] -= seconds;
            }
            parents.push(span.kind);
        }
    }
    for total in &mut totals {
        *total = total.max(0.0);
    }
    totals
}

fn gpu_totals(record: &FrameRecord) -> ([f64; 7], PassStats) {
    let mut totals = [0.0; 7];
    let mut stats = PassStats::default();
    if let GpuFrame::Measured(times) = &record.gpu {
        for pass in &times.passes {
            if let Some(category) = pass.category() {
                totals[category as usize] += pass.duration.as_secs_f64();
                stats += pass.entry.stats;
            }
        }
    }
    (totals, stats)
}

fn memory_totals(record: &FrameRecord) -> (f64, f64) {
    let vram = record.vram;
    let gpu = vram
        .os
        .map(|os| os.usage)
        .or(vram.allocator.map(|allocator| allocator.allocated))
        .unwrap_or(vram.estimated);
    (gpu as f64, record.ram.unwrap_or(0) as f64)
}

fn cpu_series(summaries: &VecDeque<FrameSummary>) -> Vec<Series> {
    Category::ALL
        .iter()
        .map(|&category| Series {
            color: palette::category(category),
            values: summaries.iter().map(|summary| summary.cpu[category as usize]).collect(),
            format: milliseconds,
        })
        .collect()
}

fn gpu_series(summaries: &VecDeque<FrameSummary>) -> Vec<Series> {
    GpuCategory::ALL
        .iter()
        .zip(GPU_LEGEND)
        .map(|(&category, (_, color))| Series {
            color,
            values: summaries.iter().map(|summary| summary.gpu[category as usize]).collect(),
            format: milliseconds,
        })
        .collect()
}

fn rendering_series(summaries: &VecDeque<FrameSummary>) -> Vec<Series> {
    let counters: [fn(&PassStats) -> u64; RENDERING_LEGEND.len()] = [
        |stats| u64::from(stats.batches),
        |stats| u64::from(stats.draw_calls),
        |stats| u64::from(stats.pipeline_switches),
        |stats| stats.triangles,
        |stats| stats.vertices,
    ];
    counters
        .into_iter()
        .zip(RENDERING_LEGEND)
        .map(|(counter, (_, color))| Series {
            color,
            values: summaries.iter().map(|summary| counter(&summary.rendering) as f64).collect(),
            format: count,
        })
        .collect()
}

fn normalized(values: &[f64]) -> Vec<f64> {
    let peak = values.iter().copied().fold(0.0, f64::max);
    if peak > 0.0 { values.iter().map(|value| value / peak).collect() } else { values.to_vec() }
}

fn memory_series(summaries: &VecDeque<FrameSummary>) -> Vec<Series> {
    vec![
        Series {
            color: MEMORY_LEGEND[0].1,
            values: summaries.iter().map(|summary| summary.gpu_memory).collect(),
            format: bytes,
        },
        Series {
            color: MEMORY_LEGEND[1].1,
            values: summaries.iter().map(|summary| summary.process_memory).collect(),
            format: bytes,
        },
    ]
}

fn milliseconds(seconds: f64) -> String {
    format!("{:.2}ms", seconds * 1000.0)
}

fn count(value: f64) -> String {
    let value = value.round();
    if value >= 1e6 {
        format!("{:.2}M", value / 1e6)
    } else if value >= 1e4 {
        format!("{:.1}K", value / 1e3)
    } else {
        format!("{value:.0}")
    }
}

fn bytes(value: f64) -> String {
    if value >= GIB { format!("{:.2}GB", value / GIB) } else { format!("{:.0}MB", value / MIB) }
}

#[cfg(test)]
mod tests {
    use profiler::{GpuEntry, GpuEntryKind, GpuPass, GpuTimes, History, Vram};

    use super::*;

    fn record(frame: u64, rendered: u64, gpu: GpuFrame, ram: u64) -> FrameRecord {
        FrameRecord {
            frame: RecordedFrame::new(frame),
            rendered: RenderFrame::new(rendered),
            frame_time: Some(Duration::from_millis(16)),
            input_delay: None,
            main: None,
            render: None,
            workers: Vec::new(),
            gpu,
            ram: Some(ram),
            vram: Vram { estimated: ram * 2, allocator: None, os: None },
        }
    }

    fn pass(name: &'static str, kind: GpuEntryKind, draw_calls: u32, millis: u64) -> GpuPass {
        let stats = PassStats { draw_calls, ..PassStats::default() };
        GpuPass {
            entry: GpuEntry { name, kind, depth: 0, stats },
            start: Duration::ZERO,
            duration: Duration::from_millis(millis),
        }
    }

    #[test]
    fn series_cache_updates_incrementally_across_gpu_arrival_and_clear() {
        let mut history = History::default();
        let mut cache = SeriesCache::default();

        history.push(record(1, 10, GpuFrame::Pending, 100));
        history.push(record(2, 11, GpuFrame::Pending, 200));
        cache.sync(history.records());
        assert_eq!(cache.frames.len(), 2);
        assert_eq!(cache.pending_gpu, 2);
        assert_eq!(cache.frames[0].gpu[GpuCategory::Opaque as usize], 0.0);

        let measured = GpuFrame::Measured(GpuTimes {
            span: Duration::from_millis(5),
            passes: vec![
                pass("ViewerLoop", GpuEntryKind::Group, 0, 5),
                pass("DrawOpaqueObjects", GpuEntryKind::Pass(GpuCategory::Opaque), 3, 4),
                pass("ToneMap", GpuEntryKind::Pass(GpuCategory::PostProcessing), 1, 1),
            ],
        });
        assert!(history.gpu_arrived(RenderFrame::new(10), measured));
        cache.sync(history.records());
        assert_eq!(cache.pending_gpu, 1);
        assert!((cache.frames[0].gpu[GpuCategory::Opaque as usize] - 0.004).abs() < 1e-9);
        assert!((cache.frames[0].gpu.iter().sum::<f64>() - 0.005).abs() < 1e-9);
        assert_eq!(cache.frames[0].rendering.draw_calls, 4);
        assert_eq!(cache.frames[1].process_memory, 200.0);

        history.clear();
        history.push(record(1, 20, GpuFrame::Unavailable, 500));
        cache.sync(history.records());
        assert_eq!(cache.frames.len(), 1);
        assert_eq!(cache.pending_gpu, 0);
        assert_eq!(cache.frames[0].rendered, RenderFrame::new(20));
        assert_eq!(cache.frames[0].process_memory, 500.0);
    }
}
