use egui::{Color32, Id, Pos2, Rect, Sense};

use super::{WindowAction, WindowState};
use crate::ui::{
    icons::{self, Caption},
    theme,
};

pub const TITLE_BAR_HEIGHT: f32 = 28.0;
const BUTTON_WIDTH: f32 = 46.0;
const BUTTON_SPACING: f32 = 1.0;
const BUTTON_BOTTOM_MARGIN: f32 = 1.0;
const BUTTON_GAP: f32 = 8.0;
const HOVER: Color32 = Color32::from_rgba_premultiplied(0x0F, 0x0F, 0x0F, 0x0F);
const PRESSED: Color32 = Color32::from_rgba_premultiplied(0x0A, 0x0A, 0x0A, 0x0A);
const CLOSE_HOVER: Color32 = Color32::from_rgb(0xC4, 0x2B, 0x1C);
const CLOSE_PRESSED: Color32 = Color32::from_rgba_premultiplied(0xB0, 0x27, 0x19, 0xE6);

pub fn title_bar(
    ui: &egui::Ui,
    rect: Rect,
    window: WindowState,
    action: &mut Option<WindowAction>,
) -> f32 {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, theme::BG_PANEL);
    painter.hline(rect.x_range(), rect.bottom() - 0.5, theme::line(theme::BORDER_SUBTLE));
    let id = Id::unique("window title bar");
    let drag = ui.interact(rect, id, Sense::click_and_drag());
    if drag.double_clicked() {
        *action = Some(WindowAction::ToggleMaximize);
    } else if drag.drag_started() {
        *action = Some(WindowAction::Drag);
    }
    let size = if window.maximized { Caption::Restore } else { Caption::Maximize };
    let buttons = [
        (Caption::Close, WindowAction::Close),
        (size, WindowAction::ToggleMaximize),
        (Caption::Minimize, WindowAction::Minimize),
    ];
    let mut right = rect.right();
    for (index, (caption, pressed)) in buttons.into_iter().enumerate() {
        let button = Rect::from_min_max(
            Pos2::new(right - BUTTON_WIDTH, rect.top()),
            Pos2::new(right, rect.bottom() - BUTTON_BOTTOM_MARGIN),
        );
        let response = ui.interact(button, id.with(index), Sense::click());
        let (fill, color) = button_colors(
            caption == Caption::Close,
            response.is_pointer_button_down_on(),
            response.hovered(),
            window.focused,
        );
        painter.rect_filled(button, 0.0, fill);
        icons::paint_caption(&painter, button.center(), caption, color);
        if response.clicked() {
            *action = Some(pressed);
        }
        right = button.left() - BUTTON_SPACING;
    }
    right + BUTTON_SPACING - BUTTON_GAP
}

fn button_colors(close: bool, pressed: bool, hovered: bool, focused: bool) -> (Color32, Color32) {
    match (close, pressed, hovered) {
        (true, true, _) => (CLOSE_PRESSED, Color32::from_white_alpha(0xB3)),
        (true, false, true) => (CLOSE_HOVER, Color32::WHITE),
        (false, true, _) => (PRESSED, Color32::from_white_alpha(0xC5)),
        (false, false, true) => (HOVER, Color32::WHITE),
        (_, false, false) if focused => (Color32::TRANSPARENT, Color32::WHITE),
        (_, false, false) => (Color32::TRANSPARENT, Color32::from_white_alpha(0x5D)),
    }
}
