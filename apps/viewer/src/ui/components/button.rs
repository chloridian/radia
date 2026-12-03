use egui::{Align2, FontId, Id, Painter, Rect, Response, Sense, Vec2};

use crate::ui::{
    icons::{self, Icon},
    theme::{self, Weight},
};

pub const CONTROL_HEIGHT: f32 = 24.0;
const ICON_GLYPH: f32 = 14.0;
const GHOST_PADDING: f32 = 10.0;
const RECORD_RING: f32 = 12.0;
const RECORD_DOT: f32 = 8.0;

pub fn icon_button(ui: &egui::Ui, rect: Rect, id: Id, icon: Icon, enabled: bool) -> Response {
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let response = ui.interact(rect, id, sense);
    let painter = ui.painter();
    let pressed = enabled && response.is_pointer_button_down_on();
    let color = if !enabled {
        theme::TEXT_DISABLED
    } else if pressed || response.hovered() {
        theme::ACCENT_STRONG
    } else {
        theme::TEXT_SECONDARY
    };
    icons::paint(painter, rect.center(), ICON_GLYPH, icon, color);
    response
}

pub fn icon_toggle(ui: &egui::Ui, rect: Rect, id: Id, icon: Icon, on: bool) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    let painter = ui.painter();
    let pressed = response.is_pointer_button_down_on();
    let color = if on || pressed || response.hovered() {
        theme::ACCENT_STRONG
    } else {
        theme::TEXT_SECONDARY
    };
    icons::paint(painter, rect.center(), ICON_GLYPH, icon, color);
    response
}

pub fn record_toggle(ui: &egui::Ui, rect: Rect, id: Id, on: bool) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    let painter = ui.painter();
    let center = rect.center();
    if on {
        painter.circle_filled(center, RECORD_RING / 2.0, theme::DANGER);
    } else {
        let color = if response.hovered() { theme::ACCENT_STRONG } else { theme::TEXT_SECONDARY };
        painter.circle_stroke(center, (RECORD_RING - 1.0) / 2.0, theme::line(color));
        painter.circle_filled(center, RECORD_DOT / 2.0, color);
    }
    response
}

pub fn ghost_size(painter: &Painter, label: &str) -> Vec2 {
    let galley = painter.layout_no_wrap(label.to_owned(), label_font(), theme::TEXT_PRIMARY);
    Vec2::new(galley.size().x + GHOST_PADDING * 2.0, CONTROL_HEIGHT)
}

pub fn ghost_button(ui: &egui::Ui, rect: Rect, id: Id, label: &str) -> Response {
    let response = ui.interact(rect, id, Sense::click());
    let painter = ui.painter();
    let pressed = response.is_pointer_button_down_on();
    let color =
        if pressed || response.hovered() { theme::TEXT_PRIMARY } else { theme::TEXT_SECONDARY };
    painter.text(rect.center(), Align2::CENTER_CENTER, label, label_font(), color);
    response
}

fn label_font() -> FontId {
    theme::weighted(theme::SIZE_SM, Weight::Medium)
}
