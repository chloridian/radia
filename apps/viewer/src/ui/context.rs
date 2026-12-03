use std::time::Duration;

use egui::ViewportId;
use egui_wgpu::ScreenDescriptor;
use render::{OverlayError, SurfaceSize};
use tracing::warn;
use winit::{event::WindowEvent, window::Window};

use super::{UiFrame, textures::TextureChanges};

pub struct Ui {
    context: egui::Context,
    input: egui_winit::State,
    overlay_error: Option<OverlayError>,
    repaint_delay: Duration,
}

impl Ui {
    pub fn new(window: &Window) -> Self {
        let context = egui::Context::default();
        let input = input_state(&context, window);
        Self { context, input, overlay_error: None, repaint_delay: Duration::MAX }
    }

    pub fn attach(&mut self, window: &Window) {
        self.input = input_state(&self.context, window);
    }

    pub fn window_event(&mut self, window: &Window, event: &WindowEvent) -> bool {
        self.input.on_window_event(window, event).consumed
    }

    pub fn repaint_delay(&self) -> Duration {
        self.repaint_delay
    }

    pub fn overlay_done(&mut self, error: Option<OverlayError>) {
        if let Some(error) = &error
            && self.overlay_error.as_ref() != Some(error)
        {
            warn!("the panels can't be drawn: {error}");
        }
        self.overlay_error = error;
    }

    pub fn run(
        &mut self,
        window: &Window,
        size: SurfaceSize,
        content: impl FnMut(&mut egui::Ui),
    ) -> UiFrame {
        profiler::scope!("UI.Run", ui);
        let input = self.input.take_egui_input(window);
        let mut output = self.context.run_ui(input, content);
        self.repaint_delay = output
            .viewport_output
            .get(&ViewportId::ROOT)
            .map_or(Duration::MAX, |viewport| viewport.repaint_delay);
        let textures = TextureChanges::take(&mut output.textures_delta);
        self.input.handle_platform_output(window, output.platform_output);
        let primitives = self.context.tessellate(output.shapes, output.pixels_per_point);
        let screen = ScreenDescriptor {
            size_in_pixels: [size.width.get(), size.height.get()],
            pixels_per_point: output.pixels_per_point,
        };
        UiFrame { primitives, textures, screen }
    }
}

fn input_state(context: &egui::Context, window: &Window) -> egui_winit::State {
    egui_winit::State::new(
        context.clone(),
        ViewportId::ROOT,
        window,
        Some(window.scale_factor() as f32),
        window.theme(),
        None,
    )
}
