use thiserror::Error;
use tracing::{debug, warn};

use crate::{
    device::{ErrorScope, Gpu},
    frame::{NotReady, SurfaceSize},
    pipelines::WINDOW_FORMATS,
};

const FAILURES_BEFORE_REPLACING: u32 = 3;
const MAILBOX_FRAME_LATENCY: u32 = 3;
const DEFAULT_FRAME_LATENCY: u32 = 2;
const VSYNC_OFF_MODES: [wgpu::PresentMode; 3] =
    [wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo];

#[derive(Debug, Error)]
pub(crate) enum SurfaceSetupError {
    #[error("the display doesn't support an 8-bit BGRA or RGBA window format")]
    UnsupportedFormat,
}

pub(crate) enum Acquired {
    Image(Image),
    NotReady(NotReady),
    SurfaceLost,
    ReplaceSurface,
    DeviceLost,
    Fatal(String),
}

pub(crate) struct Image {
    texture: wgpu::SurfaceTexture,
    suboptimal: bool,
}

impl Image {
    pub(crate) fn texture(&self) -> &wgpu::Texture {
        &self.texture.texture
    }

    fn size(&self) -> (u32, u32) {
        (self.texture.texture.width(), self.texture.texture.height())
    }
}

enum ConfigState {
    NeedsConfigure(Option<wgpu::PresentMode>),
    Configured(wgpu::SurfaceConfiguration),
}

impl ConfigState {
    fn present_mode(&self) -> Option<wgpu::PresentMode> {
        match self {
            Self::NeedsConfigure(mode) => *mode,
            Self::Configured(config) => Some(config.present_mode),
        }
    }
}

pub(crate) struct WindowSurface {
    surface: wgpu::Surface<'static>,
    format: wgpu::TextureFormat,
    present_modes: Vec<wgpu::PresentMode>,
    alpha_mode: wgpu::CompositeAlphaMode,
    config: ConfigState,
    failures: u32,
    replaced: bool,
}

impl WindowSurface {
    pub(crate) fn new(
        surface: wgpu::Surface<'static>,
        gpu: &Gpu,
    ) -> Result<Self, SurfaceSetupError> {
        let capabilities = surface.get_capabilities(&gpu.adapter);
        let format = WINDOW_FORMATS
            .into_iter()
            .find(|format| capabilities.formats.contains(format))
            .ok_or(SurfaceSetupError::UnsupportedFormat)?;
        let alpha_mode =
            capabilities.alpha_modes.first().copied().unwrap_or(wgpu::CompositeAlphaMode::Auto);
        Ok(Self {
            surface,
            format,
            present_modes: capabilities.present_modes,
            alpha_mode,
            config: ConfigState::NeedsConfigure(None),
            failures: 0,
            replaced: false,
        })
    }

    pub(crate) fn mark_replaced(&mut self) {
        self.replaced = true;
    }

    pub(crate) fn acquire(&mut self, gpu: &Gpu, size: SurfaceSize, vsync: bool) -> Acquired {
        if gpu.lost.is_lost() {
            return Acquired::DeviceLost;
        }
        let wanted = self.wanted_config(size, vsync);
        let needs_configure = match &self.config {
            ConfigState::Configured(current) => current != &wanted,
            ConfigState::NeedsConfigure(_) => true,
        };
        if needs_configure && let Some(failed) = self.configure(gpu, wanted) {
            return failed;
        }
        let current = self.surface.get_current_texture();
        if !matches!(
            current,
            wgpu::CurrentSurfaceTexture::Success(_) | wgpu::CurrentSurfaceTexture::Suboptimal(_)
        ) {
            gpu.poll_now();
        }
        if gpu.lost.is_lost() {
            return Acquired::DeviceLost;
        }
        match current {
            wgpu::CurrentSurfaceTexture::Success(texture) => {
                self.reset_failures();
                Acquired::Image(Image { texture, suboptimal: false })
            }
            wgpu::CurrentSurfaceTexture::Suboptimal(texture) => {
                self.reset_failures();
                Acquired::Image(Image { texture, suboptimal: true })
            }
            wgpu::CurrentSurfaceTexture::Timeout => Acquired::NotReady(NotReady::Timeout),
            wgpu::CurrentSurfaceTexture::Occluded => Acquired::NotReady(NotReady::Occluded),
            wgpu::CurrentSurfaceTexture::Outdated => {
                self.config = ConfigState::NeedsConfigure(self.config.present_mode());
                Acquired::NotReady(NotReady::Outdated)
            }
            wgpu::CurrentSurfaceTexture::Lost => Acquired::SurfaceLost,
            wgpu::CurrentSurfaceTexture::Validation => self.failed("getting a window image failed"),
        }
    }

