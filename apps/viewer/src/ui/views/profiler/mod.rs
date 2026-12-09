mod graphs;
mod hierarchy;
mod palette;
mod summary;
mod timeline;
mod toolbar;
mod view;

use std::{
    mem,
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{Id, Pos2, Rect, Vec2};
use profiler::Profiler;
use render::{
    FrameId, ProfilerWindowError, ProfilerWindowFrame, ProfilerWindowOutcome, ProfilerWindowUpdate,
    SurfaceSize,
};
pub use summary::FrameTarget;
use thiserror::Error;
use view::View;
#[cfg(windows)]
use winit::platform::windows::WindowAttributesExtWindows;
use winit::{
    dpi::LogicalSize,
    error::OsError,
    event::{ElementState, WindowEvent},
    event_loop::ActiveEventLoop,
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId},
};

use crate::ui::{
    Ui, UiFrame,
    chrome::{self, WindowState},
    components::Dropdown,
};

const REDRAW: Duration = Duration::from_millis(33);
const MAX_REPAINT_DELAY: Duration = Duration::from_secs(3600);
const WIDTH: f64 = 1600.0;
const HEIGHT: f64 = 1000.0;
const MIN_WIDTH: f64 = 640.0;
const MIN_HEIGHT: f64 = 360.0;
const LABEL_WIDTH: f32 = 175.0;
const RULER_HEIGHT: f32 = 24.0;
const DROPDOWN_INSET: f32 = 2.0;
const DETAILS: [(Details, &str); 3] = [
    (Details::Timeline, "Timeline"),
    (Details::Hierarchy, "Hierarchy"),
    (Details::Summary, "Summary"),
];
const UNAVAILABLE_DETAILS: [&str; 2] = ["Raw Hierarchy", "Inverted Hierarchy"];

