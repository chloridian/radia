use std::{
    collections::VecDeque,
    io, iter, mem,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use profiler::{GpuFrame, RenderProfile, Vram};
use tracing::{debug, info, warn};

use crate::{
    capture::{CaptureError, CaptureRequest, CaptureResult},
    device::{AdapterSummary, DeviceGeneration, Gpu},
    frame::{
        Begin, Frame, FrameDone, FrameId, FrameOutcome, FromRender, NotReady, Output, Ready,
        SurfaceReply, SurfaceRequestId, SurfaceSize, ToRender, UploadProgress,
    },
    in_flight::{InFlight, SlotError},
    off_screen::OffScreen,
    overlay::{Overlay, OverlayError, OverlayHost, OverlayPass},
    passes::ibl::EnvironmentMap,
    profiler_window::{
        ProfilerWindow, ProfilerWindowError, ProfilerWindowFrame, ProfilerWindowOutcome,
        ProfilerWindowUpdate,
    },
    renderer::{DrawTarget, Renderer},
    scene::SceneError,
    surface::{Acquired, Image, WindowSurface},
    timing::{FrameQueries, GpuTimer},
};
#[cfg(debug_assertions)]
use crate::{
    frame::{ShaderCheck, ShaderCheckError},
    shader::Sources,
};

const TO_RENDER_CAPACITY: usize = 8;
const FROM_RENDER_CAPACITY: usize = 16;
const CAPTURE_POLL_INTERVAL: Duration = Duration::from_millis(5);
const MAX_RECOVERY_FAILURES: usize = 3;
const RECOVERY_WINDOW: Duration = Duration::from_secs(60);

pub type WakeMain = Arc<dyn Fn() + Send + Sync>;

pub struct RenderStart {
    pub instance: wgpu::Instance,
    pub surface: wgpu::Surface<'static>,
    pub pipeline_cache_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThreadExit {
    Finished,
    Failed(String),
    Panicked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    Stopped,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendFailure {
    Full,
    Stopped,
}

pub struct RenderThread<O: Overlay> {
    sender: Option<SyncSender<ToRender<O>>>,
    receiver: Receiver<FromRender>,
    exit: Receiver<ThreadExit>,
    closing: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl<O: Overlay> RenderThread<O> {
    pub fn spawn(
        start: RenderStart,
        overlay: O,
        profiler_window_overlay: O,
        wake: WakeMain,
    ) -> io::Result<Self> {
        let (sender, to_render) = mpsc::sync_channel(TO_RENDER_CAPACITY);
        let (from_render, receiver) = mpsc::sync_channel(FROM_RENDER_CAPACITY);
        let (exit_sender, exit) = mpsc::sync_channel(1);
        let closing = Arc::new(AtomicBool::new(false));
        let thread_closing = Arc::clone(&closing);
        let join = thread::Builder::new().name("render".to_owned()).spawn(move || {
            let mut guard = ExitGuard { exit: exit_sender, wake: Arc::clone(&wake), reason: None };
            let outbox = Outbox { sender: from_render, wake };
            let overlays = (overlay, profiler_window_overlay);
            guard.reason = Some(match run(start, overlays, &to_render, outbox, thread_closing) {
                Ok(()) | Err(Stop::Closed) => ThreadExit::Finished,
                Err(Stop::Failed(message)) => ThreadExit::Failed(message),
            });
        })?;
        Ok(Self { sender: Some(sender), receiver, exit, closing, join: Some(join) })
    }

    pub fn send(&self, message: ToRender<O>) -> Result<(), SendFailure> {
        let Some(sender) = &self.sender else {
            return Err(SendFailure::Stopped);
        };
        sender.try_send(message).map_err(|error| match error {
            TrySendError::Full(_) => SendFailure::Full,
            TrySendError::Disconnected(_) => SendFailure::Stopped,
        })
    }

    #[must_use]
    pub fn exited(&self) -> Option<ThreadExit> {
        match self.exit.try_recv() {
            Ok(exit) => Some(exit),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(ThreadExit::Panicked),
        }
    }

    pub fn close(mut self, limit: Duration) -> CloseOutcome {
        self.closing.store(true, Ordering::Release);
        self.sender = None;
        match self.exit.recv_timeout(limit) {
            Ok(_) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(join) = self.join.take()
                    && join.join().is_err()
                {
                    warn!("the render thread panicked while closing");
                }
                CloseOutcome::Stopped
            }
            Err(RecvTimeoutError::Timeout) => CloseOutcome::TimedOut,
        }
    }

    #[must_use]
    pub fn receive(&self) -> Option<FromRender> {
        self.receiver.try_recv().ok()
    }
}

struct ExitGuard {
    exit: SyncSender<ThreadExit>,
    wake: WakeMain,
    reason: Option<ThreadExit>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let reason = if thread::panicking() {
            ThreadExit::Panicked
        } else {
            self.reason.take().unwrap_or(ThreadExit::Panicked)
        };
        if self.exit.try_send(reason).is_err() {
            debug!("nothing is waiting for the render thread to exit");
        }
        (self.wake)();
    }
}

enum Stop {
    Closed,
    Failed(String),
}

struct Outbox {
    sender: SyncSender<FromRender>,
    wake: WakeMain,
}

impl Outbox {
    fn send(&self, message: FromRender) -> Result<(), Stop> {
        match self.sender.try_send(message) {
            Ok(()) => {
                (self.wake)();
                Ok(())
            }
            Err(TrySendError::Full(_)) => {
                Err(Stop::Failed("the render thread's message queue is full".to_owned()))
            }
            Err(TrySendError::Disconnected(_)) => Err(Stop::Closed),
        }
    }
}

#[derive(Default)]
struct RecoveryBudget {
    failures: VecDeque<Instant>,
}

impl RecoveryBudget {
    fn record_failure(&mut self, now: Instant) -> bool {
        while self
            .failures
            .front()
            .is_some_and(|&at| now.saturating_duration_since(at) >= RECOVERY_WINDOW)
        {
            self.failures.pop_front();
        }
        self.failures.push_back(now);
        self.failures.len() < MAX_RECOVERY_FAILURES
    }
}

enum AwaitingFrame {
    Window { frame: FrameId, image: Image },
    OffScreen { frame: FrameId },
    NotReady { frame: FrameId },
}

impl AwaitingFrame {
    fn frame(&self) -> FrameId {
        match self {
            Self::Window { frame, .. } | Self::OffScreen { frame } | Self::NotReady { frame } => {
                *frame
            }
        }
    }
}

enum Target {
    Window(Image),
    OffScreen(wgpu::Texture),
}

impl Target {
    fn texture(&self) -> &wgpu::Texture {
        match self {
            Self::Window(image) => image.texture(),
            Self::OffScreen(texture) => texture,
        }
    }
}

struct Rendered {
    scene: Option<Result<(), SceneError>>,
    uploads: UploadProgress,
    overlay: Option<OverlayError>,
    gpu: GpuFrame,
    capture: Option<CaptureResult>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SurfaceRequestReason {
    Lost,
    Replaced,
}

enum SurfaceState {
    Active(WindowSurface),
    Requested { request: SurfaceRequestId, reason: SurfaceRequestReason },
}

struct ActiveDevice {
    awaiting: Option<AwaitingFrame>,
    timer: Option<GpuTimer>,
    off_screen: OffScreen,
    renderer: Renderer,
    surface: SurfaceState,
    window_format: wgpu::TextureFormat,
    in_flight: InFlight,
    gpu: Gpu,
}

impl ActiveDevice {
    fn new(
        instance: &wgpu::Instance,
        raw_surface: wgpu::Surface<'static>,
        generation: DeviceGeneration,
        pipeline_cache_dir: Option<&Path>,
        #[cfg(debug_assertions)] last_working: Option<Sources>,
        #[cfg(debug_assertions)] wake: WakeMain,
    ) -> Result<(Self, AdapterSummary), String> {
        let gpu =
            Gpu::new(instance, &raw_surface, generation).map_err(|error| error.to_string())?;
        let adapter = gpu.summary(&raw_surface);
        let surface = WindowSurface::new(raw_surface, &gpu).map_err(|error| error.to_string())?;
        let window_format = surface.format();
        let renderer = Renderer::new(
            &gpu,
            pipeline_cache_dir,
            #[cfg(debug_assertions)]
            last_working,
            #[cfg(debug_assertions)]
            wake,
        );
        let timer = GpuTimer::new(&gpu);
        let active = Self {
            awaiting: None,
            timer,
            off_screen: OffScreen::default(),
            renderer,
            surface: SurfaceState::Active(surface),
            window_format,
            in_flight: InFlight::default(),
            gpu,
        };
        Ok((active, adapter))
    }

    fn discard_awaiting(&mut self) {
        if let Some(AwaitingFrame::Window { image, .. }) = self.awaiting.take()
            && let SurfaceState::Active(surface) = &mut self.surface
        {
            surface.discard(image);
        }
    }

    fn teardown(mut self) -> Option<SurfaceRequestId> {
        self.discard_awaiting();
        let pending = match &self.surface {
            SurfaceState::Requested { request, .. } => Some(*request),
            SurfaceState::Active(_) => None,
        };
        drop(self);
        pending
    }

    fn no_gpu(&self) -> GpuFrame {
        match self.timer {
            None => GpuFrame::Unavailable,
            Some(_) => GpuFrame::Missing,
        }
    }

    fn present_mode(&self) -> Option<wgpu::PresentMode> {
        match &self.surface {
            SurfaceState::Active(surface) => surface.present_mode(),
            SurfaceState::Requested { .. } => None,
        }
    }

    fn off_screen_target(&mut self, size: SurfaceSize) -> Result<Target, NotReady> {
        let (memory, last_submitted) = self.renderer.memory_mut();
        self.off_screen
            .texture(&self.gpu, memory, last_submitted, size, self.window_format)
            .map(Target::OffScreen)
            .map_err(|error| {
                warn!(%error, "the off-screen target couldn't be created");
                NotReady::OffScreenFailed
            })
    }

    fn acquire(
        &mut self,
        size: SurfaceSize,
        vsync: bool,
        next_request: &mut SurfaceRequestId,
        outbox: &Outbox,
    ) -> Result<Result<Image, NotReady>, Stop> {
        profiler::wait!("Surface.Acquire");
        let SurfaceState::Active(surface) = &mut self.surface else {
            return Ok(Err(NotReady::NoSurface));
        };
        Ok(match surface.acquire(&self.gpu, size, vsync) {
            Acquired::Image(image) => Ok(image),
            Acquired::NotReady(reason) => Err(reason),
            Acquired::DeviceLost => Err(NotReady::DeviceLost),
            Acquired::SurfaceLost => {
                self.request_surface(SurfaceRequestReason::Lost, next_request, outbox)?;
                Err(NotReady::NoSurface)
            }
            Acquired::ReplaceSurface => {
                self.request_surface(SurfaceRequestReason::Replaced, next_request, outbox)?;
                Err(NotReady::NoSurface)
            }
            Acquired::Fatal(message) => return Err(Stop::Failed(message)),
        })
    }

    fn resized(
        &mut self,
        image: Image,
        size: SurfaceSize,
        vsync: bool,
        next_request: &mut SurfaceRequestId,
        outbox: &Outbox,
    ) -> Result<Result<Image, NotReady>, Stop> {
        let SurfaceState::Active(surface) = &mut self.surface else {
            return Err(Stop::Failed("a frame has an image but no surface".to_owned()));
        };
        if surface.fits(&image, size) {
            return Ok(Ok(image));
        }
        surface.discard(image);
        self.acquire(size, vsync, next_request, outbox)
    }

    fn request_surface(
        &mut self,
        reason: SurfaceRequestReason,
        next_request: &mut SurfaceRequestId,
        outbox: &Outbox,
    ) -> Result<(), Stop> {
        if matches!(self.surface, SurfaceState::Requested { .. }) {
            return Ok(());
        }
        let request = *next_request;
        *next_request = request.next();
        self.surface = SurfaceState::Requested { request, reason };
        outbox.send(FromRender::SurfaceRequest(request))
    }
}

impl Drop for ActiveDevice {
    fn drop(&mut self) {
        self.discard_awaiting();
    }
}

enum LoopState {
    Active(Box<ActiveDevice>),
    Recovering { surface_request: SurfaceRequestId },
}

struct RenderLoop<O: Overlay> {
    overlay: OverlayHost<O>,
    profiler_window: ProfilerWindow<O>,
    state: LoopState,
    instance: wgpu::Instance,
    pipeline_cache_dir: Option<PathBuf>,
    outbox: Outbox,
    closing: Arc<AtomicBool>,
    next_request: SurfaceRequestId,
    generation: DeviceGeneration,
    recovery: RecoveryBudget,
    environment: Option<Arc<EnvironmentMap>>,
    #[cfg(debug_assertions)]
    working_sources: Option<Sources>,
    #[cfg(debug_assertions)]
    shader_reload_paused: bool,
}

impl<O: Overlay> RenderLoop<O> {
    fn handle(&mut self, message: ToRender<O>) -> Result<(), Stop> {
        match message {
            ToRender::Begin(begin) => self.begin(begin),
            ToRender::Frame(frame) => self.draw(*frame),
            ToRender::Skip { frame, generation } => self.skip(frame, generation),
            ToRender::Surface(reply) => self.surface_arrived(reply),
            ToRender::SetEnvironment(environment) => {
                self.environment = environment.clone();
                if let LoopState::Active(active) = &mut self.state {
                    active.renderer.set_environment(environment);
                }
                Ok(())
            }
            ToRender::SimulateDeviceLoss => self.simulate_device_loss(),
            #[cfg(debug_assertions)]
            ToRender::SetShaderReloadPaused(paused) => {
                self.shader_reload_paused = paused;
                if let LoopState::Active(active) = &mut self.state {
                    active.renderer.set_shader_reload_paused(paused);
                }
                Ok(())
            }
            #[cfg(debug_assertions)]
            ToRender::CheckShaders => self.check_shaders(),
        }
    }

    #[cfg(debug_assertions)]
    fn check_shaders(&mut self) -> Result<(), Stop> {
        let LoopState::Active(active) = &mut self.state else {
            return self.outbox.send(FromRender::ShaderCheck(ShaderCheck {
                result: Err(ShaderCheckError::DeviceLost(
                    "the GPU device is recovering".to_owned(),
                )),
                draw_error: None,
            }));
        };
        if let Some(result) = active.renderer.start_shader_check() {
            let draw_error = active.renderer.error().map(str::to_owned);
            return self.outbox.send(FromRender::ShaderCheck(ShaderCheck { result, draw_error }));
        }
        Ok(())
    }

    fn begin(&mut self, begin: Begin) -> Result<(), Stop> {
        let LoopState::Active(active) = &mut self.state else {
            return self.outbox.send(FromRender::Ready(Ready {
                frame: begin.frame,
                generation: begin.generation,
                result: Err(NotReady::DeviceLost),
            }));
        };
        if begin.generation != active.gpu.generation {
            return self.outbox.send(FromRender::Ready(Ready {
                frame: begin.frame,
                generation: begin.generation,
                result: Err(NotReady::OldGeneration),
            }));
        }
        if active.awaiting.is_some() {
            return Err(Stop::Failed("a frame began before the last one was answered".to_owned()));
        }
        let prepared =
            prepare_frame(active, begin, &self.closing, &mut self.next_request, &self.outbox)?;
        match prepared {
            Ok(Some(image)) => {
                active.awaiting = Some(AwaitingFrame::Window { frame: begin.frame, image });
                self.outbox.send(FromRender::Ready(Ready {
                    frame: begin.frame,
                    generation: begin.generation,
                    result: Ok(()),
                }))
            }
            Ok(None) => {
                active.awaiting = Some(AwaitingFrame::OffScreen { frame: begin.frame });
                self.outbox.send(FromRender::Ready(Ready {
                    frame: begin.frame,
                    generation: begin.generation,
                    result: Ok(()),
                }))
            }
            Err(NotReady::DeviceLost) => {
                self.outbox.send(FromRender::Ready(Ready {
                    frame: begin.frame,
                    generation: begin.generation,
                    result: Err(NotReady::DeviceLost),
                }))?;
                self.begin_recovery(Instant::now())
            }
            Err(reason) => {
                active.awaiting = Some(AwaitingFrame::NotReady { frame: begin.frame });
                self.outbox.send(FromRender::Ready(Ready {
                    frame: begin.frame,
                    generation: begin.generation,
                    result: Err(reason),
                }))
            }
        }
    }

    fn draw(&mut self, mut frame: Frame<O>) -> Result<(), Stop> {
        let matches_active = matches!(
            &self.state,
            LoopState::Active(active) if frame.generation == active.gpu.generation
        );
        if !matches_active {
            return self.drop_frame_on_loss(frame);
        }
        let LoopState::Active(active) = &mut self.state else {
            return self.drop_frame_on_loss(frame);
        };
        let (expected, image) = match active.awaiting.take() {
            Some(AwaitingFrame::Window { frame, image }) => (frame, Some(image)),
            Some(AwaitingFrame::OffScreen { frame }) => (frame, None),
            Some(AwaitingFrame::NotReady { .. }) | None => {
                return Err(Stop::Failed("a frame arrived without an image".to_owned()));
            }
        };
        if expected != frame.frame {
            return Err(Stop::Failed("a frame arrived for the wrong image".to_owned()));
        }
        let update = mem::replace(&mut frame.profiler_window, ProfilerWindowUpdate::Keep);
        let mut window_error = None;
        let window_frame =
            self.profiler_window.update(&active.gpu, update).unwrap_or_else(|error| {
                window_error = Some(error);
                None
            });
        let target = match image {
            Some(image) => active
                .resized(image, frame.size, frame.vsync, &mut self.next_request, &self.outbox)?
                .map(Target::Window),
            None => active.off_screen_target(frame.size),
        };
        let scene_update = frame.scene.take();
        let target = match target {
            Ok(target) => target,
            Err(reason) => {
                let overlay = self.overlay.record(&frame.overlay).err();
                let (scene, uploads) = if reason == NotReady::DeviceLost {
                    (None, UploadProgress::default())
                } else {
                    active.renderer.update_scene(&active.gpu, frame.frame, scene_update)
                };
                let capture = frame.capture.as_ref().map(|request| CaptureResult {
                    id: request.id,
                    result: Err(if reason == NotReady::DeviceLost {
                        CaptureError::DeviceLost
                    } else {
                        CaptureError::FrameNotDrawn(reason)
                    }),
                });
                let rendered = Rendered { scene, uploads, overlay, gpu: active.no_gpu(), capture };
                let window = window_outcome(window_error, false);
                return self.finish(frame.frame, FrameOutcome::NotShown(reason), rendered, window);
            }
        };
        let window_image = window_frame.as_ref().and_then(|window_frame| {
            self.profiler_window.acquire(&active.gpu, window_frame.size).unwrap_or_else(|error| {
                window_error.get_or_insert(error);
                None
            })
        });
        let (rendered, window_image) = {
            profiler::scope!("RenderLoop", rendering);
            let (scene, uploads) =
                active.renderer.update_scene(&active.gpu, frame.frame, scene_update);
            let texture = target.texture();
            render_frame(
                active,
                &mut self.overlay,
                &mut self.profiler_window,
                &frame,
                scene,
                uploads,
                texture,
                window_frame.as_ref(),
                window_image,
                &mut window_error,
            )
        };
        let outcome = match target {
            Target::Window(image) => {
                let SurfaceState::Active(surface) = &mut active.surface else {
                    return Err(Stop::Failed("a frame was drawn without a surface".to_owned()));
                };
                {
                    profiler::wait!("Surface.Present");
                    surface.present(&active.gpu.queue, image);
                }
                let (memory, last_submitted) = active.renderer.memory_mut();
                active.off_screen.release(memory, last_submitted);
                FrameOutcome::Presented(Instant::now())
            }
            Target::OffScreen(_) => FrameOutcome::OffScreen,
        };
        let window_presented = window_image.is_some();
        if let Some(window_image) = window_image {
            self.profiler_window.present(&active.gpu.queue, window_image);
        }
        let window = window_outcome(window_error, window_presented);
        self.finish(frame.frame, outcome, rendered, window)
    }

    fn drop_frame_on_loss(&mut self, frame: Frame<O>) -> Result<(), Stop> {
        let overlay = self.overlay.record(&frame.overlay).err();
        let window_error = match &frame.profiler_window {
            ProfilerWindowUpdate::Draw(window_frame) => {
                self.profiler_window.record_overlay(window_frame).err()
            }
            ProfilerWindowUpdate::Keep
            | ProfilerWindowUpdate::Open(_)
            | ProfilerWindowUpdate::Close => None,
        };
        let capture = frame
            .capture
            .map(|request| CaptureResult { id: request.id, result: Err(CaptureError::DeviceLost) });
        self.outbox.send(FromRender::FrameDone(Box::new(FrameDone {
            frame: frame.frame,
            outcome: FrameOutcome::NotShown(NotReady::DeviceLost),
            present_mode: None,
            scene: None,
            uploads: UploadProgress::default(),
            overlay,
            draw_error: None,
            profiler_window: window_outcome(window_error, false),
            profile: RenderProfile {
                render: profiler::end_frame(),
                gpu: GpuFrame::Missing,
                gpu_results: Vec::new(),
                vram: Vram::default(),
            },
            resources: None,
        })))?;
        if let Some(capture) = capture {
            self.outbox.send(FromRender::CaptureDone(capture))?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        frame: FrameId,
        outcome: FrameOutcome,
        rendered: Rendered,
        window: ProfilerWindowOutcome,
    ) -> Result<(), Stop> {
        let LoopState::Active(active) = &mut self.state else {
            return Ok(());
        };
        active.gpu.poll_now();
        let lost =
            outcome == FrameOutcome::NotShown(NotReady::DeviceLost) || active.gpu.lost.is_lost();
        let capture = rendered.capture.or_else(|| {
            if lost {
                active.renderer.cancel_capture_on_loss()
            } else {
                active.renderer.poll_capture()
            }
        });
        let mut gpu_results = Vec::new();
        if !lost && let Some(timer) = &mut active.timer {
            timer.collect(&active.gpu, &mut gpu_results);
        }
        let draw_error = active.renderer.error().map(str::to_owned);
        let present_mode = active.present_mode();
        self.outbox.send(FromRender::FrameDone(Box::new(FrameDone {
            frame,
            outcome,
            present_mode,
            scene: rendered.scene,
            uploads: rendered.uploads,
            overlay: rendered.overlay,
            draw_error,
            profiler_window: window,
            profile: RenderProfile {
                render: profiler::end_frame(),
                gpu: rendered.gpu,
                gpu_results,
                vram: active.renderer.vram(),
            },
            resources: Some(active.renderer.resources()),
        })))?;
        if let Some(capture) = capture {
            self.outbox.send(FromRender::CaptureDone(capture))?;
        }
        if lost {
            self.begin_recovery(Instant::now())?;
        }
        Ok(())
    }

    fn has_pending_work(&self) -> bool {
        let LoopState::Active(active) = &self.state else {
            return false;
        };
        #[cfg(debug_assertions)]
        if active.renderer.has_pending_shader_check() {
            return true;
        }
        active.renderer.has_pending_capture()
    }

    fn poll_pending(&mut self) -> Result<(), Stop> {
        #[cfg(debug_assertions)]
        self.poll_shader_check()?;
        self.poll_capture()
    }

    #[cfg(debug_assertions)]
    fn poll_shader_check(&mut self) -> Result<(), Stop> {
        let LoopState::Active(active) = &mut self.state else {
            return Ok(());
        };
        if let Some(result) = active.renderer.poll_shader_check() {
            let draw_error = active.renderer.error().map(str::to_owned);
            self.outbox.send(FromRender::ShaderCheck(ShaderCheck { result, draw_error }))?;
        }
        Ok(())
    }

    fn poll_capture(&mut self) -> Result<(), Stop> {
        let LoopState::Active(active) = &mut self.state else {
            return Ok(());
        };
        if !active.renderer.has_pending_capture() {
            return Ok(());
        }
        active.gpu.poll_now();
        if active.gpu.lost.is_lost() {
            return self.begin_recovery(Instant::now());
        }
        if let Some(capture) = active.renderer.poll_capture() {
            self.outbox.send(FromRender::CaptureDone(capture))?;
        }
        Ok(())
    }

    fn skip(&mut self, frame: FrameId, generation: DeviceGeneration) -> Result<(), Stop> {
        let LoopState::Active(active) = &mut self.state else {
            drop(profiler::end_frame());
            return Ok(());
        };
        if generation != active.gpu.generation {
            drop(profiler::end_frame());
            return Ok(());
        }
        let Some(awaiting) = active.awaiting.take() else {
            return Err(Stop::Failed("a frame was skipped that wasn't ready".to_owned()));
        };
        if awaiting.frame() != frame {
            return Err(Stop::Failed("the wrong frame was skipped".to_owned()));
        }
        drop(profiler::end_frame());
        if let (SurfaceState::Active(surface), AwaitingFrame::Window { image, .. }) =
            (&mut active.surface, awaiting)
        {
            surface.discard(image);
        }
        Ok(())
    }

    fn surface_arrived(&mut self, reply: SurfaceReply) -> Result<(), Stop> {
        match &mut self.state {
            LoopState::Recovering { surface_request } => {
                if *surface_request != reply.request {
                    debug!("ignoring a stale window surface reply during recovery");
                    return Ok(());
                }
                self.attempt_recovery(reply, Instant::now())
            }
            LoopState::Active(active) => {
                let SurfaceState::Requested { request, reason } = active.surface else {
                    return Err(Stop::Failed(
                        "a window surface arrived that wasn't requested".to_owned(),
                    ));
                };
                if request != reply.request {
                    return Err(Stop::Failed(
                        "a window surface arrived that wasn't requested".to_owned(),
                    ));
                }
                let surface = reply.surface.map_err(|error| {
                    Stop::Failed(format!("a new window surface failed: {error}"))
                })?;
                if active.gpu.lost.is_lost() {
                    drop(surface);
                    return self.begin_recovery(Instant::now());
                }
                let mut surface = WindowSurface::new(surface, &active.gpu)
                    .map_err(|error| Stop::Failed(error.to_string()))?;
                active.window_format = surface.format();
                if reason == SurfaceRequestReason::Replaced {
                    surface.mark_replaced();
                }
                active.surface = SurfaceState::Active(surface);
                Ok(())
            }
        }
    }

    fn simulate_device_loss(&mut self) -> Result<(), Stop> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        let LoopState::Active(active) = &mut self.state else {
            return Ok(());
        };
        active.gpu.lost.set("simulated device loss".to_owned());
        active.discard_awaiting();
        active.gpu.device.destroy();
        self.begin_recovery(Instant::now())
    }

    fn begin_recovery(&mut self, now: Instant) -> Result<(), Stop> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        if !matches!(self.state, LoopState::Active(_)) {
            return Ok(());
        }
        let LoopState::Active(mut active) = mem::replace(
            &mut self.state,
            LoopState::Recovering { surface_request: self.next_request },
        ) else {
            return Ok(());
        };
        let generation = active.gpu.generation;
        let reason = active.gpu.lost.reason();
        let capture = active.renderer.cancel_capture_on_loss();
        #[cfg(debug_assertions)]
        let pending_shader_check = active.renderer.has_pending_shader_check();
        #[cfg(debug_assertions)]
        if let Some(sources) = active.renderer.working_sources() {
            self.working_sources = Some(sources);
        }
        self.profiler_window.device_lost();
        self.overlay.device_lost();
        let pending_request = active.teardown();
        if let Some(capture) = capture {
            self.outbox.send(FromRender::CaptureDone(capture))?;
        }
        #[cfg(debug_assertions)]
        if pending_shader_check {
            self.outbox.send(FromRender::ShaderCheck(ShaderCheck {
                result: Err(ShaderCheckError::DeviceLost("the GPU device was lost".to_owned())),
                draw_error: None,
            }))?;
        }
        if !self.recovery.record_failure(now) {
            self.outbox.send(FromRender::DeviceLost { generation, reason: reason.clone() })?;
            return Err(Stop::Failed(format!(
                "the GPU device was lost {MAX_RECOVERY_FAILURES} times within 60 seconds: {reason}"
            )));
        }
        warn!(generation = generation.get(), %reason, "GPU device lost, starting recovery");
        self.outbox.send(FromRender::DeviceRecovering { generation, reason })?;
        let surface_request = match pending_request {
            Some(request) => request,
            None => {
                let request = self.next_request;
                self.next_request = request.next();
                self.outbox.send(FromRender::SurfaceRequest(request))?;
                request
            }
        };
        self.state = LoopState::Recovering { surface_request };
        Ok(())
    }

    fn attempt_recovery(&mut self, reply: SurfaceReply, now: Instant) -> Result<(), Stop> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        let surface = match reply.surface {
            Ok(surface) => surface,
            Err(error) => {
                return self.recovery_failed(
                    format!("creating a new window surface failed: {error}"),
                    now,
                );
            }
        };
        let generation = self.generation.next();
        self.generation = generation;
        let (active, adapter) = match ActiveDevice::new(
            &self.instance,
            surface,
            generation,
            self.pipeline_cache_dir.as_deref(),
            #[cfg(debug_assertions)]
            self.working_sources.clone(),
            #[cfg(debug_assertions)]
            Arc::clone(&self.outbox.wake),
        ) {
            Ok(created) => created,
            Err(reason) => return self.recovery_failed(reason, now),
        };
        if active.gpu.lost.is_lost() {
            let reason = active.gpu.lost.reason();
            drop(active);
            return self.recovery_failed(reason, now);
        }
        let capabilities = active.gpu.capabilities;
        self.state = LoopState::Active(Box::new(active));
        if let LoopState::Active(active) = &mut self.state {
            if let Some(environment) = &self.environment {
                active.renderer.set_environment(Some(Arc::clone(environment)));
            }
            #[cfg(debug_assertions)]
            active.renderer.set_shader_reload_paused(self.shader_reload_paused);
        }
        info!(generation = generation.get(), "GPU device recovered");
        self.outbox.send(FromRender::DeviceReady { generation, adapter, capabilities })
    }

    fn recovery_failed(&mut self, reason: String, now: Instant) -> Result<(), Stop> {
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        if !self.recovery.record_failure(now) {
            self.outbox.send(FromRender::DeviceLost {
                generation: self.generation,
                reason: reason.clone(),
            })?;
            return Err(Stop::Failed(format!(
                "GPU recovery failed {MAX_RECOVERY_FAILURES} times within 60 seconds: {reason}"
            )));
        }
        warn!(%reason, "GPU recovery attempt failed, retrying");
        let request = self.next_request;
        self.next_request = request.next();
        self.state = LoopState::Recovering { surface_request: request };
        self.outbox.send(FromRender::SurfaceRequest(request))
    }

    fn save_pipeline_cache_on_exit(&mut self) {
        if let LoopState::Active(active) = &mut self.state {
            active.renderer.save_pipeline_cache_on_exit();
        }
    }
}

fn prepare_frame(
    active: &mut ActiveDevice,
    begin: Begin,
    closing: &AtomicBool,
    next_request: &mut SurfaceRequestId,
    outbox: &Outbox,
) -> Result<Result<Option<Image>, NotReady>, Stop> {
    if active.gpu.lost.is_lost() {
        return Ok(Err(NotReady::DeviceLost));
    }
    let slot = {
        profiler::wait!("WaitForGpu");
        active.in_flight.wait_for_slot(&active.gpu, closing)
    };
    match slot {
        Ok(()) => {}
        Err(SlotError::Closing) => return Err(Stop::Closed),
        Err(SlotError::DeviceLost) => return Ok(Err(NotReady::DeviceLost)),
        Err(SlotError::Poll(error)) => {
            return Err(Stop::Failed(format!("waiting for the GPU failed: {error}")));
        }
    }
    match begin.output {
        Output::Window => {
            Ok(active.acquire(begin.size, begin.vsync, next_request, outbox)?.map(Some))
        }
        Output::OffScreen => Ok(Ok(None)),
    }
}

#[expect(clippy::too_many_arguments)]
fn render_frame<O: Overlay>(
    active: &mut ActiveDevice,
    overlay_host: &mut OverlayHost<O>,
    profiler_window: &mut ProfilerWindow<O>,
    frame: &Frame<O>,
    scene: Option<Result<(), SceneError>>,
    uploads: UploadProgress,
    texture: &wgpu::Texture,
    window_frame: Option<&ProfilerWindowFrame<O::Frame>>,
    window_image: Option<Image>,
    window_error: &mut Option<ProfilerWindowError>,
) -> (Rendered, Option<Image>) {
    let mut overlay = overlay_host.record(&frame.overlay).err();
    active.renderer.prepare(&active.gpu);
    let target = DrawTarget {
        texture,
        camera: &frame.camera,
        settings: &frame.settings,
        environment: &frame.environment,
        render_size: frame.render_size,
        delta_seconds: frame.delta_seconds,
        simulation_delta_seconds: frame.simulation_delta_seconds,
        reset_exposure: frame.reset_exposure,
    };
    let mut queries = active.timer.as_mut().and_then(GpuTimer::begin);
    let (mut encoder, mut capture) = active.renderer.record(
        &active.gpu,
        &target,
        frame.frame,
        queries.as_mut(),
        frame.capture.as_ref(),
    );
    if overlay.is_none() {
        overlay = draw_overlay(
            active,
            overlay_host,
            &target,
            frame.frame,
            &frame.overlay,
            frame.capture.as_ref(),
            &mut capture,
            &mut encoder,
            queries.as_mut(),
        );
    }
    let (mut window_encoder, window_image) = match window_frame.zip(window_image) {
        Some((window_frame, window_image)) => {
            let (memory, last_submitted) = active.renderer.memory_mut();
            let recorded = profiler_window.record(
                &active.gpu,
                window_frame,
                window_image,
                queries.as_mut(),
                memory,
                last_submitted,
            );
            match recorded {
                Ok((encoder, image)) => (Some(encoder), Some(image)),
                Err(error) => {
                    window_error.get_or_insert(error);
                    (None, None)
                }
            }
        }
        None => (None, None),
    };
    let gpu = match (&mut active.timer, queries) {
        (Some(timer), Some(queries)) => {
            let last = window_encoder.as_mut().unwrap_or(&mut encoder);
            timer.resolve(last, frame.frame, queries)
        }
        _ => active.no_gpu(),
    };
    {
        profiler::scope!("RenderLoop.Submit");
        let index = active.renderer.submit(&active.gpu, iter::once(encoder).chain(window_encoder));
        active.in_flight.submitted(index);
    }
    active.renderer.save_pipeline_cache_after_frame();
    if let Err(error) = overlay_host.finish(&frame.overlay) {
        overlay.get_or_insert(error);
    }
    if let Some(window_frame) = window_frame
        && let Err(error) = profiler_window.finish(window_frame)
    {
        window_error.get_or_insert(error);
    }
    (Rendered { scene, uploads, overlay, gpu, capture }, window_image)
}

#[expect(clippy::too_many_arguments)]
fn draw_overlay<O: Overlay>(
    active: &mut ActiveDevice,
    overlay_host: &mut OverlayHost<O>,
    target: &DrawTarget<'_>,
    frame_id: FrameId,
    frame: &O::Frame,
    capture_request: Option<&CaptureRequest>,
    capture_result: &mut Option<CaptureResult>,
    encoder: &mut wgpu::CommandEncoder,
    mut queries: Option<&mut FrameQueries>,
) -> Option<OverlayError> {
    let pass = OverlayPass {
        texture: target.texture,
        load: wgpu::LoadOp::Load,
        marker: profiler::marker!("OverlayPass", ui),
    };
    let (memory, last_submitted) = active.renderer.memory_mut();
    let result = overlay_host.draw(
        &active.gpu,
        encoder,
        pass,
        frame,
        queries.as_deref_mut(),
        memory,
        last_submitted,
    );
    match result {
        Ok(()) => None,
        Err(error) => {
            if let Some(queries) = queries.as_deref_mut() {
                queries.clear();
            }
            let retry_capture =
                active.renderer.discard_prepared_capture().then_some(capture_request).flatten();
            let (rebuilt, immediate) =
                active.renderer.record(&active.gpu, target, frame_id, queries, retry_capture);
            *encoder = rebuilt;
            if immediate.is_some() {
                *capture_result = immediate;
            }
            Some(error)
        }
    }
}

fn run<O: Overlay>(
    start: RenderStart,
    (overlay, profiler_window_overlay): (O, O),
    receiver: &Receiver<ToRender<O>>,
    outbox: Outbox,
    closing: Arc<AtomicBool>,
) -> Result<(), Stop> {
    let generation = DeviceGeneration::FIRST;
    profiler::frame_thread();
    let (active, adapter) = ActiveDevice::new(
        &start.instance,
        start.surface,
        generation,
        start.pipeline_cache_dir.as_deref(),
        #[cfg(debug_assertions)]
        None,
        #[cfg(debug_assertions)]
        Arc::clone(&outbox.wake),
    )
    .map_err(Stop::Failed)?;
    let capabilities = active.gpu.capabilities;
    #[cfg(debug_assertions)]
    let working_sources = active.renderer.working_sources();
    outbox.send(FromRender::DeviceReady { generation, adapter, capabilities })?;
    let mut render_loop = RenderLoop {
        overlay: OverlayHost::new(overlay),
        profiler_window: ProfilerWindow::new(profiler_window_overlay),
        state: LoopState::Active(Box::new(active)),
        instance: start.instance,
        pipeline_cache_dir: start.pipeline_cache_dir,
        outbox,
        closing,
        next_request: SurfaceRequestId::FIRST,
        generation,
        recovery: RecoveryBudget::default(),
        environment: None,
        #[cfg(debug_assertions)]
        working_sources,
        #[cfg(debug_assertions)]
        shader_reload_paused: false,
    };
    loop {
        let message = if render_loop.has_pending_work() {
            match receiver.recv_timeout(CAPTURE_POLL_INTERVAL) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => {
                    render_loop.save_pipeline_cache_on_exit();
                    return Ok(());
                }
            }
        } else {
            let message = {
                profiler::wait!("WaitForMainThread");
                receiver.recv()
            };
            match message {
                Ok(message) => Some(message),
                Err(_) => {
                    render_loop.save_pipeline_cache_on_exit();
                    return Ok(());
                }
            }
        };
        if let Some(message) = message {
            render_loop.handle(message)?;
        }
        render_loop.poll_pending()?;
    }
}

fn window_outcome(error: Option<ProfilerWindowError>, presented: bool) -> ProfilerWindowOutcome {
    match (error, presented) {
        (Some(error), _) => ProfilerWindowOutcome::Failed(error),
        (None, true) => ProfilerWindowOutcome::Presented,
        (None, false) => ProfilerWindowOutcome::Idle,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_failures_within_window_allow_recovery_and_third_stops() {
        let start = Instant::now();
        let mut budget = RecoveryBudget::default();

        assert!(budget.record_failure(start));
        assert!(budget.record_failure(start + Duration::from_secs(30)));
        assert!(!budget.record_failure(start + Duration::from_secs(59)));
    }

    #[test]
    fn failures_older_than_window_expire() {
        let start = Instant::now();
        let mut budget = RecoveryBudget::default();

        assert!(budget.record_failure(start));
        assert!(budget.record_failure(start + Duration::from_secs(10)));
        assert!(budget.record_failure(start + RECOVERY_WINDOW));
        assert!(budget.record_failure(start + RECOVERY_WINDOW + Duration::from_secs(10)));
        assert!(!budget.record_failure(start + RECOVERY_WINDOW + Duration::from_secs(20)));
    }
}
