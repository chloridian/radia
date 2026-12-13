use std::{fmt, num::NonZeroU32, sync::Arc, time::Instant};

use profiler::{RenderFrame, RenderProfile};
#[cfg(debug_assertions)]
use thiserror::Error;

use crate::{
    camera::Camera,
    capture::{CaptureRequest, CaptureResult},
    device::{AdapterSummary, Capabilities, DeviceGeneration},
    memory::MIB,
    overlay::{Overlay, OverlayError},
    passes::ibl::EnvironmentMap,
    profiler_window::{ProfilerWindowOutcome, ProfilerWindowUpdate},
    resources::ResourcesSnapshot,
    scene::{SceneError, SceneUpdate},
    settings::{Environment, RenderSettings, RenderSize},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameId(u64);

impl FrameId {
    pub const FIRST: Self = Self(1);

    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0 + 1)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for FrameId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl From<FrameId> for RenderFrame {
    fn from(frame: FrameId) -> Self {
        Self::new(frame.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceSize {
    pub width: NonZeroU32,
    pub height: NonZeroU32,
}

impl SurfaceSize {
    #[must_use]
    pub fn new(width: u32, height: u32) -> Option<Self> {
        Some(Self { width: NonZeroU32::new(width)?, height: NonZeroU32::new(height)? })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SurfaceRequestId(u64);

impl SurfaceRequestId {
    pub(crate) const FIRST: Self = Self(1);

    pub(crate) const fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Window,
    OffScreen,
}

#[derive(Debug, Clone, Copy)]
pub struct Begin {
    pub frame: FrameId,
    pub generation: DeviceGeneration,
    pub size: SurfaceSize,
    pub vsync: bool,
    pub output: Output,
}

pub struct Frame<O: Overlay> {
    pub frame: FrameId,
    pub generation: DeviceGeneration,
    pub size: SurfaceSize,
    pub vsync: bool,
    pub camera: Camera,
    pub settings: RenderSettings,
    pub render_size: RenderSize,
    pub environment: Environment,
    pub delta_seconds: f32,
    pub simulation_delta_seconds: f32,
    pub reset_exposure: bool,
    pub scene: Option<SceneUpdate>,
    pub overlay: O::Frame,
    pub profiler_window: ProfilerWindowUpdate<O::Frame>,
    pub capture: Option<CaptureRequest>,
}

pub struct SurfaceReply {
    pub request: SurfaceRequestId,
    pub surface: Result<wgpu::Surface<'static>, String>,
}

pub enum ToRender<O: Overlay> {
    Begin(Begin),
    Frame(Box<Frame<O>>),
    Skip {
        frame: FrameId,
        generation: DeviceGeneration,
    },
    Surface(SurfaceReply),
    SetEnvironment(Option<Arc<EnvironmentMap>>),
    SimulateDeviceLoss,
    #[cfg(debug_assertions)]
    SetShaderReloadPaused(bool),
    #[cfg(debug_assertions)]
    CheckShaders,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotReady {
    OldGeneration,
    DeviceLost,
    NoSurface,
    Timeout,
    Outdated,
    Occluded,
    SurfaceError,
    OffScreenFailed,
}

#[derive(Debug, Clone, Copy)]
pub struct Ready {
    pub frame: FrameId,
    pub generation: DeviceGeneration,
    pub result: Result<(), NotReady>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameOutcome {
    Presented(Instant),
    OffScreen,
    NotShown(NotReady),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct UploadProgress {
    pub pending_bytes: u64,
    pub uploaded_through: Option<FrameId>,
}

impl UploadProgress {
    pub const MAX_PENDING_BYTES: u64 = 256 * MIB;
}

#[derive(Debug)]
pub struct FrameDone {
    pub frame: FrameId,
    pub outcome: FrameOutcome,
    pub present_mode: Option<wgpu::PresentMode>,
    pub scene: Option<Result<(), SceneError>>,
    pub uploads: UploadProgress,
    pub overlay: Option<OverlayError>,
    pub draw_error: Option<String>,
    pub profiler_window: ProfilerWindowOutcome,
    pub profile: RenderProfile,
    pub resources: Option<ResourcesSnapshot>,
}

#[cfg(debug_assertions)]
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ShaderCheckError {
    #[error("{0}")]
    Shader(String),
    #[error("{0}")]
    DeviceLost(String),
    #[error("{0}")]
    Unavailable(String),
}

#[cfg(debug_assertions)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaderCheck {
    pub result: Result<(), ShaderCheckError>,
    pub draw_error: Option<String>,
}

pub enum FromRender {
    DeviceReady {
        generation: DeviceGeneration,
        adapter: AdapterSummary,
        capabilities: Capabilities,
    },
    DeviceRecovering {
        generation: DeviceGeneration,
        reason: String,
    },
    Ready(Ready),
    FrameDone(Box<FrameDone>),
    CaptureDone(CaptureResult),
    SurfaceRequest(SurfaceRequestId),
    #[cfg(debug_assertions)]
    ShaderCheck(ShaderCheck),
    DeviceLost {
        generation: DeviceGeneration,
        reason: String,
    },
}
