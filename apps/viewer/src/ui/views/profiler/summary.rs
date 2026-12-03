use std::{
    cmp::Reverse,
    collections::VecDeque,
    time::{Duration, Instant},
};

use egui::{Align2, Color32, Painter, Pos2, Rect, StrokeKind, Vec2};
use profiler::{FrameRecord, GpuFrame, SpanKind, Summary, Vram};

use super::{Details, LABEL_WIDTH, RULER_HEIGHT, palette};
use crate::ui::{
    components::Dropdown,
    theme::{self, Weight},
};

const WINDOW: Duration = Duration::from_secs(2);
const REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const LIMIT_TOLERANCE: f64 = 0.05;
const GPU_BOUND_SHARE: f64 = 0.85;

const HEADER_HEIGHT: f32 = RULER_HEIGHT;
const OUTER_PADDING: f32 = 10.0;
const SECTION_GAP: f32 = 10.0;
const CARD_PADDING: f32 = 10.0;
const TITLE_HEIGHT: f32 = 24.0;
const ROW_HEIGHT: f32 = 20.0;
const SWATCH: f32 = 8.0;
const SWATCH_GAP: f32 = 8.0;
const TWO_COLUMN_MIN_WIDTH: f32 = 760.0;
const TIMING_COLUMNS: [(&str, f32); 5] =
    [("Mean", 66.0), ("p50", 66.0), ("p95", 66.0), ("p99", 66.0), ("Max", 66.0)];
const COST_COLUMNS: [(&str, f32); 2] = [("Avg", 70.0), ("Frame", 56.0)];
const KIB: f64 = 1024.0;
const MIB: f64 = 1024.0 * KIB;
const GIB: f64 = 1024.0 * MIB;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTarget {
    pub frame_limit: Option<Duration>,
    pub vsync: Option<Duration>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GpuAvailability {
    Available,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TopCost {
    name: &'static str,
    thread: &'static str,
    mean: Duration,
    wait: bool,
    color: Color32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PassCost {
    name: &'static str,
    mean: Duration,
    color: Color32,
}

struct Snapshot {
    refreshed_at: Instant,
    revision: u64,
    target: FrameTarget,
    summary: Summary,
    limiter: Option<&'static str>,
    gpu_availability: GpuAvailability,
    costs: Vec<TopCost>,
    passes: Vec<PassCost>,
    ram: Option<u64>,
    vram: Option<Vram>,
}

impl Snapshot {
    fn compute(
        records: &VecDeque<FrameRecord>,
        revision: u64,
        now: Instant,
        target: FrameTarget,
    ) -> Self {
        let start = window_start(records, WINDOW);
        let window = records.range(start..);
        let summary = Summary::of(window.clone());
        let limiter = probable_limiter(&summary, target);
        let gpu_availability = if summary.frames > 0
            && window.clone().all(|record| record.gpu == GpuFrame::Unavailable)
        {
            GpuAvailability::Unavailable
        } else {
            GpuAvailability::Available
        };
        let costs = top_level_costs(window.clone());
        let passes = gpu_pass_costs(&summary, window.clone());
        let ram = window.rev().find_map(|record| record.ram);
        let vram = records.back().map(|record| record.vram);
        Self {
            refreshed_at: now,
            revision,
            target,
            summary,
            limiter,
            gpu_availability,
            costs,
            passes,
            ram,
            vram,
        }
    }
}

#[derive(Default)]
pub struct SummaryView {
    snapshot: Option<Snapshot>,
    scroll: f32,
}

impl SummaryView {
    pub fn clear(&mut self) {
        self.snapshot = None;
        self.scroll = 0.0;
    }

    pub fn show(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        records: &VecDeque<FrameRecord>,
        revision: u64,
        now: Instant,
        target: FrameTarget,
        menu: &mut Dropdown,
        details: &mut Details,
    ) {
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, theme::BG_CANVAS);
        let header = Rect::from_min_size(rect.min, Vec2::new(rect.width(), HEADER_HEIGHT));
        painter.rect_filled(header, 0.0, theme::BG_PANEL);
        painter.hline(header.x_range(), header.bottom() - 0.5, theme::line(theme::BORDER_SUBTLE));
        painter.vline(
            header.left() + LABEL_WIDTH - 0.5,
            header.y_range(),
            theme::line(theme::BORDER_SUBTLE),
        );
        let body = Rect::from_min_max(Pos2::new(rect.left(), header.bottom()), rect.max);
        if ui.rect_contains_pointer(body) {
            self.scroll -= ui.input(|input| input.smooth_scroll_delta().y);
        }
        let scroll = &mut self.scroll;
        let snapshot = refresh_snapshot(&mut self.snapshot, ui, records, revision, now, target);
        paint_header_strip(&painter, header, snapshot);
        let content_height = layout_height(body.width(), snapshot);
        let overflow = (content_height - body.height()).max(0.0);
        *scroll = scroll.clamp(0.0, overflow);
        let painter = ui.painter_at(body);
        paint_body(&painter, body, *scroll, snapshot);
        super::details_menu(ui, header, menu, details);
    }
}

fn refresh_snapshot<'s>(
    slot: &'s mut Option<Snapshot>,
    ui: &egui::Ui,
    records: &VecDeque<FrameRecord>,
    revision: u64,
    now: Instant,
    target: FrameTarget,
) -> &'s Snapshot {
    let should_refresh = match slot {
        None => true,
        Some(snapshot) if records.is_empty() != (snapshot.summary.frames == 0) => true,
        Some(snapshot) => {
            now.saturating_duration_since(snapshot.refreshed_at) >= REFRESH_INTERVAL
                && snapshot.revision != revision
        }
    };
    if should_refresh {
        return slot.insert(Snapshot::compute(records, revision, now, target));
    }
    let snapshot = slot.get_or_insert_with(|| Snapshot::compute(records, revision, now, target));
    if snapshot.target != target {
        snapshot.target = target;
        snapshot.limiter = probable_limiter(&snapshot.summary, target);
    }
    if snapshot.revision != revision {
        let elapsed = now.saturating_duration_since(snapshot.refreshed_at);
        let remaining = REFRESH_INTERVAL.saturating_sub(elapsed);
        ui.ctx().request_repaint_after(remaining);
    }
    snapshot
}

