use thiserror::Error;

use crate::{
    device::Gpu,
    frame::SurfaceSize,
    memory::{GpuMemory, GpuSerial},
    overlay::{Overlay, OverlayError, OverlayHost, OverlayPass},
    surface::{Acquired, Image, WindowSurface},
    timing::FrameQueries,
};

const CLEAR: wgpu::Color = wgpu::Color::BLACK;

pub struct ProfilerWindowFrame<F> {
    pub size: SurfaceSize,
    pub overlay: F,
}

pub enum ProfilerWindowUpdate<F> {
    Keep,
    Open(wgpu::Surface<'static>),
    Draw(ProfilerWindowFrame<F>),
    Close,
}

#[derive(Debug)]
pub enum ProfilerWindowOutcome {
    Idle,
    Presented,
    Failed(ProfilerWindowError),
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ProfilerWindowError {
    #[error("the profiler window's surface failed: {0}")]
    Surface(String),
    #[error(transparent)]
    Overlay(#[from] OverlayError),
}

pub(crate) struct ProfilerWindow<O: Overlay> {
    surface: Option<WindowSurface>,
    overlay: OverlayHost<O>,
}

impl<O: Overlay> ProfilerWindow<O> {
    pub(crate) fn new(overlay: O) -> Self {
        Self { surface: None, overlay: OverlayHost::new(overlay) }
    }

    pub(crate) fn update(
        &mut self,
        gpu: &Gpu,
        update: ProfilerWindowUpdate<O::Frame>,
    ) -> Result<Option<ProfilerWindowFrame<O::Frame>>, ProfilerWindowError> {
        match update {
            ProfilerWindowUpdate::Keep => Ok(None),
            ProfilerWindowUpdate::Close => {
                self.surface = None;
                Ok(None)
            }
            ProfilerWindowUpdate::Open(surface) => {
                self.surface = None;
                let surface = WindowSurface::new(surface, gpu)
                    .map_err(|error| ProfilerWindowError::Surface(error.to_string()))?;
                self.surface = Some(surface);
                Ok(None)
            }
            ProfilerWindowUpdate::Draw(frame) => {
                self.overlay.record(&frame.overlay)?;
                Ok(Some(frame))
            }
        }
    }

    pub(crate) fn acquire(
        &mut self,
        gpu: &Gpu,
        size: SurfaceSize,
    ) -> Result<Option<Image>, ProfilerWindowError> {
        profiler::wait!("ProfilerWindow.Acquire");
        let Some(surface) = &mut self.surface else {
            return Ok(None);
        };
        let image = match surface.acquire(gpu, size, false) {
            Acquired::Image(image) => image,
            Acquired::NotReady(_) | Acquired::DeviceLost => return Ok(None),
            Acquired::SurfaceLost => return Err(self.lost("the surface was lost")),
            Acquired::ReplaceSurface => return Err(self.lost("the surface keeps failing")),
            Acquired::Fatal(message) => return Err(self.lost(&message)),
        };
        if !surface.fits(&image, size) {
            surface.discard(image);
            return Ok(None);
        }
        Ok(Some(image))
    }

    pub(crate) fn record(
        &mut self,
        gpu: &Gpu,
        frame: &ProfilerWindowFrame<O::Frame>,
        image: Image,
        queries: Option<&mut FrameQueries>,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
    ) -> Result<(wgpu::CommandEncoder, Image), ProfilerWindowError> {
        profiler::scope!("ProfilerWindow.Record");
        let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("profiler window"),
        });
        let pass = OverlayPass {
            texture: image.texture(),
            load: wgpu::LoadOp::Clear(CLEAR),
            marker: profiler::marker!("DrawProfilerWindow", ui),
        };
        match self.overlay.draw(
            gpu,
            &mut encoder,
            pass,
            &frame.overlay,
            queries,
            memory,
            last_submitted,
        ) {
            Ok(()) => Ok((encoder, image)),
            Err(error) => {
                self.discard(image);
                Err(error.into())
            }
        }
    }

    pub(crate) fn discard(&mut self, image: Image) {
        if let Some(surface) = &mut self.surface {
            surface.discard(image);
        }
    }

    pub(crate) fn present(&mut self, queue: &wgpu::Queue, image: Image) {
        profiler::wait!("ProfilerWindow.Present");
        if let Some(surface) = &mut self.surface {
            surface.present(queue, image);
        }
    }

    pub(crate) fn finish(
        &mut self,
        frame: &ProfilerWindowFrame<O::Frame>,
    ) -> Result<(), ProfilerWindowError> {
        self.overlay.finish(&frame.overlay).map_err(ProfilerWindowError::from)
    }

    pub(crate) fn record_overlay(
        &mut self,
        frame: &ProfilerWindowFrame<O::Frame>,
    ) -> Result<(), ProfilerWindowError> {
        self.overlay.record(&frame.overlay).map_err(ProfilerWindowError::from)
    }

    pub(crate) fn device_lost(&mut self) {
        self.surface = None;
        self.overlay.device_lost();
    }

    fn lost(&mut self, reason: &str) -> ProfilerWindowError {
        self.surface = None;
        ProfilerWindowError::Surface(reason.to_owned())
    }
}
