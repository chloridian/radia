use std::{collections::HashSet, time::Duration};

use egui::{Align2, Id, Pos2, Rect, Sense, TextFormat, Vec2, text::LayoutJob};
use profiler::{CpuFrame, FrameRecord, Node, hierarchy};

use super::{DROPDOWN_INSET, Details, LABEL_WIDTH, RULER_HEIGHT};
use crate::ui::{
    components::Dropdown,
    icons::{self, Icon},
    theme::{self, Weight},
};

const HEADER_HEIGHT: f32 = RULER_HEIGHT;
const PADDING: f32 = 8.0;
const ROW: f32 = 22.0;
const INDENT: f32 = 16.0;
const INDENT_BASE: f32 = 1.0;
const CHEVRON: f32 = 12.0;
const CHEVRON_GAP: f32 = 6.0;
const THREAD_WIDTH: f32 = 140.0;
const COLUMNS: [(&str, f32); 5] =
    [("Total", 70.0), ("Self", 70.0), ("Total ms", 70.0), ("Self ms", 70.0), ("Calls", 48.0)];
const THREADS: [(Thread, &str); 2] =
    [(Thread::Main, "Main Thread"), (Thread::Render, "Render Thread")];

type Path = Vec<(&'static str, bool)>;

#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
enum Thread {
    #[default]
    Main,
    Render,
}

impl Thread {
    fn rows(self, record: &FrameRecord) -> Option<(Vec<Node>, Duration)> {
        let cpu: &CpuFrame = match self {
            Self::Main => record.main.as_ref()?,
            Self::Render => record.render.as_ref()?,
        };
        let top: Duration =
            cpu.spans().iter().filter(|span| span.depth == 0).map(|span| span.duration()).sum();
        Some((hierarchy(cpu.spans()), record.frame_time.unwrap_or(top).max(top)))
    }
}

#[derive(Default)]
pub struct Hierarchy {
    thread: Thread,
    thread_menu: Dropdown,
    collapsed: HashSet<(Thread, Path)>,
    selected: Option<Path>,
    scroll: f32,
}

impl Hierarchy {
    pub fn selected_span(&self) -> Option<&'static str> {
        self.selected.as_ref().and_then(|path| path.last().map(|&(name, _)| name))
    }

    pub fn clear_selection(&mut self) {
        self.selected = None;
    }

    pub fn show(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        record: Option<&FrameRecord>,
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
        painter.vline(
            header.left() + LABEL_WIDTH + THREAD_WIDTH - 0.5,
            header.y_range(),
            theme::line(theme::BORDER_SUBTLE),
        );
        let mut right = header.right() - PADDING;
        for (name, width) in COLUMNS.iter().rev() {
            let color = if *name == "Total" { theme::TEXT_SECONDARY } else { theme::TEXT_TERTIARY };
            right -= width;
            painter.text(
                Pos2::new(right, header.center().y),
                Align2::LEFT_CENTER,
                *name,
                theme::weighted(theme::SIZE_XS, Weight::Medium),
                color,
            );
        }
        let body = Rect::from_min_max(Pos2::new(rect.left(), header.bottom()), rect.max);
        let (rows, frame) = record.and_then(|record| self.thread.rows(record)).unwrap_or_default();
        let visible = self.visible(&rows);
        if ui.rect_contains_pointer(body) {
            self.scroll -= ui.input(|input| input.smooth_scroll_delta().y);
        }
        let overflow = (visible.len() as f32 * ROW - body.height()).max(0.0);
        self.scroll = self.scroll.clamp(0.0, overflow);
        if ui.interact(body, Id::unique("profiler hierarchy"), Sense::click()).clicked() {
            self.selected = None;
        }
        let painter = ui.painter_at(body);
        let first = (self.scroll / ROW).floor() as usize;
        let count = (body.height() / ROW).ceil() as usize + 1;
        let columns_width: f32 = COLUMNS.iter().map(|(_, width)| *width).sum();
        let values_left = (body.right() - PADDING - columns_width - PADDING).max(body.left());
        for (index, (node, path, leaf)) in visible.iter().enumerate().skip(first).take(count) {
            let top = body.top() + index as f32 * ROW - self.scroll;
            let row =
                Rect::from_min_size(Pos2::new(body.left(), top), Vec2::new(body.width(), ROW));
            let clicked = ui.interact(
                row.intersect(body),
                Id::unique(("profiler row", path)),
                Sense::click(),
            );
            if self.selected.as_ref() == Some(path) {
                painter.rect_filled(row, 0.0, theme::BG_HOVER);
            }
            let indent =
                row.left() + PADDING + INDENT_BASE + INDENT * f32::from(node.depth) + CHEVRON_GAP;
            let chevron = Rect::from_min_size(
                Pos2::new(indent, row.center().y - CHEVRON / 2.0),
                Vec2::splat(CHEVRON),
            );
            if !leaf {
                let icon = if self.collapsed.contains(&(self.thread, path.clone())) {
                    Icon::ChevronRight
                } else {
                    Icon::ChevronDown
                };
                icons::paint(&painter, chevron.center(), CHEVRON, icon, theme::TEXT_TERTIARY);
            }
            let label_left = chevron.right() + CHEVRON_GAP;
            let label_clip = Rect::from_min_max(
                Pos2::new(label_left, row.top()),
                Pos2::new(values_left.max(label_left), row.bottom()),
            )
            .intersect(body);
            if label_clip.is_positive() {
                let galley = painter.layout_job(row_label(node));
                let y = (row.center().y - galley.size().y / 2.0).round();
                painter.with_clip_rect(label_clip).galley(
                    Pos2::new(label_left, y),
                    galley,
                    theme::TEXT_PRIMARY,
                );
            }
            let values = [
                percent(node.total, frame),
                percent(node.own, frame),
                super::milliseconds(node.total.as_secs_f64()),
                super::milliseconds(node.own.as_secs_f64()),
                node.calls.to_string(),
            ];
            let mut right = row.right() - PADDING;
            for (index, (value, (_, width))) in values.into_iter().zip(COLUMNS).enumerate().rev() {
                let color = if index == 4 { theme::TEXT_TERTIARY } else { theme::TEXT_PRIMARY };
                right -= width;
                painter.text(
                    Pos2::new(right, row.center().y),
                    Align2::LEFT_CENTER,
                    value,
                    theme::font(theme::SIZE_XS),
                    color,
                );
            }
            if clicked.clicked() {
                let on_chevron = clicked
                    .interact_pointer_pos()
                    .is_some_and(|pointer| pointer.x < chevron.right() + CHEVRON_GAP);
                let key = (self.thread, path.clone());
                if !leaf && (on_chevron || clicked.double_clicked()) && !self.collapsed.remove(&key)
                {
                    self.collapsed.insert(key);
                }
                self.selected = Some(path.clone());
            }
        }
        super::details_menu(ui, header, menu, details);
        self.thread_menu(ui, header);
    }

    fn thread_menu(&mut self, ui: &egui::Ui, header: Rect) {
        let left = header.left() + LABEL_WIDTH;
        let anchor = Rect::from_min_size(
            Pos2::new(left - 1.0, header.top()),
            Vec2::new(THREAD_WIDTH + 1.0, RULER_HEIGHT),
        );
        let slot = Rect::from_min_max(
            Pos2::new(left + DROPDOWN_INSET, header.top() + 1.0),
            Pos2::new(left + THREAD_WIDTH - DROPDOWN_INSET, header.bottom() - 1.0),
        );
        let previous = self.thread;
        let id = Id::unique("profiler hierarchy thread");
        self.thread_menu.show(ui, id, slot, anchor, &mut self.thread, &THREADS, &[]);
        if self.thread != previous {
            self.selected = None;
            self.scroll = 0.0;
        }
    }

    fn visible<'n>(&self, rows: &'n [Node]) -> Vec<(&'n Node, Path, bool)> {
        let mut visible = Vec::new();
        let mut path: Path = Vec::new();
        let mut hidden_below: Option<u8> = None;
        for (index, node) in rows.iter().enumerate() {
            path.truncate(usize::from(node.depth));
            path.push((node.name, node.wait));
            if hidden_below.is_some_and(|depth| node.depth > depth) {
                continue;
            }
            hidden_below = None;
            let leaf = rows.get(index + 1).is_none_or(|next| next.depth <= node.depth);
            if self.collapsed.contains(&(self.thread, path.clone())) {
                hidden_below = Some(node.depth);
            }
            visible.push((node, path.clone(), leaf));
        }
        visible
    }
}

fn row_label(node: &Node) -> LayoutJob {
    let mut job = LayoutJob::default();
    job.wrap.max_width = f32::INFINITY;
    let color = if node.wait { theme::TEXT_SECONDARY } else { theme::TEXT_PRIMARY };
    job.append(
        node.name,
        0.0,
        TextFormat::simple(theme::weighted(theme::SIZE_SM, Weight::Medium), color),
    );
    job
}

fn percent(part: Duration, frame: Duration) -> String {
    if frame.is_zero() {
        return "-".to_owned();
    }
    format!("{:.1}%", part.as_secs_f64() / frame.as_secs_f64() * 100.0)
}