fn paint_header_strip(painter: &Painter, header: Rect, snapshot: &Snapshot) {
    let strip = Rect::from_min_max(
        Pos2::new(header.left() + LABEL_WIDTH + OUTER_PADDING, header.top()),
        Pos2::new(header.right() - OUTER_PADDING, header.bottom()),
    );
    if !strip.is_positive() {
        return;
    }
    let painter = painter.with_clip_rect(strip.intersect(painter.clip_rect()));
    if snapshot.summary.frames == 0 {
        painter.text(
            Pos2::new(strip.left(), strip.center().y),
            Align2::LEFT_CENTER,
            "No recorded frames",
            theme::font(theme::SIZE_XS),
            theme::TEXT_TERTIARY,
        );
        return;
    }
    let left_text = match snapshot.summary.frame_time {
        Some(stats) if !stats.mean.is_zero() => {
            let fps = 1.0 / stats.mean.as_secs_f64();
            format!("Last 2 s · {} frames · {fps:.1} fps", snapshot.summary.frames)
        }
        _ => format!("Last 2 s · {} frames", snapshot.summary.frames),
    };
    painter.text(
        Pos2::new(strip.left(), strip.center().y),
        Align2::LEFT_CENTER,
        left_text,
        theme::font(theme::SIZE_XS),
        theme::TEXT_SECONDARY,
    );
    let limiter = snapshot.limiter.unwrap_or("-");
    painter.text(
        Pos2::new(strip.right(), strip.center().y),
        Align2::RIGHT_CENTER,
        format!("Limiter: {limiter}"),
        theme::weighted(theme::SIZE_XS, Weight::Medium),
        theme::TEXT_PRIMARY,
    );
}

fn layout_height(width: f32, snapshot: &Snapshot) -> f32 {
    let timings = timings_height();
    let issues = issues_height();
    let memory = memory_height();
    let costs = costs_height(snapshot.costs.len());
    let passes =
        if snapshot.passes.is_empty() { 0.0 } else { passes_height(snapshot.passes.len()) };
    let right_height = if passes > 0.0 { costs + SECTION_GAP + passes } else { costs };
    let left_height = timings + SECTION_GAP + issues + SECTION_GAP + memory;
    if width >= TWO_COLUMN_MIN_WIDTH {
        OUTER_PADDING * 2.0 + left_height.max(right_height)
    } else {
        OUTER_PADDING * 2.0 + left_height + SECTION_GAP + right_height
    }
}

