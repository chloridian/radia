use egui::{Color32, Id, Painter, Pos2, Rect, Vec2};
use profiler::RecordedFrame;

use crate::ui::{
    chrome::{self, WindowAction, WindowState},
    components::{
        CONTROL_HEIGHT, ghost_button, ghost_size, icon_button, icon_toggle, record_toggle,
    },
    icons::Icon,
    theme,
};

const GAP: f32 = 8.0;
const PADDING: f32 = 8.0;
const COUNTER_PADDING: f32 = 8.0;
const COUNTER_GAP: f32 = 6.0;
const DIVIDER_HEIGHT: f32 = 16.0;

pub enum Control {
    Record(bool),
    Previous,
    Next,
    Current,
    Clear,
}

pub struct State {
    pub recording: bool,
    pub following: bool,
    pub has_previous: bool,
    pub has_next: bool,
    pub shown: Option<RecordedFrame>,
    pub newest: Option<RecordedFrame>,
    pub window: WindowState,
}

#[derive(Default)]
pub struct Toolbar;

impl Toolbar {
    pub fn show(
        &mut self,
        ui: &egui::Ui,
        rect: Rect,
        state: State,
        action: &mut Option<WindowAction>,
    ) -> Option<Control> {
        let id = Id::unique("profiler toolbar");
        chrome::title_bar(ui, rect, state.window, action);
        let painter = ui.painter_at(rect);
        let label = painter.layout_no_wrap(
            "Frame:".into(),
            theme::font(theme::SIZE_SM),
            theme::TEXT_TERTIARY,
        );
        let value = match (state.shown, state.newest) {
            (Some(shown), Some(newest)) => format!("{shown} / {newest}"),
            _ => "- / -".to_owned(),
        };
        let value = painter.layout_no_wrap(value, theme::font(theme::SIZE_SM), theme::TEXT_PRIMARY);
        let counter_width = COUNTER_PADDING * 2.0 + label.size().x + COUNTER_GAP + value.size().x;
        let clear_width = ghost_size(&painter, "Clear").x;
        let fixed = counter_width - value.size().x;
        let group = CONTROL_HEIGHT * 4.0 + 1.0 + fixed + 1.0 + clear_width + GAP * 7.0;
        let mut x = (rect.center().x - group / 2.0).max(rect.left() + PADDING);
        let middle = rect.center().y;
        let slot = |x: f32, width: f32| {
            Rect::from_center_size(
                Pos2::new(x + width / 2.0, middle),
                Vec2::new(width, CONTROL_HEIGHT),
            )
        };
        let mut control = None;
        let button = CONTROL_HEIGHT;
        if record_toggle(ui, slot(x, button), id.with("record"), state.recording).clicked() {
            control = Some(Control::Record(!state.recording));
        }
        x += button + GAP;
        let steps = [
            (Icon::StepBack, state.has_previous, Control::Previous),
            (Icon::StepForward, state.has_next, Control::Next),
        ];
        for (index, (icon, enabled, pressed)) in steps.into_iter().enumerate() {
            if icon_button(ui, slot(x, button), id.with(index), icon, enabled).clicked() {
                control = Some(pressed);
            }
            x += button + GAP;
        }
        if icon_toggle(ui, slot(x, button), id.with("current"), Icon::SkipForward, state.following)
            .clicked()
        {
            control = Some(Control::Current);
        }
        x += button + GAP;
        divider(&painter, x, middle);
        x += 1.0 + GAP;
        let left = x + COUNTER_PADDING;
        let value_x = left + label.size().x + COUNTER_GAP;
        let value_y = middle - value.size().y / 2.0;
        painter.galley(Pos2::new(left, middle - label.size().y / 2.0), label, Color32::WHITE);
        painter.galley(Pos2::new(value_x, value_y), value, Color32::WHITE);
        x += counter_width + GAP;
        divider(&painter, x, middle);
        x += 1.0 + GAP;
        if ghost_button(ui, slot(x, clear_width), id.with("clear"), "Clear").clicked() {
            control = Some(Control::Clear);
        }
        control
    }
}

fn divider(painter: &Painter, x: f32, middle: f32) {
    let rect = Rect::from_min_size(
        Pos2::new(x, middle - DIVIDER_HEIGHT / 2.0),
        Vec2::new(1.0, DIVIDER_HEIGHT),
    );
    painter.rect_filled(rect, 0.0, theme::BORDER);
}