    pub(crate) fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    pub(crate) fn present_mode(&self) -> Option<wgpu::PresentMode> {
        self.config.present_mode()
    }

    pub(crate) fn present(&mut self, queue: &wgpu::Queue, image: Image) {
        if image.suboptimal {
            self.config = ConfigState::NeedsConfigure(self.config.present_mode());
        }
        queue.present(image.texture);
    }

    pub(crate) fn fits(&self, image: &Image, size: SurfaceSize) -> bool {
        image.size() == (size.width.get(), size.height.get())
    }

    pub(crate) fn discard(&mut self, image: Image) {
        self.config = ConfigState::NeedsConfigure(self.config.present_mode());
        drop(image);
    }

    fn reset_failures(&mut self) {
        self.failures = 0;
        self.replaced = false;
    }

    fn wanted_config(&self, size: SurfaceSize, vsync: bool) -> wgpu::SurfaceConfiguration {
        let present_mode = if vsync {
            wgpu::PresentMode::Fifo
        } else {
            VSYNC_OFF_MODES
                .into_iter()
                .find(|mode| self.present_modes.contains(mode))
                .unwrap_or(wgpu::PresentMode::Fifo)
        };
        let desired_maximum_frame_latency = if present_mode == wgpu::PresentMode::Mailbox {
            MAILBOX_FRAME_LATENCY
        } else {
            DEFAULT_FRAME_LATENCY
        };
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: self.format,
            color_space: wgpu::SurfaceColorSpace::default(),
            width: size.width.get(),
            height: size.height.get(),
            present_mode,
            desired_maximum_frame_latency,
            alpha_mode: self.alpha_mode,
            view_formats: Vec::new(),
        }
    }

    fn configure(&mut self, gpu: &Gpu, config: wgpu::SurfaceConfiguration) -> Option<Acquired> {
        let scope = ErrorScope::push(&gpu.device);
        self.surface.configure(&gpu.device, &config);
        let error = scope.pop();
        if error.is_some() {
            gpu.poll_now();
        }
        if gpu.lost.is_lost() {
            return Some(Acquired::DeviceLost);
        }
        if let Some(error) = error {
            self.config = ConfigState::NeedsConfigure(self.config.present_mode());
            return Some(self.failed(&format!("configuring the window surface failed: {error}")));
        }
        debug!(
            width = config.width,
            height = config.height,
            present_mode = ?config.present_mode,
            latency = config.desired_maximum_frame_latency,
            "window surface configured"
        );
        self.config = ConfigState::Configured(config);
        None
    }

    fn failed(&mut self, message: &str) -> Acquired {
        self.failures += 1;
        warn!(failures = self.failures, reason = %message, "the window surface failed");
        if self.failures < FAILURES_BEFORE_REPLACING {
            return Acquired::NotReady(NotReady::SurfaceError);
        }
        self.failures = 0;
        if self.replaced {
            Acquired::Fatal(format!("{message}, even after replacing the window surface"))
        } else {
            Acquired::ReplaceSurface
        }
    }
}