fn paint_body(painter: &Painter, body: Rect, scroll: f32, snapshot: &Snapshot) {
    let inner_width = (body.width() - OUTER_PADDING * 2.0).max(0.0);
    if inner_width <= 0.0 {
        return;
    }
    let start_y = body.top() + OUTER_PADDING - scroll;
    if body.width() >= TWO_COLUMN_MIN_WIDTH {
        let left_width = ((inner_width - SECTION_GAP) * 0.56).floor();
        let right_width = (inner_width - SECTION_GAP - left_width).max(0.0);
        let left_x = body.left() + OUTER_PADDING;
        let right_x = left_x + left_width + SECTION_GAP;
        paint_left_column(painter, left_x, start_y, left_width, snapshot);
        paint_right_column(painter, right_x, start_y, right_width, snapshot);
    } else {
        let x = body.left() + OUTER_PADDING;
        let y = paint_left_column(painter, x, start_y, inner_width, snapshot);
        paint_right_column(painter, x, y + SECTION_GAP, inner_width, snapshot);
    }
}

fn paint_left_column(
    painter: &Painter,
    x: f32,
    mut y: f32,
    width: f32,
    snapshot: &Snapshot,
) -> f32 {
    let timings_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, timings_height()));
    paint_timings_card(painter, timings_rect, snapshot);
    y = timings_rect.bottom() + SECTION_GAP;

    let issues_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, issues_height()));
    paint_issues_card(painter, issues_rect, &snapshot.summary);
    y = issues_rect.bottom() + SECTION_GAP;

    let memory_rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, memory_height()));
    paint_memory_card(painter, memory_rect, snapshot.ram, snapshot.vram);
    memory_rect.bottom()
}

fn paint_right_column(painter: &Painter, x: f32, mut y: f32, width: f32, snapshot: &Snapshot) {
    let frame = snapshot.summary.frame_time.map(|stats| stats.mean);
    let costs_rect =
        Rect::from_min_size(Pos2::new(x, y), Vec2::new(width, costs_height(snapshot.costs.len())));
    paint_costs_card(painter, costs_rect, &snapshot.costs, frame);
    y = costs_rect.bottom() + SECTION_GAP;

    if !snapshot.passes.is_empty() {
        let passes_rect = Rect::from_min_size(
            Pos2::new(x, y),
            Vec2::new(width, passes_height(snapshot.passes.len())),
        );
        paint_passes_card(painter, passes_rect, &snapshot.passes, frame);
    }
}

fn timings_height() -> f32 {
    TITLE_HEIGHT + ROW_HEIGHT * 6.0 + CARD_PADDING
}

fn issues_height() -> f32 {
    TITLE_HEIGHT + ROW_HEIGHT * 4.0 + CARD_PADDING
}

fn memory_height() -> f32 {
    TITLE_HEIGHT + ROW_HEIGHT * 4.0 + CARD_PADDING
}

fn costs_height(count: usize) -> f32 {
    TITLE_HEIGHT + ROW_HEIGHT * count.max(1) as f32 + CARD_PADDING
}

fn passes_height(count: usize) -> f32 {
    TITLE_HEIGHT + ROW_HEIGHT * count.max(1) as f32 + CARD_PADDING
}

fn paint_card(painter: &Painter, rect: Rect, title: &str) -> Rect {
    painter.rect_filled(rect, theme::RADIUS_LG, theme::BG_PANEL);
    painter.rect_stroke(
        rect,
        theme::RADIUS_LG,
        theme::line(theme::BORDER_SUBTLE),
        StrokeKind::Inside,
    );
    let header = Rect::from_min_size(rect.min, Vec2::new(rect.width(), TITLE_HEIGHT));
    painter.hline(
        header.left() + 1.0..=header.right() - 1.0,
        header.bottom() - 0.5,
        theme::line(theme::BORDER_SUBTLE),
    );
    painter.text(
        Pos2::new(header.left() + CARD_PADDING, header.center().y),
        Align2::LEFT_CENTER,
        title,
        theme::weighted(theme::SIZE_SM, Weight::SemiBold),
        theme::TEXT_PRIMARY,
    );
    header
}

