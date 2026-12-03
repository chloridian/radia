use egui::{CursorIcon, Id, Pos2, Rect, Sense, Vec2};
use winit::window::ResizeDirection;

use super::WindowAction;

const EDGE: f32 = 5.0;
const CORNER: f32 = 10.0;

pub fn resize_handles(ui: &egui::Ui, rect: Rect, maximized: bool) -> Option<WindowAction> {
    if maximized {
        return None;
    }
    let corner = Vec2::splat(CORNER);
    let (left, right, top, bottom) = (rect.left(), rect.right(), rect.top(), rect.bottom());
    let zones = [
        (Rect::from_min_size(rect.min, corner), ResizeDirection::NorthWest),
        (Rect::from_min_size(Pos2::new(right - CORNER, top), corner), ResizeDirection::NorthEast),
        (Rect::from_min_size(Pos2::new(left, bottom - CORNER), corner), ResizeDirection::SouthWest),
        (Rect::from_min_size(rect.max - corner, corner), ResizeDirection::SouthEast),
        (Rect::from_min_max(rect.min, Pos2::new(right, top + EDGE)), ResizeDirection::North),
        (Rect::from_min_max(Pos2::new(left, bottom - EDGE), rect.max), ResizeDirection::South),
        (Rect::from_min_max(rect.min, Pos2::new(left + EDGE, bottom)), ResizeDirection::West),
        (Rect::from_min_max(Pos2::new(right - EDGE, top), rect.max), ResizeDirection::East),
    ];
    let pointer = ui.input(|input| input.pointer.hover_pos())?;
    let (zone, direction) = zones.into_iter().find(|(zone, _)| zone.contains(pointer))?;
    let response =
        ui.interact(zone, Id::unique(("window resize handle", direction as u8)), Sense::drag());
    ui.ctx().set_cursor_icon(cursor(direction));
    let pressed = ui.input(|input| input.pointer.primary_pressed());
    (pressed && response.contains_pointer()).then_some(WindowAction::Resize(direction))
}

fn cursor(direction: ResizeDirection) -> CursorIcon {
    match direction {
        ResizeDirection::North => CursorIcon::ResizeNorth,
        ResizeDirection::South => CursorIcon::ResizeSouth,
        ResizeDirection::East => CursorIcon::ResizeEast,
        ResizeDirection::West => CursorIcon::ResizeWest,
        ResizeDirection::NorthEast => CursorIcon::ResizeNorthEast,
        ResizeDirection::NorthWest => CursorIcon::ResizeNorthWest,
        ResizeDirection::SouthEast => CursorIcon::ResizeSouthEast,
        ResizeDirection::SouthWest => CursorIcon::ResizeSouthWest,
    }
}
