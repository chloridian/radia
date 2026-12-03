mod resize_handles;
mod title_bar;

pub use resize_handles::resize_handles;
pub use title_bar::{TITLE_BAR_HEIGHT, title_bar};
use tracing::warn;
use winit::window::{ResizeDirection, Window};

#[derive(Clone, Copy)]
pub struct WindowState {
    pub maximized: bool,
    pub focused: bool,
}

impl WindowState {
    pub fn of(window: &Window) -> Self {
        Self { maximized: window.is_maximized(), focused: window.has_focus() }
    }
}

#[derive(Clone, Copy)]
pub enum WindowAction {
    Drag,
    Resize(ResizeDirection),
    Minimize,
    ToggleMaximize,
    Close,
}

pub fn apply(window: &Window, action: WindowAction) -> bool {
    let result = match action {
        WindowAction::Drag => window.drag_window(),
        WindowAction::Resize(direction) => window.drag_resize_window(direction),
        WindowAction::Minimize => {
            window.set_minimized(true);
            Ok(())
        }
        WindowAction::ToggleMaximize => {
            window.set_maximized(!window.is_maximized());
            Ok(())
        }
        WindowAction::Close => return true,
    };
    if let Err(error) = result {
        warn!("the window can't be moved or resized: {error}");
    }
    false
}