fn paint_timings_card(painter: &Painter, rect: Rect, snapshot: &Snapshot) {
    let header = paint_card(painter, rect, "Timings");
    let mut right = header.right() - CARD_PADDING;
    for (label, width) in TIMING_COLUMNS.iter().rev() {
        painter.text(
            Pos2::new(right, header.center().y),
            Align2::RIGHT_CENTER,
            *label,
            theme::weighted(theme::SIZE_XS, Weight::Medium),
            theme::TEXT_TERTIARY,
        );
        right -= width;
    }
    let rows = [
        ("Frame time", snapshot.summary.frame_time, false),
        ("Input delay", snapshot.summary.input_delay, false),
        ("Main thread", snapshot.summary.main, false),
        ("Render thread", snapshot.summary.render, false),
        ("GPU", snapshot.summary.gpu, snapshot.gpu_availability == GpuAvailability::Unavailable),
    ];
    let mut y = header.bottom() + CARD_PADDING * 0.5;
    for (label, stats, unavailable) in rows {
        let middle = y + ROW_HEIGHT * 0.5;
        painter.text(
            Pos2::new(rect.left() + CARD_PADDING, middle),
            Align2::LEFT_CENTER,
            label,
            theme::font(theme::SIZE_SM),
            theme::TEXT_SECONDARY,
        );
        if unavailable {
            painter.text(
                Pos2::new(rect.right() - CARD_PADDING, middle),
                Align2::RIGHT_CENTER,
                "Unavailable",
                theme::font(theme::SIZE_XS),
                theme::TEXT_TERTIARY,
            );
        } else {
            let values = match stats {
                Some(stats) => [
                    super::milliseconds(stats.mean.as_secs_f64()),
                    super::milliseconds(stats.p50.as_secs_f64()),
                    super::milliseconds(stats.p95.as_secs_f64()),
                    super::milliseconds(stats.p99.as_secs_f64()),
                    super::milliseconds(stats.max.as_secs_f64()),
                ],
                None => {
                    ["-".to_owned(), "-".to_owned(), "-".to_owned(), "-".to_owned(), "-".to_owned()]
                }
            };
            let mut right = rect.right() - CARD_PADDING;
            for (index, (value, (_, width))) in
                values.into_iter().zip(TIMING_COLUMNS).enumerate().rev()
            {
                let color = if index == 0 { theme::TEXT_PRIMARY } else { theme::TEXT_SECONDARY };
                painter.text(
                    Pos2::new(right, middle),
                    Align2::RIGHT_CENTER,
                    value,
                    theme::font(theme::SIZE_XS),
                    color,
                );
                right -= width;
            }
        }
        y += ROW_HEIGHT;
    }
    painter.hline(
        rect.left() + CARD_PADDING..=rect.right() - CARD_PADDING,
        y - 0.5,
        theme::line(theme::BORDER_SUBTLE),
    );
    let middle = y + ROW_HEIGHT * 0.5;
    painter.text(
        Pos2::new(rect.left() + CARD_PADDING, middle),
        Align2::LEFT_CENTER,
        "Probable limiter",
        theme::weighted(theme::SIZE_SM, Weight::Medium),
        theme::TEXT_SECONDARY,
    );
    painter.text(
        Pos2::new(rect.right() - CARD_PADDING, middle),
        Align2::RIGHT_CENTER,
        snapshot.limiter.unwrap_or("-"),
        theme::weighted(theme::SIZE_SM, Weight::SemiBold),
        theme::TEXT_PRIMARY,
    );
}

