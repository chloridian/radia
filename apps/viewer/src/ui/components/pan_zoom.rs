use egui::{Key, PointerButton, Pos2, Response, Vec2};

pub struct PanZoom {
    pub scroll: Vec2,
    pub pan: Vec2,
    pub zoom: f32,
    pub pinch: f32,
    pub anchor: Option<Pos2>,
    pub select: bool,
    pub reset: bool,
}

impl PanZoom {
    pub fn read(ui: &egui::Ui, response: &Response) -> Self {
        let hovered = response.contains_pointer();
        let (scroll, pinch, alt, reset, press_origin) = ui.input(|input| {
            (
                input.smooth_scroll_delta(),
                input.zoom_delta(),
                input.modifiers.alt,
                input.key_pressed(Key::A) && input.modifiers.is_none(),
                input.pointer.press_origin(),
            )
        });
        let zooming = alt && response.dragged_by(PointerButton::Secondary);
        Self {
            scroll: if hovered { scroll } else { Vec2::ZERO },
            pan: if response.dragged_by(PointerButton::Middle) {
                response.drag_delta()
            } else {
                Vec2::ZERO
            },
            zoom: if zooming { response.drag_delta().x } else { 0.0 },
            pinch: if hovered { pinch } else { 1.0 },
            anchor: if zooming { press_origin } else { response.hover_pos() },
            select: response.clicked() || response.dragged_by(PointerButton::Primary),
            reset: hovered && reset,
        }
    }
}
