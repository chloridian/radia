use std::mem;

use tracing::warn;
use winit::{
    dpi::{PhysicalPosition, PhysicalSize},
    event::{ElementState, MouseScrollDelta, WindowEvent},
    keyboard::{KeyCode, PhysicalKey},
    window::Window,
};

use crate::{navigation::Navigation, ui::Ui};

const PIXELS_PER_NOTCH: f64 = 120.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    TogglePanels,
    ToggleProfiler,
    CancelBenchmark,
}

#[derive(Default)]
pub struct Input {
    pointer_y: f32,
    wrap_failed: bool,
}

impl Input {
    pub fn window_event(
        &mut self,
        window: &Window,
        ui: &mut Ui,
        navigation: &mut Navigation,
        event: &WindowEvent,
        benchmark_running: bool,
    ) -> Option<Command> {
        if benchmark_running {
            if let WindowEvent::KeyboardInput { event, .. } = event
                && event.state == ElementState::Pressed
                && !event.repeat
                && event.physical_key == PhysicalKey::Code(KeyCode::Escape)
            {
                return Some(Command::CancelBenchmark);
            }
            return None;
        }
        let consumed = match event {
            WindowEvent::CursorMoved { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
                if navigation.dragging() =>
            {
                false
            }
            _ => ui.window_event(window, event),
        };
        match event {
            WindowEvent::KeyboardInput { event, .. } => {
                let pressed = event.state == ElementState::Pressed;
                match event.physical_key {
                    PhysicalKey::Code(_) if pressed && consumed => {}
                    PhysicalKey::Code(KeyCode::F1) if pressed && !event.repeat => {
                        return Some(Command::TogglePanels);
                    }
                    PhysicalKey::Code(KeyCode::F12) if pressed && !event.repeat => {
                        return Some(Command::ToggleProfiler);
                    }
                    PhysicalKey::Code(key) => navigation.key(key, pressed),
                    PhysicalKey::Unidentified(_) => {}
                }
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                let state = modifiers.state();
                navigation.modifiers(state.shift_key(), state.alt_key());
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.pointer_y = position.to_logical::<f32>(window.scale_factor()).y;
                if navigation.dragging() {
                    self.wrap(window, *position);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = *state == ElementState::Pressed;
                if !(pressed && consumed) {
                    navigation.button(*button, pressed, self.pointer_y);
                }
            }
            WindowEvent::MouseWheel { delta, .. } if !consumed => {
                navigation.wheel(match delta {
                    MouseScrollDelta::LineDelta(_, y) => *y,
                    MouseScrollDelta::PixelDelta(position) => {
                        (position.y / PIXELS_PER_NOTCH) as f32
                    }
                });
            }
            WindowEvent::Focused(false) => navigation.release(),
            _ => {}
        }
        None
    }

    fn wrap(&mut self, window: &Window, position: PhysicalPosition<f64>) {
        if let Some(wrapped) = wrapped(position, window.inner_size())
            && let Err(error) = window.set_cursor_position(wrapped)
            && !mem::replace(&mut self.wrap_failed, true)
        {
            warn!("the pointer can't wrap at the window edge: {error}");
        }
    }
}

fn wrapped(
    position: PhysicalPosition<f64>,
    size: PhysicalSize<u32>,
) -> Option<PhysicalPosition<f64>> {
    let width = f64::from(size.width);
    let height = f64::from(size.height);
    if width < 3.0 || height < 3.0 {
        return None;
    }
    let axis = |value: f64, extent: f64| {
        if value <= 0.0 {
            Some(extent - 2.0)
        } else if value >= extent - 1.0 {
            Some(1.0)
        } else {
            None
        }
    };
    match (axis(position.x, width), axis(position.y, height)) {
        (None, None) => None,
        (x, y) => Some(PhysicalPosition::new(x.unwrap_or(position.x), y.unwrap_or(position.y))),
    }
}