fn paint_issues_card(painter: &Painter, rect: Rect, summary: &Summary) {
    let header = paint_card(painter, rect, "Issues");
    let rows = [
        ("Spikes", summary.spikes as u64),
        ("Frames > 16.7 ms", summary.over_budget as u64),
        ("Missing GPU results", summary.gpu_missing as u64),
        ("Dropped timings", summary.dropped_timings),
    ];
    let mut y = header.bottom() + CARD_PADDING * 0.5;
    for (label, count) in rows {
        let middle = y + ROW_HEIGHT * 0.5;
        painter.text(
            Pos2::new(rect.left() + CARD_PADDING, middle),
            Align2::LEFT_CENTER,
            label,
            theme::font(theme::SIZE_SM),
            theme::TEXT_SECONDARY,
        );
        let color = if count > 0 { theme::DANGER } else { theme::TEXT_TERTIARY };
        painter.text(
            Pos2::new(rect.right() - CARD_PADDING, middle),
            Align2::RIGHT_CENTER,
            count.to_string(),
            theme::weighted(
                theme::SIZE_XS,
                if count > 0 { Weight::SemiBold } else { Weight::Regular },
            ),
            color,
        );
        y += ROW_HEIGHT;
    }
}

fn paint_memory_card(painter: &Painter, rect: Rect, ram: Option<u64>, vram: Option<Vram>) {
    let header = paint_card(painter, rect, "Memory");
    let ram_text = ram.map_or_else(|| "Unavailable".to_owned(), format_bytes);
    let (estimated, allocator, os) = match vram {
        Some(vram) => (
            format_bytes(vram.estimated),
            vram.allocator.map_or_else(
                || "Unavailable".to_owned(),
                |allocated| {
                    format!(
                        "{} / {}",
                        format_bytes(allocated.allocated),
                        format_bytes(allocated.reserved)
                    )
                },
            ),
            vram.os.map_or_else(
                || "Unavailable".to_owned(),
                |os| format!("{} / {}", format_bytes(os.usage), format_bytes(os.budget)),
            ),
        ),
        None => ("-".to_owned(), "-".to_owned(), "-".to_owned()),
    };
    let rows = [
        ("Process RAM", ram_text),
        ("VRAM (estimated)", estimated),
        ("VRAM (wgpu allocator)", allocator),
        ("VRAM (OS usage / budget)", os),
    ];
    let mut y = header.bottom() + CARD_PADDING * 0.5;
    for (label, value) in rows {
        let middle = y + ROW_HEIGHT * 0.5;
        painter.text(
            Pos2::new(rect.left() + CARD_PADDING, middle),
            Align2::LEFT_CENTER,
            label,
            theme::font(theme::SIZE_SM),
            theme::TEXT_SECONDARY,
        );
        let color = if value == "Unavailable" || value == "-" {
            theme::TEXT_TERTIARY
        } else {
            theme::TEXT_PRIMARY
        };
        painter.text(
            Pos2::new(rect.right() - CARD_PADDING, middle),
            Align2::RIGHT_CENTER,
            value,
            theme::font(theme::SIZE_XS),
            color,
        );
        y += ROW_HEIGHT;
    }
}

fn paint_costs_card(
    painter: &Painter,
    rect: Rect,
    costs: &[TopCost],
    frame_mean: Option<Duration>,
) {
    let header = paint_card(painter, rect, "Top-level costs");
    paint_cost_columns(painter, header);
    let mut y = header.bottom() + CARD_PADDING * 0.5;
    if costs.is_empty() {
        painter.text(
            Pos2::new(rect.left() + CARD_PADDING, y + ROW_HEIGHT * 0.5),
            Align2::LEFT_CENTER,
            "No CPU timings recorded",
            theme::font(theme::SIZE_XS),
            theme::TEXT_TERTIARY,
        );
        return;
    }
    let columns_width: f32 = COST_COLUMNS.iter().map(|(_, width)| *width).sum();
    let label_right = (rect.right() - CARD_PADDING - columns_width - CARD_PADDING).max(rect.left());
    for cost in costs {
        let middle = y + ROW_HEIGHT * 0.5;
        let swatch = Rect::from_min_size(
            Pos2::new(rect.left() + CARD_PADDING, middle - SWATCH * 0.5),
            Vec2::splat(SWATCH),
        );
        painter.rect_filled(swatch, theme::RADIUS_SM, cost.color);
        let label_left = swatch.right() + SWATCH_GAP;
        let clip = Rect::from_min_max(
            Pos2::new(label_left, y),
            Pos2::new(label_right.max(label_left), y + ROW_HEIGHT),
        )
        .intersect(painter.clip_rect());
        if clip.is_positive() {
            let name_color = if cost.wait { theme::TEXT_TERTIARY } else { theme::TEXT_PRIMARY };
            let name = painter.layout_no_wrap(
                cost.name.to_owned(),
                theme::weighted(theme::SIZE_SM, Weight::Medium),
                name_color,
            );
            let thread = painter.layout_no_wrap(
                format!("  {}", cost.thread),
                theme::font(theme::SIZE_XS),
                theme::TEXT_TERTIARY,
            );
            let clipped = painter.with_clip_rect(clip);
            let name_x = label_left;
            let thread_x = name_x + name.size().x;
            clipped.galley(
                Pos2::new(name_x, (middle - name.size().y * 0.5).round()),
                name,
                name_color,
            );
            clipped.galley(
                Pos2::new(thread_x, (middle - thread.size().y * 0.5).round()),
                thread,
                theme::TEXT_TERTIARY,
            );
        }
        paint_cost_values(painter, rect, middle, cost.mean, frame_mean, cost.wait);
        y += ROW_HEIGHT;
    }
}

