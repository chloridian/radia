use std::{collections::VecDeque, time::Instant};

use egui::{Frame, Panel, Pos2, Rect, Vec2};
use profiler::{FrameRecord, Profiler, RecordedFrame};

use super::{
    Details, FrameTarget, RULER_HEIGHT,
    graphs::Graphs,
    hierarchy::Hierarchy,
    summary::SummaryView,
    timeline::{self, Frames, Timeline},
    toolbar::{Control, State, Toolbar},
};
use crate::ui::{
    chrome::{self, TITLE_BAR_HEIGHT, WindowAction, WindowState},
    components::{Dropdown, Tooltip},
    theme,
};

const MIN_DETAILS_HEIGHT: f32 = RULER_HEIGHT + timeline::MIN_LANES_HEIGHT;
const MIN_GRAPHS_HEIGHT: f32 = 60.0;

#[derive(Default)]
pub struct View {
    selected: Option<FrameRecord>,
    shown: Option<RecordedFrame>,
    details: Details,
    toolbar: Toolbar,
    graphs: Graphs,
    timeline: Timeline,
    hierarchy: Hierarchy,
    summary: SummaryView,
    menu: Dropdown,
    styled: bool,
}

impl View {
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        profiler: &mut Profiler,
        window: WindowState,
        now: Instant,
        target: FrameTarget,
    ) -> Option<WindowAction> {
        if !self.styled {
            theme::apply(ui.ctx());
            self.styled = true;
        }
        let screen = ui.ctx().content_rect();
        let history = profiler.history();
        let records = history.records();
        if let Some(selected) = &mut self.selected
            && let Some(live) = history.get(selected.frame)
            && selected.gpu != live.gpu
        {
            selected.gpu = live.gpu.clone();
        }
        let newest = records.back().map(|record| record.frame);
        let shown = self.selected.as_ref().map(|record| record.frame).or(newest);
        if shown != self.shown {
            self.timeline.clear_selection();
            self.hierarchy.clear_selection();
            self.shown = shown;
        }
        let (previous, next) = neighbors(records, shown);
        let mut action = None;
        let title = Rect::from_min_size(screen.min, Vec2::new(screen.width(), TITLE_BAR_HEIGHT));
        let state = State {
            recording: profiler.recording(),
            following: self.selected.is_none(),
            has_previous: previous.is_some(),
            has_next: next.is_some(),
            shown,
            newest,
            window,
        };
        let control = self.toolbar.show(ui, title, state, &mut action);
        let available = screen.bottom() - title.bottom();
        let min_details = MIN_DETAILS_HEIGHT + Tooltip::clearance(ui.ctx());
        let most = (available - MIN_GRAPHS_HEIGHT).max(min_details);
        let leftover = (available - Graphs::content_height()).clamp(min_details, most);
        let pinned = self.selected.as_ref();
        let record = |frame: Option<RecordedFrame>| {
            let frame = frame?;
            history.get(frame).or_else(|| pinned.filter(|record| record.frame == frame))
        };
        let widgets = &mut ui.visuals_mut().widgets;
        let highlights = (widgets.hovered.fg_stroke, widgets.active.fg_stroke);
        let resting = widgets.noninteractive.bg_stroke;
        (widgets.hovered.fg_stroke, widgets.active.fg_stroke) = (resting, resting);
        let details = Panel::bottom("profiler details")
            .resizable(true)
            .default_size(leftover)
            .size_range(leftover..=most)
            .frame(Frame::NONE)
            .show(ui, |ui| {
                let rect = ui.max_rect();
                ui.expand_to_include_rect(rect);
                match self.details {
                    Details::Timeline => {
                        let frames = record(shown).map(|current| {
                            let adjacent =
                                |frame: Option<RecordedFrame>, expected: RecordedFrame| {
                                    frame
                                        .filter(|&frame| frame == expected)
                                        .and_then(|frame| record(Some(frame)))
                                };
                            Frames {
                                previous: current
                                    .frame
                                    .previous()
                                    .and_then(|prev| adjacent(previous, prev)),
                                current,
                                next: current
                                    .frame
                                    .checked_next()
                                    .and_then(|after| adjacent(next, after)),
                            }
                        });
                        let frames = frames.as_ref();
                        self.timeline.show(ui, rect, frames, &mut self.menu, &mut self.details);
                    }
                    Details::Hierarchy => {
                        let record = record(shown);
                        self.hierarchy.show(ui, rect, record, &mut self.menu, &mut self.details);
                    }
                    Details::Summary => {
                        let revision = history.revision();
                        self.summary.show(
                            ui,
                            rect,
                            records,
                            revision,
                            now,
                            target,
                            &mut self.menu,
                            &mut self.details,
                        );
                    }
                }
            })
            .response
            .rect;
        let widgets = &mut ui.visuals_mut().widgets;
        (widgets.hovered.fg_stroke, widgets.active.fg_stroke) = highlights;
        let graphs = Rect::from_min_max(
            Pos2::new(screen.left(), title.bottom()),
            Pos2::new(screen.right(), details.top()),
        );
        let span = match self.details {
            Details::Timeline => self.timeline.selected_span(),
            Details::Hierarchy => self.hierarchy.selected_span(),
            Details::Summary => None,
        };
        if let Some(frame) = self.graphs.show(ui, graphs, records, shown, span) {
            self.selected = history.get(frame).cloned();
            ui.ctx().request_repaint();
        }
        if let Some(resize) = chrome::resize_handles(ui, screen, window.maximized) {
            action = Some(resize);
        }
        if let Some(control) = control {
            match control {
                Control::Record(recording) => profiler.set_recording(recording),
                Control::Previous => {
                    if let Some(frame) = previous {
                        self.selected = history.get(frame).cloned();
                    }
                }
                Control::Next => {
                    if let Some(frame) = next {
                        self.selected = history.get(frame).cloned();
                    }
                }
                Control::Current => {
                    self.selected = if self.selected.is_some() {
                        None
                    } else {
                        newest.and_then(|frame| history.get(frame).cloned())
                    };
                }
                Control::Clear => {
                    profiler.clear();
                    self.selected = None;
                    self.summary.clear();
                }
            }
            ui.ctx().request_repaint();
        }
        action
    }
}

fn neighbors(
    records: &VecDeque<FrameRecord>,
    shown: Option<RecordedFrame>,
) -> (Option<RecordedFrame>, Option<RecordedFrame>) {
    let Some(shown) = shown else {
        return (None, None);
    };
    let index = records.partition_point(|record| record.frame < shown);
    let previous = index.checked_sub(1).and_then(|index| records.get(index));
    let next = records.range(index..).find(|record| record.frame > shown);
    (previous.map(|record| record.frame), next.map(|record| record.frame))
}