#[derive(Debug, Error)]
pub enum OpenError {
    #[error("the profiler window couldn't be created: {0}")]
    Window(#[from] OsError),
    #[error("the profiler window's surface couldn't be created: {0}")]
    Surface(#[from] wgpu::CreateSurfaceError),
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Details {
    #[default]
    Timeline,
    Hierarchy,
    Summary,
}

struct Drawn {
    at: Instant,
    size: SurfaceSize,
    revision: u64,
    recording: bool,
    target: FrameTarget,
    repaint_at: Option<Instant>,
}

struct Open {
    window: Arc<Window>,
    surface: Option<wgpu::Surface<'static>>,
    drawn: Option<Drawn>,
    dirty: bool,
    shown: bool,
}

#[derive(Default)]
pub struct ProfilerWindow {
    open: Option<Open>,
    retiring: Vec<(Option<FrameId>, Arc<Window>)>,
    closing: bool,
    close_requested: bool,
    ui: Option<Ui>,
    view: View,
}

impl ProfilerWindow {
    pub fn sync(
        &mut self,
        event_loop: &ActiveEventLoop,
        instance: &wgpu::Instance,
        wanted: bool,
    ) -> Result<(), OpenError> {
        match (wanted, self.open.is_some()) {
            (true, false) => self.open(event_loop, instance),
            (false, true) => {
                self.close();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn owns(&self, id: WindowId) -> bool {
        self.open.as_ref().is_some_and(|open| open.window.id() == id)
    }

    pub fn window_event(&mut self, event: &WindowEvent) -> bool {
        let (Some(open), Some(ui)) = (&mut self.open, &mut self.ui) else {
            return false;
        };
        open.dirty = true;
        match event {
            WindowEvent::CloseRequested => return true,
            WindowEvent::KeyboardInput { event, .. }
                if event.state == ElementState::Pressed
                    && !event.repeat
                    && matches!(
                        event.physical_key,
                        PhysicalKey::Code(KeyCode::F12 | KeyCode::Escape)
                    ) =>
            {
                return true;
            }
            _ => {}
        }
        ui.window_event(&open.window, event);
        false
    }

    pub fn take_close_request(&mut self) -> bool {
        mem::take(&mut self.close_requested)
    }

    pub fn update(
        &mut self,
        frame: FrameId,
        now: Instant,
        profiler: &mut Profiler,
        target: FrameTarget,
    ) -> ProfilerWindowUpdate<UiFrame> {
        profiler::scope!("ProfilerWindow.Update", ui);
        if self.closing {
            self.closing = false;
            self.tag_retiring(frame);
            return ProfilerWindowUpdate::Close;
        }
        let (Some(open), Some(ui)) = (&mut self.open, &mut self.ui) else {
            return ProfilerWindowUpdate::Keep;
        };
        if let Some(surface) = open.surface.take() {
            self.tag_retiring(frame);
            return ProfilerWindowUpdate::Open(surface);
        }
        if open.window.is_minimized() == Some(true) {
            open.dirty = true;
            return ProfilerWindowUpdate::Keep;
        }
        let inner = open.window.inner_size();
        let Some(size) = SurfaceSize::new(inner.width, inner.height) else {
            open.dirty = true;
            return ProfilerWindowUpdate::Keep;
        };
        let revision = profiler.history().revision();
        let recording = profiler.recording();
        if let Some(drawn) = &open.drawn {
            let changed = open.dirty
                || drawn.size != size
                || drawn.revision != revision
                || drawn.recording != recording
                || drawn.target != target
                || drawn.repaint_at.is_some_and(|at| now >= at);
            if !changed || now.saturating_duration_since(drawn.at) < REDRAW {
                return ProfilerWindowUpdate::Keep;
            }
        }
        open.dirty = false;
        let view = &mut self.view;
        let window = WindowState::of(&open.window);
        let mut action = None;
        let overlay = ui.run(&open.window, size, |ui| {
            action = view.show(ui, profiler, window, now, target);
        });
        if let Some(action) = action {
            self.close_requested |= chrome::apply(&open.window, action);
        }
        let delay = ui.repaint_delay();
        let repaint_at = if delay < MAX_REPAINT_DELAY { now.checked_add(delay) } else { None };
        open.drawn = Some(Drawn {
            at: now,
            size,
            revision: profiler.history().revision(),
            recording: profiler.recording(),
            target,
            repaint_at,
        });
        ProfilerWindowUpdate::Draw(ProfilerWindowFrame { size, overlay })
    }

    pub fn done(
        &mut self,
        frame: FrameId,
        outcome: ProfilerWindowOutcome,
    ) -> Option<ProfilerWindowError> {
        self.retiring.retain(|(released, _)| released.is_none_or(|released| released > frame));
        match outcome {
            ProfilerWindowOutcome::Idle => None,
            ProfilerWindowOutcome::Presented => {
                if let Some(open) = self.open.as_mut().filter(|open| !open.shown) {
                    open.shown = true;
                    open.window.set_visible(true);
                }
                None
            }
            ProfilerWindowOutcome::Failed(error) => Some(error),
        }
    }

    pub fn clear_retiring(&mut self) {
        self.retiring.clear();
    }

    pub fn device_ready(&mut self, instance: &wgpu::Instance) -> Result<(), OpenError> {
        let Some(open) = &mut self.open else {
            return Ok(());
        };
        open.surface = Some(instance.create_surface(Arc::clone(&open.window))?);
        open.drawn = None;
        open.dirty = true;
        Ok(())
    }

    fn open(
        &mut self,
        event_loop: &ActiveEventLoop,
        instance: &wgpu::Instance,
    ) -> Result<(), OpenError> {
        let attributes = Window::default_attributes()
            .with_title("Profiler")
            .with_decorations(false)
            .with_visible(false)
            .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
            .with_min_inner_size(LogicalSize::new(MIN_WIDTH, MIN_HEIGHT));
        #[cfg(windows)]
        let attributes = attributes.with_undecorated_shadow(true);
        let window = Arc::new(event_loop.create_window(attributes)?);
        let surface = instance.create_surface(Arc::clone(&window))?;
        match &mut self.ui {
            Some(ui) => ui.attach(&window),
            None => self.ui = Some(Ui::new(&window)),
        }
        self.open =
            Some(Open { window, surface: Some(surface), drawn: None, dirty: true, shown: false });
        self.closing = false;
        self.close_requested = false;
        Ok(())
    }

    fn close(&mut self) {
        if let Some(open) = self.open.take() {
            open.window.set_visible(false);
            if open.surface.is_none() {
                self.retiring.push((None, open.window));
            }
            self.closing = self.retiring.iter().any(|(frame, _)| frame.is_none());
        }
    }

    fn tag_retiring(&mut self, frame: FrameId) {
        for (released, _) in &mut self.retiring {
            if released.is_none() {
                *released = Some(frame);
            }
        }
    }
}

fn details_menu(ui: &egui::Ui, rect: Rect, menu: &mut Dropdown, details: &mut Details) {
    let anchor = Rect::from_min_size(rect.min, Vec2::new(LABEL_WIDTH, RULER_HEIGHT));
    let slot = Rect::from_min_max(
        Pos2::new(rect.left() + DROPDOWN_INSET, rect.top() + 1.0),
        Pos2::new(rect.left() + LABEL_WIDTH - DROPDOWN_INSET, rect.top() + RULER_HEIGHT - 1.0),
    );
    let id = Id::unique("profiler details");
    menu.show(ui, id, slot, anchor, details, &DETAILS, &UNAVAILABLE_DETAILS);
}

fn milliseconds(seconds: f64) -> String {
    format!("{:.2} ms", seconds * 1000.0)
}