fn paint_passes_card(
    painter: &Painter,
    rect: Rect,
    passes: &[PassCost],
    frame_mean: Option<Duration>,
) {
    let header = paint_card(painter, rect, "GPU passes");
    paint_cost_columns(painter, header);
    let mut y = header.bottom() + CARD_PADDING * 0.5;
    let columns_width: f32 = COST_COLUMNS.iter().map(|(_, width)| *width).sum();
    let label_right = (rect.right() - CARD_PADDING - columns_width - CARD_PADDING).max(rect.left());
    for pass in passes {
        let middle = y + ROW_HEIGHT * 0.5;
        let swatch = Rect::from_min_size(
            Pos2::new(rect.left() + CARD_PADDING, middle - SWATCH * 0.5),
            Vec2::splat(SWATCH),
        );
        painter.rect_filled(swatch, theme::RADIUS_SM, pass.color);
        let label_left = swatch.right() + SWATCH_GAP;
        let clip = Rect::from_min_max(
            Pos2::new(label_left, y),
            Pos2::new(label_right.max(label_left), y + ROW_HEIGHT),
        )
        .intersect(painter.clip_rect());
        if clip.is_positive() {
            painter.with_clip_rect(clip).text(
                Pos2::new(label_left, middle),
                Align2::LEFT_CENTER,
                pass.name,
                theme::weighted(theme::SIZE_SM, Weight::Medium),
                theme::TEXT_PRIMARY,
            );
        }
        paint_cost_values(painter, rect, middle, pass.mean, frame_mean, false);
        y += ROW_HEIGHT;
    }
}

fn paint_cost_columns(painter: &Painter, header: Rect) {
    let mut right = header.right() - CARD_PADDING;
    for (label, width) in COST_COLUMNS.iter().rev() {
        painter.text(
            Pos2::new(right, header.center().y),
            Align2::RIGHT_CENTER,
            *label,
            theme::weighted(theme::SIZE_XS, Weight::Medium),
            theme::TEXT_TERTIARY,
        );
        right -= width;
    }
}

fn paint_cost_values(
    painter: &Painter,
    rect: Rect,
    middle: f32,
    mean: Duration,
    frame_mean: Option<Duration>,
    muted: bool,
) {
    let values = [super::milliseconds(mean.as_secs_f64()), share_percent(mean, frame_mean)];
    let mut right = rect.right() - CARD_PADDING;
    for (index, (value, (_, width))) in values.into_iter().zip(COST_COLUMNS).enumerate().rev() {
        let color = if muted {
            theme::TEXT_TERTIARY
        } else if index == 0 {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        };
        painter.text(
            Pos2::new(right, middle),
            Align2::RIGHT_CENTER,
            value,
            theme::font(theme::SIZE_XS),
            color,
        );
        right -= width;
    }
}

fn window_start(records: &VecDeque<FrameRecord>, window: Duration) -> usize {
    if records.is_empty() {
        return 0;
    }
    let mut start = records.len();
    let mut elapsed = Duration::ZERO;
    for (index, record) in records.iter().enumerate().rev() {
        let step = record
            .frame_time
            .or_else(|| {
                record.range().map(|(begin, end)| Duration::from_nanos(end.saturating_sub(begin)))
            })
            .unwrap_or(Duration::ZERO);
        if start < records.len() && elapsed.saturating_add(step) > window {
            break;
        }
        elapsed = elapsed.saturating_add(step);
        start = index;
        if elapsed >= window {
            break;
        }
    }
    start
}

fn probable_limiter(summary: &Summary, target: FrameTarget) -> Option<&'static str> {
    let frame = summary.frame_time?.mean.as_secs_f64();
    if frame <= 0.0 {
        return None;
    }
    if target.frame_limit.is_some_and(|period| within_tolerance(frame, period)) {
        return Some("Frame limit");
    }
    if target.vsync.is_some_and(|period| within_tolerance(frame, period)) {
        return Some("VSync");
    }
    if summary.gpu.is_some_and(|gpu| gpu.mean.as_secs_f64() >= frame * GPU_BOUND_SHARE) {
        return Some("GPU");
    }
    match (summary.main, summary.render) {
        (Some(main), Some(render)) => {
            if main.mean >= render.mean {
                Some("Main thread")
            } else {
                Some("Render thread")
            }
        }
        (Some(_), None) => Some("Main thread"),
        (None, Some(_)) => Some("Render thread"),
        (None, None) => None,
    }
}

fn within_tolerance(frame_seconds: f64, period: Duration) -> bool {
    let period = period.as_secs_f64();
    period > 0.0 && (frame_seconds - period).abs() <= period * LIMIT_TOLERANCE
}

fn top_level_costs<'r>(records: impl IntoIterator<Item = &'r FrameRecord>) -> Vec<TopCost> {
    let mut entries: Vec<(&'static str, &'static str, bool, Color32, Duration)> = Vec::new();
    let mut main_frames: u32 = 0;
    let mut render_frames: u32 = 0;
    for record in records {
        for (thread, cpu, frames) in [
            ("Main", &record.main, &mut main_frames),
            ("Render", &record.render, &mut render_frames),
        ] {
            let Some(cpu) = cpu else {
                continue;
            };
            *frames = frames.saturating_add(1);
            for span in cpu.spans() {
                if span.depth != 0 {
                    continue;
                }
                let wait = span.is_wait();
                let color = match span.kind {
                    SpanKind::Work(category) => palette::category(category),
                    SpanKind::Wait => palette::WAITING,
                };
                match entries.iter_mut().find(|(name, slot, is_wait, ..)| {
                    *name == span.name() && *slot == thread && *is_wait == wait
                }) {
                    Some((_, _, _, _, total)) => *total += span.duration(),
                    None => entries.push((span.name(), thread, wait, color, span.duration())),
                }
            }
        }
    }
    let mut costs: Vec<TopCost> = entries
        .into_iter()
        .map(|(name, thread, wait, color, total)| {
            let frames = if thread == "Main" { main_frames } else { render_frames }.max(1);
            TopCost { name, thread, mean: total / frames, wait, color }
        })
        .collect();
    costs.sort_by_key(|cost| (cost.wait, Reverse(cost.mean), cost.name, cost.thread));
    costs
}

fn gpu_pass_costs<'r>(
    summary: &Summary,
    records: impl IntoIterator<Item = &'r FrameRecord>,
) -> Vec<PassCost> {
    let mut colors: Vec<(&'static str, Color32)> = Vec::new();
    for record in records {
        if let GpuFrame::Measured(times) = &record.gpu {
            for pass in &times.passes {
                if let Some(category) = pass.category()
                    && !colors.iter().any(|(name, _)| *name == pass.entry.name)
                {
                    colors.push((pass.entry.name, palette::gpu_category(category)));
                }
            }
        }
    }
    let mut passes: Vec<PassCost> = summary
        .passes
        .iter()
        .map(|pass| {
            let color = colors
                .iter()
                .find(|(name, _)| *name == pass.name)
                .map_or(palette::GPU_OTHERS, |&(_, color)| color);
            PassCost { name: pass.name, mean: pass.mean, color }
        })
        .collect();
    passes.sort_by_key(|pass| (Reverse(pass.mean), pass.name));
    passes
}

fn share_percent(part: Duration, frame: Option<Duration>) -> String {
    let Some(frame) = frame.filter(|frame| !frame.is_zero()) else {
        return "-".to_owned();
    };
    format!("{:.1}%", part.as_secs_f64() / frame.as_secs_f64() * 100.0)
}

fn format_bytes(bytes: u64) -> String {
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.2} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use std::thread;

    use profiler::{CpuFrame, RecordedFrame, RenderFrame, Stats};

    use super::*;

    fn stats(millis: u64) -> Stats {
        let value = Duration::from_millis(millis);
        Stats { mean: value, p50: value, p95: value, p99: value, max: value }
    }

    fn record(frame: u64, frame_time: Option<Duration>) -> FrameRecord {
        FrameRecord {
            frame: RecordedFrame::new(frame),
            rendered: RenderFrame::new(frame),
            frame_time,
            input_delay: None,
            main: None,
            render: None,
            workers: Vec::new(),
            gpu: GpuFrame::Pending,
            ram: None,
            vram: Vram::default(),
        }
    }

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
    fn window_selects_newest_two_seconds_in_order() {
        let empty = VecDeque::new();
        assert_eq!(window_start(&empty, WINDOW), 0);

        let mut records = VecDeque::new();
        for frame in 1..=300 {
            records.push_back(record(frame, Some(Duration::from_millis(10))));
        }
        let start = window_start(&records, WINDOW);
        assert_eq!(start, 100);
        assert_eq!(records.range(start..).count(), 200);
        assert_eq!(records[start].frame, RecordedFrame::new(101));

        let mut single_slow = VecDeque::new();
        single_slow.push_back(record(1, Some(Duration::from_secs(5))));
        assert_eq!(window_start(&single_slow, WINDOW), 0);
    }

    #[test]
    fn probable_limiter_prioritizes_pacing_gpu_then_slower_cpu_thread() {
        let base = Summary {
            frames: 10,
            frame_time: Some(stats(16)),
            main: Some(stats(6)),
            render: Some(stats(9)),
            gpu: Some(stats(10)),
            ..Summary::default()
        };
        assert_eq!(
            probable_limiter(
                &base,
                FrameTarget {
                    frame_limit: Some(Duration::from_micros(16_667)),
                    vsync: Some(Duration::from_micros(16_667)),
                },
            ),
            Some("Frame limit")
        );
        assert_eq!(
            probable_limiter(
                &base,
                FrameTarget { frame_limit: None, vsync: Some(Duration::from_micros(16_667)) },
            ),
            Some("VSync")
        );
        let gpu_bound = Summary {
            frame_time: Some(stats(20)),
            gpu: Some(stats(17)),
            main: Some(stats(10)),
            render: Some(stats(5)),
            ..base.clone()
        };
        assert_eq!(probable_limiter(&gpu_bound, FrameTarget::default()), Some("GPU"));
        assert_eq!(probable_limiter(&base, FrameTarget::default()), Some("Render thread"));
        let main_bound = Summary { main: Some(stats(11)), ..base };
        assert_eq!(probable_limiter(&main_bound, FrameTarget::default()), Some("Main thread"));
    }

    #[test]
    fn top_level_costs_sort_waiting_last_and_order_work_by_average() {
        let now = Instant::now();
        let main = cpu_frame(|| {
            profiler::span!("WaitForFrameLimit", now, now + Duration::from_millis(12));
            {
                profiler::scope!("ViewerLoop", rendering);
            }
        });
        let render = cpu_frame(|| {
            profiler::span!("WaitForGpu", now, now + Duration::from_millis(5));
            {
                profiler::scope!("RenderLoop", rendering);
            }
        });
        let mut frame = record(1, Some(Duration::from_millis(16)));
        frame.main = Some(main);
        frame.render = Some(render);
        let costs = top_level_costs([&frame]);
        assert_eq!(costs.len(), 4);
        assert!(!costs[0].wait);
        assert!(!costs[1].wait);
        assert!(costs[2].wait);
        assert!(costs[3].wait);
        assert!(costs[2].mean >= costs[3].mean);
    }
}
