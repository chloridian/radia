use std::{
    mem,
    path::{Path, PathBuf},
    process,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use assets::{MetaPolicy, TimeOfDay};
use cvars::{Layer, Registry, Value};
use glam::{Vec2, Vec3};
use mcp::{
    CameraChange, CameraState, Change, EnvironmentState, Pending, Read, RenderSizeChange, Reply,
    Request, SavedViewState, SceneState, State, TimeOfDayState, ToolError,
};
use profiler::Profiler;
use render::{
    AdapterSummary, Begin, Camera, Capabilities, CloseOutcome, Clouds, DeviceGeneration,
    EnvironmentMap, Frame, FrameDone, FrameId, FrameOutcome, FromRender, NotReady, Output,
    ProfilerWindowUpdate, RENDER_SIDE, Ready, RenderSize, RenderStart, RenderThread,
    ResourcesSnapshot, SendFailure, SkyBodies, SurfaceReply, SurfaceSize, ThreadExit, ToRender,
    WakeMain, time_of_day_hours_at,
};
#[cfg(debug_assertions)]
use render::{ShaderCheck, ShaderCheckError};
use rfd::FileDialog;
use tracing::{debug, error, info, trace, warn};
use winit::{
    dpi::LogicalSize,
    event::WindowEvent,
    event_loop::ActiveEventLoop,
    window::{Window, WindowId},
};
use world::{MAX_DISTANCE, World};

#[cfg(debug_assertions)]
use crate::benchmark::SHADER_CHECK_LIMIT;
use crate::{
    Launch,
    benchmark::{
        BENCHMARK_FRAME_STEP_SECONDS, Benchmark, FrameAction, ReportContext, SavedState, StartError,
    },
    captures::Captures,
    environment::EnvironmentLoader,
    folder_picker::FolderPicker,
    frames::FrameClock,
    input::{Command, Input},
    loading::{
        FileEvent, Loader, OpenError, OpenId, OpenedScene, RequestError, SceneTarget, Ticket,
    },
    logs::LogBuffer,
    mcp_bridge::{self, McpBridge, SceneRequests},
    navigation::Navigation,
    scene, scene_environment,
    settings::{self, Saver, Settings},
    test_scenes::{
        correctness::{default, shadows},
        stress::culling,
    },
    ui::{
        EguiOverlay, FrameTarget, PanelAction, Panels, ProfilerWindow, ScenePickerState,
        TimeOfDayPanelState, Ui, UiFrame, show_panels,
    },
    views::{self, View},
};

const OFF_SCREEN_WIDTH: u32 = 1280;
const OFF_SCREEN_HEIGHT: u32 = 720;
const RENDER_CLOSE_LIMIT: Duration = Duration::from_secs(2);
const LOADING_OFF_SCREEN_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 30);
const DEFAULT_TIME_OF_DAY_HOURS: f32 = 12.0;
const DEFAULT_TIME_OF_DAY_TILT: f32 = 23.4;

#[derive(Clone, Copy)]
enum Idle {
    RenderThread(Instant),
    FrameLimit(Instant),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum TimeOfDayClock {
    Scene(TimeOfDay),
    Override { hours: f32, scale: f32, tilt: f32 },
}

impl TimeOfDayClock {
    fn resolve(self, unix_secs_utc: f64) -> (f32, f32, f32) {
        match self {
            Self::Scene(tod) => {
                (time_of_day_hours_at(unix_secs_utc, tod.scale), tod.scale, tod.tilt)
            }
            Self::Override { hours, scale, tilt } => (hours, scale, tilt),
        }
    }
}

#[cfg(debug_assertions)]
struct PendingStateCheck {
    pending: Pending,
    started: Instant,
}

pub struct Viewer {
    window: Arc<Window>,
    instance: wgpu::Instance,
    render: RenderThread<EguiOverlay>,
    frames: FrameClock,
    headless: bool,
    output: Output,
    last_size: Option<SurfaceSize>,
    shown: bool,
    ui: Ui,
    input: Input,
    navigation: Navigation,
    last_step: Option<Instant>,
    last_frame_instant: Option<Instant>,
    reset_exposure: bool,
    cvars: Registry<Settings>,
    saver: Option<Saver>,
    saved_revision: u64,
    overrides: Vec<(String, String)>,
    render_size: RenderSize,
    profiler: Profiler,
    profiler_window: ProfilerWindow,
    profiler_error: Option<String>,
    world: World,
    loader: Loader,
    environment: EnvironmentLoader,
    scene_celestial_bodies: SkyBodies,
    scene_default_time_of_day: Option<TimeOfDay>,
    scene_time_of_day: Option<TimeOfDayClock>,
    time_frozen: bool,
    frozen_time_of_day_hours: Option<f32>,
    last_nonzero_time_scale: f32,
    last_time_of_day_step: Option<Instant>,
    benchmark_saved_time_of_day: Option<Option<TimeOfDayClock>>,
    benchmark_saved_time_frozen: Option<(bool, Option<f32>)>,
    scene_picker: ScenePickerState,
    folder_picker: FolderPicker,
    wake: WakeMain,
    launch_open: Option<Ticket>,
    ui_list_ticket: Option<Ticket>,
    ui_open_ticket: Option<Ticket>,
    last_off_screen_begin: Option<Instant>,
    needs_device_frame: bool,
    draw_error: Option<String>,
    idle: Idle,
    mcp: McpBridge,
    scene_requests: SceneRequests,
    captures: Captures,
    logs: Arc<LogBuffer>,
    adapter: Option<AdapterSummary>,
    present_mode: Option<wgpu::PresentMode>,
    capabilities: Option<Capabilities>,
    device_generation: Option<DeviceGeneration>,
    device_recovering: bool,
    pending_device_loss: Option<(DeviceGeneration, Pending)>,
    #[cfg(debug_assertions)]
    pending_state_checks: Vec<PendingStateCheck>,
    #[cfg(debug_assertions)]
    shader_check_in_flight: bool,
    benchmark: Benchmark,
    last_frame: Option<u64>,
    last_resources: Option<ResourcesSnapshot>,
}

impl Viewer {
    pub fn start(
        event_loop: &ActiveEventLoop,
        wake: WakeMain,
        logs: Arc<LogBuffer>,
        launch: &Launch,
    ) -> anyhow::Result<Self> {
        let attributes = Window::default_attributes()
            .with_title("Radia")
            .with_visible(false)
            .with_inner_size(LogicalSize::new(1600.0, 900.0));
        let window = Arc::new(event_loop.create_window(attributes).context("creating the window")?);
        let instance = render::create_instance(Box::new(event_loop.owned_display_handle()));
        let surface =
            instance.create_surface(Arc::clone(&window)).context("creating the window surface")?;
        let meta_policy = if launch.headless { MetaPolicy::ReadOnly } else { MetaPolicy::Create };
        let mut loader = Loader::start(Arc::clone(&wake), launch.project.as_deref(), meta_policy)?;
        let mut cvars = settings::registry().context("building the console variables")?;
        let saver = if launch.headless { None } else { settings::open_user_file(&mut cvars) };
        let mut world = World::default();
        let mut launch_open = None;
        let launch_target = match (launch.scene.as_deref(), loader.project()) {
            (Some(value), _) => Some(SceneTarget::from_arg(value)),
            (None, Some(project)) => {
                Some(SceneTarget::Path(project.root().join(project.startup())))
            }
            (None, None) => None,
        };
        match launch_target {
            Some(target) => match loader.request_open(target.clone()) {
                Ok(ticket) => launch_open = Some(ticket),
                Err(error) => {
                    error!(?target, %error, "failed to request launch scene");
                    open_test_scene(&mut loader, &mut world)?;
                }
            },
            None => {
                open_test_scene(&mut loader, &mut world)?;
            }
        }
        let scene_picker = ScenePickerState {
            project_title: loader.project().map(|project| project.title().to_owned()),
            recent_projects: loader.recent_projects().to_vec(),
            ..ScenePickerState::default()
        };
        let navigation = initial_view(&loader.views(), &mut cvars);
        settings::apply_overrides(&mut cvars, &launch.cvars)?;
        let pipeline_cache_dir = assets::default_root().map(|root| root.join("pipelines"));
        let render = RenderThread::spawn(
            RenderStart { instance: instance.clone(), surface, pipeline_cache_dir },
            EguiOverlay::default(),
            EguiOverlay::default(),
            Arc::clone(&wake),
        )
        .context("starting the render thread")?;
        let captures = Captures::start(Arc::clone(&wake));
        let environment =
            EnvironmentLoader::start(Arc::clone(&wake)).context("starting environment loader")?;
        let mcp = McpBridge::start(Arc::clone(&wake), launch.mcp);
        Ok(Self {
            ui: Ui::new(&window),
            window,
            instance,
            render,
            frames: FrameClock::new(),
            headless: launch.headless,
            output: Output::Window,
            last_size: None,
            shown: false,
            input: Input::default(),
            navigation,
            last_step: None,
            last_frame_instant: None,
            reset_exposure: true,
            saved_revision: cvars.user_revision(),
            cvars,
            saver,
            overrides: launch.cvars.clone(),
            render_size: RenderSize::Window,
            profiler: Profiler::default(),
            profiler_window: ProfilerWindow::default(),
            profiler_error: None,
            world,
            loader,
            environment,
            scene_celestial_bodies: SkyBodies::DefaultSun,
            scene_default_time_of_day: None,
            scene_time_of_day: None,
            time_frozen: false,
            frozen_time_of_day_hours: None,
            last_nonzero_time_scale: 1.0,
            last_time_of_day_step: None,
            benchmark_saved_time_of_day: None,
            benchmark_saved_time_frozen: None,
            scene_picker,
            folder_picker: FolderPicker::default(),
            wake,
            launch_open,
            ui_list_ticket: None,
            ui_open_ticket: None,
            last_off_screen_begin: None,
            needs_device_frame: false,
            draw_error: None,
            idle: Idle::FrameLimit(Instant::now()),
            mcp,
            scene_requests: SceneRequests::default(),
            captures,
            logs,
            adapter: None,
            present_mode: None,
            capabilities: None,
            device_generation: None,
            device_recovering: false,
            pending_device_loss: None,
            #[cfg(debug_assertions)]
            pending_state_checks: Vec::new(),
            #[cfg(debug_assertions)]
            shader_check_in_flight: false,
            benchmark: Benchmark::default(),
            last_frame: None,
            last_resources: None,
        })
    }

    pub fn close(mut self, limit: Duration) -> (CloseOutcome, Arc<Window>) {
        let deadline = Instant::now() + limit;
        self.save_user_settings();
        if let Some(saver) = self.saver.take() {
            saver.close(deadline);
        }
        if let Some((_, pending)) = self.pending_device_loss.take() {
            pending.reply(Err(ToolError::Closed));
        }
        #[cfg(debug_assertions)]
        self.fail_state_checks(ToolError::Closed);
        self.loader.cancel_active();
        self.captures.cancel_pending();
        self.scene_requests.close();
        self.mcp.close();
        let render_limit =
            deadline.saturating_duration_since(Instant::now()).min(RENDER_CLOSE_LIMIT);
        let render_outcome = self.render.close(render_limit);
        self.profiler_window.clear_retiring();
        let capture_limit = deadline.saturating_duration_since(Instant::now());
        let capture_outcome = self.captures.close(capture_limit);
        let loader_limit = deadline.saturating_duration_since(Instant::now());
        self.loader.close(loader_limit);
        let environment_limit = deadline.saturating_duration_since(Instant::now());
        self.environment.close(environment_limit);
        let outcome = if render_outcome == CloseOutcome::TimedOut
            || capture_outcome == CloseOutcome::TimedOut
        {
            CloseOutcome::TimedOut
        } else {
            CloseOutcome::Stopped
        };
        (outcome, self.window)
    }

    pub fn wake_at(&self) -> Option<Instant> {
        let frame = self.target().and_then(|(output, _)| {
            if output == Output::OffScreen {
                if !self.needs_off_screen_frame()
                    || self.frames.is_waiting()
                    || self.device_generation.is_none()
                {
                    return None;
                }
                match (self.frames.wake_at(), self.loading_off_screen_wake_at()) {
                    (Some(clock), Some(loading)) => Some(clock.max(loading)),
                    (clock, loading) => clock.or(loading),
                }
            } else {
                self.frames.wake_at()
            }
        });
        #[cfg(debug_assertions)]
        let deadlines = [
            frame,
            self.benchmark.deadline(),
            self.captures.deadline(),
            self.pending_state_checks
                .iter()
                .map(|waiter| waiter.started + SHADER_CHECK_LIMIT)
                .min(),
        ];
        #[cfg(not(debug_assertions))]
        let deadlines = [frame];
        deadlines.into_iter().flatten().min()
    }

    pub fn window_event(&mut self, id: WindowId, event: &WindowEvent) {
        if self.profiler_window.owns(id) {
            if !self.benchmark.is_running() && self.profiler_window.window_event(event) {
                self.show_profiler(false);
            }
            return;
        }
        if !self.is_main(id) {
            return;
        }
        let command = self.input.window_event(
            &self.window,
            &mut self.ui,
            &mut self.navigation,
            event,
            self.benchmark.is_running(),
        );
        match command {
            Some(Command::TogglePanels) => {
                let panels = !self.cvars.settings().panels;
                self.set_user("ui.panels", Value::Bool(panels));
            }
            Some(Command::ToggleProfiler) => {
                self.show_profiler(!self.cvars.settings().profiler_window);
            }
            Some(Command::CancelBenchmark) => {
                if let Some(saved) = self.benchmark.cancel() {
                    self.restore_benchmark(saved);
                }
            }
            None => {}
        }
    }

    pub fn mouse_motion(&mut self, (x, y): (f64, f64)) {
        if self.benchmark.is_running() {
            return;
        }
        let height = self.window.inner_size().height as f32;
        let delta = Vec2::new(x as f32, y as f32);
        self.navigation.mouse_motion(delta, height, self.cvars.settings().fov_y());
    }

    pub fn begin(&mut self, event_loop: &ActiveEventLoop, now: Instant) -> Result<(), String> {
        #[cfg(debug_assertions)]
        self.check_shader_check_timeouts(now);
        let target = self.target();
        if self.benchmark.is_running()
            && !matches!(target, Some((Output::Window, _)))
            && let Some(saved) =
                self.benchmark.fail("the window was hidden or minimized".to_owned())
        {
            self.restore_benchmark(saved);
        }
        let wanted = self.cvars.settings().profiler_window && !self.headless;
        if let Err(error) = self.profiler_window.sync(event_loop, &self.instance, wanted) {
            warn!(%error, "the profiler window can't be shown");
            self.show_profiler(false);
            self.profiler_error = Some(error.to_string());
        }
        let Some((output, size)) = target else {
            return Ok(());
        };
        match output {
            Output::Window => self.last_size = Some(size),
            Output::OffScreen => {
                self.captures.check_window_hidden(self.frames.next_frame().get());
                if !self.needs_off_screen_frame() {
                    return Ok(());
                }
                if self.loading_off_screen_wake_at().is_some_and(|at| now < at) {
                    return Ok(());
                }
            }
        }
        let Some((frame, generation)) = self.frames.begin(now) else {
            return Ok(());
        };
        if output == Output::OffScreen {
            self.last_off_screen_begin = Some(now);
        }
        self.output = output;
        self.waited(Instant::now());
        let vsync = self.cvars.settings().vsync;
        let sent = self.send(ToRender::Begin(Begin { frame, generation, size, vsync, output }));
        self.idle();
        sent
    }

    pub fn pump(&mut self, now: Instant) -> Result<(), String> {
        #[cfg(debug_assertions)]
        self.check_shader_check_timeouts(now);
        self.loader.pump(&mut self.world);
        self.drain_scene_files();
        self.drain_folder_picker();
        self.drain_environment()?;
        while let Some(message) = self.render.receive() {
            match message {
                FromRender::DeviceReady { generation, adapter, capabilities } => {
                    info!(
                        generation = generation.get(),
                        adapter = %adapter.name,
                        backend = ?adapter.backend,
                        driver = %adapter.driver,
                        present_modes = ?adapter.present_modes,
                        wireframe = capabilities.wireframe,
                        timestamps = capabilities.timestamps,
                        "GPU ready"
                    );
                    let recovered = self.device_generation.is_some();
                    self.adapter = Some(adapter);
                    self.present_mode = None;
                    self.device_generation = Some(generation);
                    self.device_recovering = false;
                    self.capabilities = Some(capabilities);
                    self.frames.device_ready(generation);
                    self.needs_device_frame = true;
                    self.loader.device_ready(recovered, &mut self.world);
                    if let Some((lost_generation, pending)) = self.pending_device_loss.take() {
                        pending.reply(Ok(Reply::DeviceLossSimulated(lost_generation.get())));
                    }
                    if recovered
                        && self.cvars.settings().profiler_window
                        && !self.headless
                        && let Err(error) = self.profiler_window.device_ready(&self.instance)
                    {
                        warn!(%error, "the profiler window can't be recreated after device recovery");
                        self.show_profiler(false);
                        self.profiler_error = Some(error.to_string());
                    }
                }
                FromRender::DeviceRecovering { generation, reason } => {
                    warn!(
                        generation = generation.get(),
                        %reason,
                        "the GPU device was lost, recovering"
                    );
                    self.present_mode = None;
                    self.device_recovering = true;
                    self.frames.device_lost();
                    self.captures.device_lost();
                    #[cfg(debug_assertions)]
                    {
                        self.shader_check_in_flight = false;
                        self.fail_state_checks(ToolError::DeviceLost(
                            "the GPU device was lost".to_owned(),
                        ));
                    }
                    if let Some(saved) = self.benchmark.fail("the GPU device was lost".to_owned()) {
                        self.restore_benchmark(saved);
                    }
                    self.loader.device_recovering();
                    if let Some((_, pending)) = self.pending_device_loss.take() {
                        pending.reply(Ok(Reply::DeviceLossSimulated(generation.get())));
                    }
                }
                FromRender::Ready(ready) => self.ready(&ready, now)?,
                FromRender::FrameDone(done) => {
                    self.waited(Instant::now());
                    self.frame_done(*done, now);
                    self.idle();
                }
                FromRender::CaptureDone(result) => self.captures.gpu_done(result),
                FromRender::SurfaceRequest(request) => {
                    let surface = self
                        .instance
                        .create_surface(Arc::clone(&self.window))
                        .map_err(|error| error.to_string());
                    self.send(ToRender::Surface(SurfaceReply { request, surface }))?;
                }
                #[cfg(debug_assertions)]
                FromRender::ShaderCheck(check) => self.shader_check_done(check),
                FromRender::DeviceLost { generation, reason } => {
                    self.present_mode = None;
                    self.device_recovering = false;
                    self.frames.device_lost();
                    self.captures.device_lost();
                    #[cfg(debug_assertions)]
                    {
                        self.shader_check_in_flight = false;
                        self.fail_state_checks(ToolError::DeviceLost(reason.clone()));
                    }
                    if let Some(saved) = self.benchmark.fail("the GPU device was lost".to_owned()) {
                        self.restore_benchmark(saved);
                    }
                    if let Some((_, pending)) = self.pending_device_loss.take() {
                        pending.reply(Err(ToolError::DeviceLost(reason.clone())));
                    }
                    return Err(format!(
                        "the GPU device was lost (generation {}): {reason}",
                        generation.get()
                    ));
                }
            }
        }
        self.captures.poll();
        if self.pending_device_loss.as_ref().is_some_and(|(_, pending)| pending.is_abandoned()) {
            self.pending_device_loss = None;
        }
        {
            profiler::scope!("EditorLoop");
            let target = self.target();
            let window_visible = matches!(target, Some((Output::Window, _)));
            let off_screen = target.is_some_and(|(output, _)| output == Output::OffScreen);
            let next_frame = self.frames.next_frame().get();
            let benchmark_running = self.benchmark.is_running();
            let mut handler = McpHandler {
                world: &self.world,
                loader: &mut self.loader,
                environment: &mut self.environment,
                scene_requests: &mut self.scene_requests,
                profiler: &mut self.profiler,
                logs: &self.logs,
                resources: self.last_resources.as_ref(),
                captures: &mut self.captures,
                render: &self.render,
                navigation: &mut self.navigation,
                cvars: &mut self.cvars,
                render_size: &mut self.render_size,
                scene_time_of_day: &mut self.scene_time_of_day,
                time_frozen: &mut self.time_frozen,
                frozen_time_of_day_hours: &mut self.frozen_time_of_day_hours,
                last_time_of_day_step: &mut self.last_time_of_day_step,
                benchmark_saved_time_of_day: &mut self.benchmark_saved_time_of_day,
                benchmark_saved_time_frozen: &mut self.benchmark_saved_time_frozen,
                frames: &mut self.frames,
                last_step: &mut self.last_step,
                reset_exposure: &mut self.reset_exposure,
                needs_device_frame: &mut self.needs_device_frame,
                benchmark: &mut self.benchmark,
                capabilities: self.capabilities,
                draw_error: self.draw_error.as_deref(),
                last_frame: self.last_frame,
                device_generation: self.device_generation,
                device_recovering: self.device_recovering,
                pending_device_loss: &mut self.pending_device_loss,
                #[cfg(debug_assertions)]
                pending_state_checks: &mut self.pending_state_checks,
                #[cfg(debug_assertions)]
                shader_check_in_flight: &mut self.shader_check_in_flight,
                window_visible,
                off_screen,
                next_frame,
                #[cfg(debug_assertions)]
                now,
            };
            handler.resume_captures();
            self.mcp.answer(benchmark_running, |pending| handler.handle(pending));
        }
        match self.render.exited() {
            None => Ok(()),
            Some(ThreadExit::Finished) => Err("the render thread stopped".to_owned()),
            Some(ThreadExit::Failed(message)) => Err(message),
            Some(ThreadExit::Panicked) => Err("the render thread panicked".to_owned()),
        }
    }

    pub fn quit_requested(&self) -> bool {
        self.mcp.quit_requested()
    }

    pub fn is_main(&self, id: WindowId) -> bool {
        self.window.id() == id
    }

    fn ready(&mut self, ready: &Ready, now: Instant) -> Result<(), String> {
        if !self.frames.ready(ready, now) {
            return Err(format!("frame {} was ready, but wasn't requested", ready.frame.get()));
        }
        self.waited(Instant::now());
        let size = self.target().filter(|&(output, _)| output == self.output).map(|(_, size)| size);
        let (Ok(()), Some(size)) = (ready.result, size) else {
            if let Err(reason) = ready.result {
                debug!(frame = ready.frame.get(), ?reason, "frame not ready");
                self.show();
            }
            drop(profiler::end_frame());
            let sent =
                self.send(ToRender::Skip { frame: ready.frame, generation: ready.generation });
            self.idle();
            return sent;
        };
        let camera = {
            profiler::scope!("ViewerLoop");
            if let Some(camera) =
                self.benchmark.begin_frame(ready.frame, self.cvars.settings().fov_y())
            {
                camera
            } else {
                self.apply_mcp_changes(ready.frame);
                self.step_camera(now)
            }
        };
        let (overlay, profiler_window) = {
            profiler::scope!("EditorLoop");
            let overlay = self.run_ui(size);
            (overlay, self.update_profiler(ready.frame, now))
        };
        self.save_user_settings();
        let capture = if self.benchmark.is_running() {
            None
        } else {
            self.captures.take_gpu_request(ready.frame)
        };
        let scene = self.loader.next_update(ready.frame);
        self.needs_device_frame = false;
        self.advance_time_of_day(now);
        let mut environment = self.cvars.settings().environment;
        environment.celestial_bodies = self.scene_celestial_bodies;
        environment.clouds = self.world.clouds().map(|clouds| Clouds {
            coverage: clouds.coverage,
            density: clouds.density,
            wind_speed: clouds.wind_speed,
            shadow_strength: clouds.shadow_strength,
        });
        if let Some(clock) = self.scene_time_of_day {
            let (hours, _, tilt) =
                resolve_time_of_day(clock, self.frozen_time_of_day_hours, current_unix_secs_utc());
            scene_environment::apply_time_of_day(&mut environment, hours, tilt);
        }
        let delta_seconds = if self.benchmark.is_running() {
            self.last_frame_instant = Some(now);
            BENCHMARK_FRAME_STEP_SECONDS
        } else {
            let elapsed = self
                .last_frame_instant
                .map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32())
                .min(0.25);
            self.last_frame_instant = Some(now);
            elapsed
        };
        let simulation_delta_seconds = if self.benchmark.is_running() {
            BENCHMARK_FRAME_STEP_SECONDS
        } else if self.time_frozen {
            0.0
        } else {
            delta_seconds
        };
        let reset_exposure = mem::take(&mut self.reset_exposure);
        let frame = Frame {
            frame: ready.frame,
            generation: ready.generation,
            size,
            vsync: self.cvars.settings().vsync,
            camera,
            settings: self.cvars.settings().render,
            render_size: self.render_size,
            environment,
            delta_seconds,
            simulation_delta_seconds,
            reset_exposure,
            scene,
            overlay,
            profiler_window,
            capture,
        };
        self.profiler.sent(ready.frame.into(), profiler::end_frame(), now);
        let sent = self.send(ToRender::Frame(Box::new(frame)));
        self.idle();
        sent
    }

    fn run_ui(&mut self, size: SurfaceSize) -> UiFrame {
        let scene_status = self.loader.status();
        let views = self.loader.views();
        let time_of_day = self.scene_time_of_day.map_or(
            TimeOfDayPanelState {
                hours: DEFAULT_TIME_OF_DAY_HOURS,
                scale: 0.0,
                is_override: false,
                has_scene_clock: false,
            },
            |clock| {
                let (hours, scale, _) = resolve_time_of_day(
                    clock,
                    self.frozen_time_of_day_hours,
                    current_unix_secs_utc(),
                );
                TimeOfDayPanelState {
                    hours,
                    scale,
                    is_override: matches!(clock, TimeOfDayClock::Override { .. }),
                    has_scene_clock: self.scene_default_time_of_day.is_some(),
                }
            },
        );
        let panels = Panels {
            settings: self.cvars.settings(),
            speed: self.navigation.speed(),
            position: self.navigation.position(),
            draw_error: self.draw_error.as_deref(),
            world: &self.world,
            profiler: &self.profiler,
            profiler_error: self.profiler_error.as_deref(),
            mcp_error: self.mcp.error(),
            mcp_address: self.mcp.address(),
            scene_status: scene_status.as_ref(),
            environment: self.environment.ui_status(),
            time_of_day,
            views: &views,
            benchmark_running: self.benchmark.is_running(),
        };
        let mut output = None;
        let show = self.cvars.settings().panels;
        let picker = &mut self.scene_picker;
        let overlay = self.ui.run(&self.window, size, |ui| {
            if show {
                output = Some(show_panels(ui, &panels, picker));
            }
        });
        if let Some(output) = output {
            if output.settings.profiler_window && !self.cvars.settings().profiler_window {
                self.profiler_error = None;
            }
            if let Err(error) = self.cvars.set_changed(Layer::User, &output.settings) {
                warn!(%error, "the settings weren't changed");
            }
            self.frames.limit(self.cvars.settings().frame_limit());
            for action in output.actions {
                self.handle_panel_action(action);
            }
        }
        overlay
    }

    fn pick_project_folder(&mut self) {
        if self.benchmark.is_running() || self.folder_picker.is_open() {
            return;
        }
        let mut dialog = FileDialog::new().set_title("Open project").set_parent(&*self.window);
        if let Some(parent) = self.loader.project().and_then(|project| project.root().parent()) {
            dialog = dialog.set_directory(parent);
        }
        if let Err(error) = self.folder_picker.open(dialog, Arc::clone(&self.wake)) {
            error!(%error, "couldn't start the folder picker");
            self.scene_picker.open_error =
                Some(format!("Couldn't show the folder picker: {error}"));
        }
        self.scene_picker.picking_project = self.folder_picker.is_open();
    }

    fn drain_folder_picker(&mut self) {
        if let Some(path) = self.folder_picker.take_picked() {
            self.request_project(path);
        }
        self.scene_picker.picking_project = self.folder_picker.is_open();
    }

    fn request_project(&mut self, path: PathBuf) {
        self.scene_picker.open_error = None;
        if self.benchmark.is_running() {
            return;
        }
        match self.loader.request_open_project(path) {
            Ok(ticket) => self.ui_open_ticket = Some(ticket),
            Err(error) => self.scene_picker.open_error = Some(error.to_string()),
        }
    }

    fn handle_panel_action(&mut self, action: PanelAction) {
        match action {
            PanelAction::RefreshScenes => match self.loader.request_list() {
                Ok(ticket) => {
                    self.ui_list_ticket = Some(ticket);
                    self.scene_picker.list_error = None;
                }
                Err(error) => {
                    self.scene_picker.list_error = Some(error.to_string());
                }
            },
            PanelAction::OpenScene(target) => {
                self.scene_picker.open_error = None;
                if self.benchmark.is_running() {
                    return;
                }
                match self.loader.request_open(target) {
                    Ok(ticket) => self.ui_open_ticket = Some(ticket),
                    Err(error) => self.scene_picker.open_error = Some(error.to_string()),
                }
            }
            PanelAction::PickProject => self.pick_project_folder(),
            PanelAction::OpenProject(path) => self.request_project(path),
            PanelAction::ShowProjectFolder => {
                if let Some(project) = self.loader.project() {
                    open_in_file_manager(project.root());
                }
            }
            PanelAction::JumpToView(name) => {
                if self.benchmark.is_running() {
                    return;
                }
                if move_camera(
                    &mut self.navigation,
                    &mut self.cvars,
                    &self.loader.views(),
                    &CameraChange::View(name),
                )
                .is_ok()
                {
                    self.last_step = None;
                    self.reset_exposure = true;
                }
            }
            PanelAction::ClearEnvironment => {
                if self.benchmark.is_running() {
                    return;
                }
                self.environment.clear();
                self.send_environment_best_effort(None);
            }
            PanelAction::SetTimeOfDay { hours, scale } => {
                if self.benchmark.is_running() {
                    return;
                }
                if let Some(new_scale) = scale
                    && new_scale != 0.0
                {
                    self.last_nonzero_time_scale = new_scale;
                }
                match apply_time_of_day_change(
                    &mut self.scene_time_of_day,
                    &mut self.last_time_of_day_step,
                    self.time_frozen,
                    &mut self.frozen_time_of_day_hours,
                    hours,
                    scale,
                    current_unix_secs_utc(),
                ) {
                    Ok(()) => {
                        if hours.is_some() {
                            self.reset_exposure = true;
                        }
                    }
                    Err(error) => warn!(%error, "time of day wasn't changed"),
                }
            }
            PanelAction::ResumeTimeOfDay => {
                if self.benchmark.is_running() {
                    return;
                }
                let resume_scale = if self.last_nonzero_time_scale != 0.0 {
                    self.last_nonzero_time_scale
                } else {
                    self.scene_default_time_of_day
                        .map(|tod| tod.scale)
                        .filter(|&scale| scale != 0.0)
                        .unwrap_or(1.0)
                };
                if let Err(error) = apply_time_of_day_change(
                    &mut self.scene_time_of_day,
                    &mut self.last_time_of_day_step,
                    self.time_frozen,
                    &mut self.frozen_time_of_day_hours,
                    None,
                    Some(resume_scale),
                    current_unix_secs_utc(),
                ) {
                    warn!(%error, "time of day wasn't resumed");
                }
            }
            PanelAction::SyncTimeOfDay => {
                if self.benchmark.is_running() {
                    return;
                }
                if let Some(default_tod) = self.scene_default_time_of_day {
                    self.scene_time_of_day = Some(TimeOfDayClock::Scene(default_tod));
                    self.last_time_of_day_step = None;
                    self.reset_exposure = true;
                }
            }
            PanelAction::RestoreDefaults => self.restore_defaults(),
        }
    }

    fn restore_defaults(&mut self) {
        let current = *self.cvars.settings();
        let defaults = *self.cvars.defaults();
        let kept = [
            ("ui.panels", current.panels, defaults.panels),
            ("ui.profiler_window", current.profiler_window, defaults.profiler_window),
        ]
        .into_iter()
        .filter(|(_, current, default)| current != default)
        .map(|(name, current, _)| (name, Value::Bool(current)));
        let restored = self
            .cvars
            .clear(Layer::Session)
            .and_then(|()| self.cvars.clear(Layer::User))
            .and_then(|()| self.cvars.set(Layer::User, kept));
        if let Err(error) = restored {
            warn!(%error, "the default settings weren't restored");
        }
        self.frames.limit(self.cvars.settings().frame_limit());
    }

    fn idle(&mut self) {
        let now = Instant::now();
        self.idle =
            if self.frames.is_waiting() { Idle::RenderThread(now) } else { Idle::FrameLimit(now) };
    }

    fn waited(&self, until: Instant) {
        match self.idle {
            Idle::RenderThread(since) => profiler::span!("WaitForRenderThread", since, until),
            Idle::FrameLimit(since) => profiler::span!("WaitForFrameLimit", since, until),
        }
    }

    fn frame_done(&mut self, done: FrameDone, now: Instant) {
        trace!(frame = done.frame.get(), outcome = ?done.outcome, "frame done");
        self.loader.frame_done(done.frame, done.scene.as_ref(), done.uploads);
        self.scene_requests.finish_loads(self.loader.status().as_ref());
        self.ui.overlay_done(done.overlay);
        let device_lost = done.outcome == FrameOutcome::NotShown(NotReady::DeviceLost);
        if let Some(error) = self.profiler_window.done(done.frame, done.profiler_window)
            && !device_lost
        {
            warn!(%error, "the profiler window failed to draw");
            self.show_profiler(false);
            self.profiler_error = Some(error.to_string());
        }
        if !device_lost {
            self.draw_error = done.draw_error;
            if done.present_mode.is_some() {
                self.present_mode = done.present_mode;
            }
            if let Some(resources) = done.resources {
                self.last_resources = Some(resources);
            }
        }
        let presented = match done.outcome {
            FrameOutcome::Presented(at) => {
                self.show();
                self.last_frame = Some(done.frame.get());
                Some(at)
            }
            FrameOutcome::OffScreen => {
                self.last_frame = Some(done.frame.get());
                None
            }
            FrameOutcome::NotShown(_) => None,
        };
        let gpu_results =
            self.benchmark.needs_gpu_results().then(|| done.profile.gpu_results.clone());
        self.profiler.frame_done(done.frame.into(), presented, done.profile, now);
        if self.benchmark.is_running() {
            if let Some(results) = gpu_results.as_deref() {
                self.benchmark.apply_gpu_results(results);
            }
            if device_lost {
                if let Some(saved) = self.benchmark.fail("the GPU device was lost".to_owned()) {
                    self.restore_benchmark(saved);
                }
            } else if done.outcome == FrameOutcome::OffScreen {
                if let Some(saved) =
                    self.benchmark.fail("the window was hidden or minimized".to_owned())
                {
                    self.restore_benchmark(saved);
                }
            } else if matches!(done.outcome, FrameOutcome::Presented(_)) {
                let record = self
                    .profiler
                    .history()
                    .records()
                    .back()
                    .filter(|record| record.rendered == done.frame.into())
                    .cloned();
                let context = self.report_context();
                match self.benchmark.frame_presented(done.frame, record, &context) {
                    FrameAction::None => {}
                    FrameAction::StartRecording => self.profiler.set_recording(true),
                    FrameAction::StopRecording => self.profiler.set_recording(false),
                    FrameAction::Finished(saved) => self.restore_benchmark(saved),
                }
            }
        }
    }

    fn apply_mcp_changes(&mut self, frame: FrameId) {
        let (
            navigation,
            cvars,
            loader,
            render_size,
            scene_time_of_day,
            time_frozen,
            frozen_time_of_day_hours,
            last_time_of_day_step,
            reset_exposure,
        ) = (
            &mut self.navigation,
            &mut self.cvars,
            &self.loader,
            &mut self.render_size,
            &mut self.scene_time_of_day,
            &mut self.time_frozen,
            &mut self.frozen_time_of_day_hours,
            &mut self.last_time_of_day_step,
            &mut self.reset_exposure,
        );
        self.mcp.apply_changes(frame.get(), |change| match change {
            Change::Camera(camera) => {
                move_camera(navigation, cvars, &loader.views(), camera)?;
                *reset_exposure = true;
                Ok(())
            }
            Change::SetCVars(values) => cvars
                .set(
                    Layer::Session,
                    values.iter().map(|(name, value)| (name, mcp_bridge::cvar_value(value))),
                )
                .map_err(|error| error.to_string()),
            &Change::ResetCVars { user } => cvars
                .clear(Layer::Session)
                .and_then(|()| if user { cvars.clear(Layer::User) } else { Ok(()) })
                .map_err(|error| error.to_string()),
            &Change::RenderSize(size) => {
                *render_size = resolve_render_size_change(size)?;
                Ok(())
            }
            &Change::TimeOfDay { hours, scale } => {
                apply_time_of_day_change(
                    scene_time_of_day,
                    last_time_of_day_step,
                    *time_frozen,
                    frozen_time_of_day_hours,
                    hours,
                    scale,
                    current_unix_secs_utc(),
                )?;
                if hours.is_some() {
                    *reset_exposure = true;
                }
                Ok(())
            }
            &Change::SetTimeFrozen(frozen) => {
                apply_time_frozen_change(
                    time_frozen,
                    frozen_time_of_day_hours,
                    *scene_time_of_day,
                    last_time_of_day_step,
                    frozen,
                    current_unix_secs_utc(),
                );
                Ok(())
            }
        });
        self.frames.limit(self.cvars.settings().frame_limit());
    }

    fn save_user_settings(&mut self) {
        let revision = self.cvars.user_revision();
        if revision == self.saved_revision {
            return;
        }
        self.saved_revision = revision;
        if let Some(saver) = &self.saver {
            saver.submit(self.cvars.user_cfg());
        }
    }

    fn set_user(&mut self, name: &str, value: Value) {
        if let Err(error) = self.cvars.set(Layer::User, [(name, value)]) {
            warn!(%error, "the setting wasn't changed");
        }
        self.frames.limit(self.cvars.settings().frame_limit());
    }

    fn show_profiler(&mut self, open: bool) {
        if open {
            self.profiler_error = None;
        }
        self.set_user("ui.profiler_window", Value::Bool(open));
    }

    fn update_profiler(&mut self, frame: FrameId, now: Instant) -> ProfilerWindowUpdate<UiFrame> {
        let target = self.frame_target();
        let update = self.profiler_window.update(frame, now, &mut self.profiler, target);
        if self.profiler_window.take_close_request() {
            self.show_profiler(false);
        }
        update
    }

    fn frame_target(&self) -> FrameTarget {
        let settings = self.cvars.settings();
        let frame_limit =
            settings.frame_limit().map(|fps| Duration::from_secs_f64(1.0 / f64::from(fps.max(1))));
        let vsync = settings
            .vsync
            .then(|| {
                self.window.current_monitor().and_then(|monitor| monitor.refresh_rate_millihertz())
            })
            .flatten()
            .filter(|&millihertz| millihertz > 0)
            .map(|millihertz| Duration::from_secs_f64(1000.0 / f64::from(millihertz)));
        FrameTarget { frame_limit, vsync }
    }

    fn step_camera(&mut self, now: Instant) -> Camera {
        let elapsed =
            self.last_step.map_or(Duration::ZERO, |last| now.saturating_duration_since(last));
        self.last_step = Some(now);
        self.navigation.advance(elapsed);
        self.navigation.camera(self.cvars.settings().fov_y())
    }

    fn advance_time_of_day(&mut self, now: Instant) {
        if self.time_frozen && !self.benchmark.is_running() {
            self.last_time_of_day_step = None;
            return;
        }
        let Some(TimeOfDayClock::Override { hours, scale, .. }) = &mut self.scene_time_of_day
        else {
            self.last_time_of_day_step = None;
            return;
        };
        let dt = if self.benchmark.is_running() {
            BENCHMARK_FRAME_STEP_SECONDS
        } else {
            let elapsed = self
                .last_time_of_day_step
                .map_or(0.0, |last| now.saturating_duration_since(last).as_secs_f32())
                .min(0.25);
            self.last_time_of_day_step = Some(now);
            elapsed
        };
        if *scale != 0.0 && dt > 0.0 {
            *hours = (*hours + dt * *scale / 60.0).rem_euclid(24.0);
        }
    }

    fn target(&self) -> Option<(Output, SurfaceSize)> {
        if self.headless || (self.shown && self.window.is_minimized() == Some(true)) {
            let size =
                self.last_size.or_else(|| SurfaceSize::new(OFF_SCREEN_WIDTH, OFF_SCREEN_HEIGHT))?;
            return Some((Output::OffScreen, size));
        }
        let size = self.window.inner_size();
        SurfaceSize::new(size.width, size.height).map(|size| (Output::Window, size))
    }

    fn needs_immediate_off_screen_frame(&self) -> bool {
        self.mcp.has_changes() || self.needs_device_frame || self.captures.needs_frame()
    }

    fn needs_off_screen_frame(&self) -> bool {
        self.needs_immediate_off_screen_frame() || self.loader.needs_frame()
    }

    fn loading_off_screen_wake_at(&self) -> Option<Instant> {
        if self.needs_immediate_off_screen_frame() || !self.loader.needs_frame() {
            return None;
        }
        self.last_off_screen_begin.and_then(|last| last.checked_add(LOADING_OFF_SCREEN_INTERVAL))
    }

    fn show(&mut self) {
        if !self.shown && !self.headless {
            self.shown = true;
            self.window.set_visible(true);
        }
    }

    #[cfg(debug_assertions)]
    fn check_shader_check_timeouts(&mut self, now: Instant) {
        if let Some(saved) = self.benchmark.check_timeout(now) {
            self.restore_benchmark(saved);
        }
        self.captures.check_timeout(now);
        let mut remaining = Vec::with_capacity(self.pending_state_checks.len());
        for waiter in self.pending_state_checks.drain(..) {
            if waiter.pending.is_abandoned() {
                continue;
            }
            if now.saturating_duration_since(waiter.started) >= SHADER_CHECK_LIMIT {
                waiter.pending.reply(Err(ToolError::TimedOut));
            } else {
                remaining.push(waiter);
            }
        }
        self.pending_state_checks = remaining;
    }

    #[cfg(debug_assertions)]
    fn shader_check_done(&mut self, check: ShaderCheck) {
        self.shader_check_in_flight = false;
        if !matches!(check.result, Err(ShaderCheckError::DeviceLost(_))) {
            self.draw_error = check.draw_error;
        }
        let benchmark_result = match &check.result {
            Ok(()) => Ok(()),
            Err(error) => Err(error.to_string()),
        };
        if let Some(saved) = self.benchmark.shader_check_done(benchmark_result) {
            self.restore_benchmark(saved);
        }
        self.captures.shader_check_done(&check.result);
        let waiters = mem::take(&mut self.pending_state_checks);
        if waiters.is_empty() {
            return;
        }
        let reply = match &check.result {
            Ok(()) | Err(ShaderCheckError::Shader(_)) => Ok(build_state(StateInputs {
                scene: self.loader.status().as_ref().map(mcp_bridge::scene_status),
                environment: self.environment.mcp_state(),
                time_of_day: time_of_day_state(
                    self.scene_time_of_day,
                    self.frozen_time_of_day_hours,
                ),
                time_frozen: self.time_frozen,
                saved_views: mcp_bridge::saved_views(&self.loader.views()),
                benchmark: &self.benchmark,
                navigation: &self.navigation,
                cvars: &self.cvars,
                render_size: self.render_size,
                profiler: &self.profiler,
                capabilities: self.capabilities,
                draw_error: self.draw_error.as_deref(),
                last_frame: self.last_frame,
                device_generation: self.device_generation,
                device_recovering: self.device_recovering,
            })),
            Err(ShaderCheckError::DeviceLost(reason)) => Err(ToolError::DeviceLost(reason.clone())),
            Err(ShaderCheckError::Unavailable(reason)) => {
                Err(ToolError::ShaderError(reason.clone()))
            }
        };
        for waiter in waiters {
            if waiter.pending.is_abandoned() {
                continue;
            }
            match &reply {
                Ok(state) => waiter.pending.reply(Ok(Reply::State(Box::new(state.clone())))),
                Err(error) => waiter.pending.reply(Err(error.clone())),
            }
        }
    }

    #[cfg(debug_assertions)]
    fn fail_state_checks(&mut self, error: ToolError) {
        for waiter in self.pending_state_checks.drain(..) {
            if !waiter.pending.is_abandoned() {
                waiter.pending.reply(Err(error.clone()));
            }
        }
    }

    fn restore_benchmark(&mut self, saved: SavedState) {
        if let Some(time_of_day) = self.benchmark_saved_time_of_day.take() {
            self.scene_time_of_day = time_of_day;
            self.last_time_of_day_step = None;
        }
        if let Some((frozen, frozen_hours)) = self.benchmark_saved_time_frozen.take() {
            self.time_frozen = frozen;
            self.frozen_time_of_day_hours = frozen_hours;
        }
        restore_benchmark_state(
            saved,
            &mut self.navigation,
            &mut self.render_size,
            &mut self.cvars,
            &mut self.last_step,
            &mut self.frames,
            &mut self.profiler,
            &self.render,
        );
    }

    fn report_context(&self) -> ReportContext {
        let (adapter, backend, driver) = match &self.adapter {
            Some(adapter) => {
                (adapter.name.clone(), format!("{:?}", adapter.backend), adapter.driver.clone())
            }
            None => ("unknown".to_owned(), "unknown".to_owned(), String::new()),
        };
        let present_mode =
            self.present_mode.map_or_else(|| "unknown".to_owned(), |mode| format!("{mode:?}"));
        ReportContext { adapter, backend, driver, present_mode }
    }

    fn drain_scene_files(&mut self) {
        while let Some(event) = self.loader.next_file_result() {
            match event {
                FileEvent::Listed { ticket, result } => {
                    if self.ui_list_ticket == Some(ticket) {
                        self.ui_list_ticket = None;
                        match result {
                            Ok(scenes) => {
                                self.scene_picker.scenes = scenes;
                                self.scene_picker.list_error = None;
                            }
                            Err(error) => {
                                self.scene_picker.list_error = Some(error.to_string());
                            }
                        }
                    } else if let Some((pending, page)) = self.scene_requests.take_list(ticket) {
                        match result {
                            Ok(scenes) => {
                                pending.reply(Ok(Reply::Scenes(mcp_bridge::scene_list(
                                    &scenes, page,
                                ))));
                            }
                            Err(error) => {
                                pending.reply(Err(ToolError::InvalidScene(error.to_string())));
                            }
                        }
                    }
                }
                FileEvent::Superseded { ticket } => {
                    if self.launch_open == Some(ticket) {
                        self.launch_open = None;
                    }
                    if self.ui_open_ticket == Some(ticket) {
                        self.ui_open_ticket = None;
                    }
                    if let Some((pending, _)) = self.scene_requests.take_open(ticket) {
                        pending.reply(Err(ToolError::Superseded));
                    }
                }
                FileEvent::OpenFailed { ticket, error } => {
                    if self.launch_open == Some(ticket) {
                        self.launch_open = None;
                        error!(%error, "failed to open launch scene");
                        self.open_fallback_scene();
                    }
                    if self.ui_open_ticket == Some(ticket) {
                        self.ui_open_ticket = None;
                        self.scene_picker.open_error = Some(error.to_string());
                    }
                    if let Some((pending, _)) = self.scene_requests.take_open(ticket) {
                        let tool_error = match error {
                            OpenError::NotFound(message) => ToolError::NotFound(message),
                            OpenError::Invalid(message) => ToolError::InvalidScene(message),
                        };
                        pending.reply(Err(tool_error));
                    }
                }
                FileEvent::ProjectOpened { ticket, project, scene, recent_projects } => {
                    self.scene_picker.project_title = Some(project.title().to_owned());
                    self.scene_picker.recent_projects = recent_projects;
                    self.scene_picker.scenes.clear();
                    self.scene_picker.list_error = None;
                    self.scene_picker.filter.clear();
                    if self.scene_picker.picker_open {
                        self.handle_panel_action(PanelAction::RefreshScenes);
                    }
                    if self.ui_open_ticket == Some(ticket) {
                        self.ui_open_ticket = None;
                        self.scene_picker.open_error = None;
                    }
                    if let Some(scene) = scene
                        && !self.benchmark.is_running()
                        && let Err(error) = self.switch_scene(scene)
                    {
                        error!(%error, "couldn't open the project's startup scene");
                        self.scene_picker.open_error = Some(error);
                    }
                }
                FileEvent::ProjectOpenFailed { ticket, error } => {
                    warn!(%error, "couldn't open the project");
                    if self.ui_open_ticket == Some(ticket) {
                        self.ui_open_ticket = None;
                        self.scene_picker.open_error =
                            Some(format!("Couldn't open that project: {error}"));
                    }
                }
                FileEvent::Opened { ticket, scene } => {
                    let launching = self.launch_open == Some(ticket);
                    if launching {
                        self.launch_open = None;
                    }
                    if self.ui_open_ticket == Some(ticket) {
                        self.ui_open_ticket = None;
                        self.scene_picker.open_error = None;
                    }
                    let waiter = self.scene_requests.take_open(ticket);
                    if self.benchmark.is_running() {
                        if let Some((pending, _)) = waiter {
                            pending.reply(Err(ToolError::BenchmarkRunning));
                        }
                        continue;
                    }
                    let open = match self.switch_scene(scene) {
                        Ok(open) => open,
                        Err(error) => {
                            error!(%error, "couldn't switch scenes");
                            if launching {
                                self.open_fallback_scene();
                            }
                            self.scene_picker.open_error = Some(error.clone());
                            if let Some((pending, _)) = waiter {
                                pending.reply(Err(ToolError::InvalidScene(error)));
                            }
                            continue;
                        }
                    };
                    if let Some((pending, wait)) = waiter {
                        if wait {
                            self.scene_requests.push_load(open, pending);
                        } else if let Some(status) = self.loader.status() {
                            pending.reply(Ok(Reply::Scene(Box::new(mcp_bridge::scene_status(
                                &status,
                            )))));
                        }
                    }
                }
            }
        }
        self.scene_requests.finish_loads(self.loader.status().as_ref());
    }

    fn drain_environment(&mut self) -> Result<(), String> {
        if let Some(loaded) = self.environment.poll() {
            match self.render.send(ToRender::SetEnvironment(Some(loaded.map))) {
                Ok(()) => {
                    self.needs_device_frame = true;
                    if let Some(waiter) = loaded.waiter
                        && !waiter.is_abandoned()
                    {
                        waiter.reply(Ok(Reply::Environment(loaded.state)));
                    }
                }
                Err(failure) => {
                    if let Some(waiter) = loaded.waiter
                        && !waiter.is_abandoned()
                    {
                        let error = match failure {
                            SendFailure::Full => ToolError::Busy,
                            SendFailure::Stopped => ToolError::Closed,
                        };
                        waiter.reply(Err(error));
                    }
                    return Err(match failure {
                        SendFailure::Full => "the queue to the render thread is full".to_owned(),
                        SendFailure::Stopped => "the render thread stopped".to_owned(),
                    });
                }
            }
        }
        Ok(())
    }

    fn send_environment_best_effort(&mut self, environment: Option<Arc<EnvironmentMap>>) {
        if let Err(failure) = self.render.send(ToRender::SetEnvironment(environment)) {
            warn!(?failure, "failed to update environment on render thread");
        } else {
            self.needs_device_frame = true;
        }
    }

    fn open_fallback_scene(&mut self) {
        if let Err(error) = self.switch_scene(OpenedScene::Test) {
            error!(%error, "couldn't open the test scene");
        }
    }

    fn switch_scene(&mut self, scene: OpenedScene) -> Result<OpenId, String> {
        let mut hdri_path = None;
        let open = match scene {
            OpenedScene::File { scene, entities } => {
                scene_environment::open(&mut self.cvars, Some((&scene, &entities)))
                    .map_err(|error| format!("the scene's environment isn't valid: {error}"))?;
                self.scene_celestial_bodies =
                    scene_environment::celestial_bodies(&scene, &entities);
                self.scene_default_time_of_day = scene.file.time_of_day;
                self.scene_time_of_day = scene.file.time_of_day.map(TimeOfDayClock::Scene);
                if let Some(tod) = scene.file.time_of_day
                    && tod.scale != 0.0
                {
                    self.last_nonzero_time_scale = tod.scale;
                }
                hdri_path = scene.sky.as_ref().map(|asset| asset.path.clone());
                self.loader.open_scene(*scene, entities, &mut self.world)
            }
            OpenedScene::Test => {
                let test_scene = default::build()
                    .map_err(|error| format!("failed to build the test scene: {error}"))?;
                self.reset_environment();
                self.scene_celestial_bodies = SkyBodies::DefaultSun;
                self.scene_default_time_of_day = None;
                self.scene_time_of_day = None;
                let scene_changes = scene::scene_changes(&test_scene.world, test_scene.assets);
                self.world = test_scene.world;
                self.loader.open_test(scene_changes, default::views())
            }
            OpenedScene::ShadowTest => {
                let shadows = shadows::build()
                    .map_err(|error| format!("failed to build the shadow test scene: {error}"))?;
                self.reset_environment();
                self.scene_celestial_bodies = SkyBodies::DefaultSun;
                self.scene_default_time_of_day = None;
                self.scene_time_of_day = None;
                let scene_changes = scene::scene_changes(&shadows.world, shadows.assets);
                self.world = shadows.world;
                self.loader.open_procedural("shadow_test", scene_changes, shadows::views())
            }
            OpenedScene::CullingStress => {
                let stress = culling::build().map_err(|error| {
                    format!("failed to build the culling stress scene: {error}")
                })?;
                self.reset_environment();
                self.scene_celestial_bodies = SkyBodies::DefaultSun;
                self.scene_default_time_of_day = None;
                self.scene_time_of_day = None;
                let scene_changes = scene::scene_changes(&stress.world, stress.assets);
                self.world = stress.world;
                self.loader.open_procedural("culling_stress", scene_changes, culling::views())
            }
        };
        self.environment.clear();
        self.send_environment_best_effort(None);
        if let Some(path) = hdri_path
            && let Err(error) = self.environment.request_load(path.clone(), None)
        {
            warn!(path = %path.display(), %error, "failed to queue the scene's HDR sky load");
        }
        self.navigation = initial_view(&self.loader.views(), &mut self.cvars);
        if let Err(error) = settings::apply_overrides(&mut self.cvars, &self.overrides) {
            warn!(error = %format!("{error:#}"), "the + cvar entries weren't re-applied");
        }
        self.last_step = None;
        self.last_frame_instant = None;
        self.last_time_of_day_step = None;
        self.frozen_time_of_day_hours = if self.time_frozen {
            self.scene_time_of_day.map(|clock| clock.resolve(current_unix_secs_utc()).0)
        } else {
            None
        };
        self.reset_exposure = true;
        Ok(open)
    }

    fn reset_environment(&mut self) {
        if let Err(error) = scene_environment::open(&mut self.cvars, None) {
            warn!(%error, "the default environment wasn't applied");
        }
    }

    fn send(&self, message: ToRender<EguiOverlay>) -> Result<(), String> {
        self.render.send(message).map_err(|failure| match failure {
            SendFailure::Full => "the queue to the render thread is full".to_owned(),
            SendFailure::Stopped => "the render thread stopped".to_owned(),
        })
    }
}

struct McpHandler<'v> {
    world: &'v World,
    loader: &'v mut Loader,
    environment: &'v mut EnvironmentLoader,
    scene_requests: &'v mut SceneRequests,
    profiler: &'v mut Profiler,
    logs: &'v LogBuffer,
    resources: Option<&'v ResourcesSnapshot>,
    captures: &'v mut Captures,
    render: &'v RenderThread<EguiOverlay>,
    navigation: &'v mut Navigation,
    cvars: &'v mut Registry<Settings>,
    render_size: &'v mut RenderSize,
    scene_time_of_day: &'v mut Option<TimeOfDayClock>,
    time_frozen: &'v mut bool,
    frozen_time_of_day_hours: &'v mut Option<f32>,
    last_time_of_day_step: &'v mut Option<Instant>,
    benchmark_saved_time_of_day: &'v mut Option<Option<TimeOfDayClock>>,
    benchmark_saved_time_frozen: &'v mut Option<(bool, Option<f32>)>,
    frames: &'v mut FrameClock,
    last_step: &'v mut Option<Instant>,
    reset_exposure: &'v mut bool,
    needs_device_frame: &'v mut bool,
    benchmark: &'v mut Benchmark,
    capabilities: Option<Capabilities>,
    draw_error: Option<&'v str>,
    last_frame: Option<u64>,
    device_generation: Option<DeviceGeneration>,
    device_recovering: bool,
    pending_device_loss: &'v mut Option<(DeviceGeneration, Pending)>,
    #[cfg(debug_assertions)]
    pending_state_checks: &'v mut Vec<PendingStateCheck>,
    #[cfg(debug_assertions)]
    shader_check_in_flight: &'v mut bool,
    window_visible: bool,
    off_screen: bool,
    next_frame: u64,
    #[cfg(debug_assertions)]
    now: Instant,
}

impl McpHandler<'_> {
    fn resume_captures(&mut self) {
        for pending in self.scene_requests.take_ready_captures(self.loader.is_loading()) {
            self.handle(pending);
        }
    }

    fn handle(&mut self, pending: Pending) -> bool {
        match pending.request() {
            &Request::Read(Read::State { check_shaders }) => self.get_state(pending, check_shaders),
            &Request::Read(Read::Objects(page)) => {
                pending.reply(Ok(Reply::Objects(mcp_bridge::objects(self.world, page))));
            }
            Request::Read(Read::Resources) => {
                pending.reply(Ok(Reply::Resources(Box::new(mcp_bridge::resources(
                    self.last_frame,
                    self.resources,
                )))));
            }
            &Request::Read(Read::Logs(query)) => {
                pending.reply(Ok(Reply::Logs(self.logs.query(query))));
            }
            &Request::Read(Read::Profile(query)) => {
                pending
                    .reply(Ok(Reply::Profile(Box::new(mcp_bridge::profile(self.profiler, query)))));
            }
            Request::Read(Read::CVars) => {
                pending.reply(Ok(Reply::CVars(mcp_bridge::cvar_states(self.cvars))));
            }
            &Request::ListScenes(page) => {
                if !self.scene_requests.can_list() {
                    pending.reply(Err(ToolError::Busy));
                } else {
                    match self.loader.request_list() {
                        Ok(ticket) => self.scene_requests.push_list(ticket, pending, page),
                        Err(RequestError::Busy) => pending.reply(Err(ToolError::Busy)),
                        Err(RequestError::Closed) => pending.reply(Err(ToolError::Closed)),
                    }
                }
            }
            Request::OpenScene { .. } if self.benchmark.is_running() => {
                pending.reply(Err(ToolError::BenchmarkRunning));
            }
            Request::OpenScene { target, wait } => {
                if !self.scene_requests.can_open() {
                    pending.reply(Err(ToolError::Busy));
                } else {
                    let target = mcp_bridge::scene_target(target);
                    let wait = *wait;
                    match self.loader.request_open(target) {
                        Ok(ticket) => self.scene_requests.push_open(ticket, pending, wait),
                        Err(RequestError::Busy) => pending.reply(Err(ToolError::Busy)),
                        Err(RequestError::Closed) => pending.reply(Err(ToolError::Closed)),
                    }
                }
            }
            Request::SetEnvironment { .. } if self.benchmark.is_running() => {
                pending.reply(Err(ToolError::BenchmarkRunning));
            }
            Request::SetEnvironment { path } => match path.clone() {
                Some(path) => {
                    if let Err(error) =
                        self.environment.request_load(PathBuf::from(path), Some(pending))
                    {
                        warn!(%error, "failed to queue environment load");
                    }
                }
                None => {
                    let state = self.environment.clear();
                    match self.render.send(ToRender::SetEnvironment(None)) {
                        Ok(()) => {
                            *self.needs_device_frame = true;
                            pending.reply(Ok(Reply::Environment(state)));
                        }
                        Err(SendFailure::Full) => pending.reply(Err(ToolError::Busy)),
                        Err(SendFailure::Stopped) => pending.reply(Err(ToolError::Closed)),
                    }
                }
            },
            Request::Capture(_) if self.benchmark.is_running() => {
                pending.reply(Err(ToolError::BenchmarkRunning));
            }
            Request::Capture(args)
                if self.loader.is_loading() && args.wait_for_loading != Some(false) =>
            {
                self.scene_requests.push_capture(pending);
            }
            Request::Capture(_) | Request::ReadPixels(_) | Request::CompareCaptures(_) => {
                #[cfg(debug_assertions)]
                let device_ready = self.device_generation.is_some() && !self.device_recovering;
                let needs_shader_check = self.captures.handle(
                    pending,
                    self.off_screen,
                    self.next_frame,
                    self.loader.is_loading(),
                    #[cfg(debug_assertions)]
                    device_ready,
                    #[cfg(debug_assertions)]
                    self.now,
                );
                #[cfg(debug_assertions)]
                if needs_shader_check && let Err(error) = self.request_shader_check() {
                    self.captures.cancel_shader_check(error);
                }
                #[cfg(not(debug_assertions))]
                let _ = needs_shader_check;
            }
            Request::SetRecording(_) if self.benchmark.is_running() => {
                pending.reply(Err(ToolError::BenchmarkRunning));
            }
            &Request::SetRecording(recording) => {
                self.profiler.set_recording(recording);
                pending.reply(Ok(Reply::Recording(self.profiler.recording())));
            }
            Request::StartBenchmark => self.start_benchmark(pending),
            Request::GetBenchmark => {
                pending.reply(Ok(Reply::Benchmark(Box::new(self.benchmark.status()))));
            }
            Request::CancelBenchmark => {
                if let Some(saved) = self.benchmark.cancel() {
                    self.restore_benchmark(saved);
                }
                pending.reply(Ok(Reply::Benchmark(Box::new(self.benchmark.status()))));
            }
            Request::SimulateDeviceLoss => self.simulate_device_loss(pending),
            Request::GetChange(_) | Request::Change(..) | Request::Quit => {
                pending.reply(Err(ToolError::InvalidArguments("unexpected request".to_owned())));
            }
        }
        self.benchmark.is_running()
    }

    fn get_state(&mut self, pending: Pending, check_shaders: bool) {
        #[cfg(debug_assertions)]
        if check_shaders && !self.benchmark.is_running() {
            if self.device_recovering {
                pending
                    .reply(Err(ToolError::DeviceLost("the GPU device is recovering".to_owned())));
                return;
            }
            if self.device_generation.is_none() {
                pending.reply(Err(ToolError::DeviceLost("no GPU device is ready".to_owned())));
                return;
            }
            if let Err(error) = self.request_shader_check() {
                pending.reply(Err(error));
                return;
            }
            self.pending_state_checks.push(PendingStateCheck { pending, started: self.now });
            return;
        }
        #[cfg(not(debug_assertions))]
        let _ = check_shaders;
        pending.reply(Ok(Reply::State(Box::new(self.state()))));
    }

    fn start_benchmark(&mut self, pending: Pending) {
        if self.loader.is_loading() {
            pending.reply(Err(ToolError::SceneLoading));
            return;
        }
        let device_ready = self.device_generation.is_some() && !self.device_recovering;
        let views = self.loader.views();
        let result = self.benchmark.start(
            &views,
            self.navigation,
            self.render_size,
            self.cvars,
            self.profiler.recording(),
            self.window_visible,
            device_ready,
            #[cfg(debug_assertions)]
            self.now,
        );
        match result {
            Ok(()) => {
                *self.benchmark_saved_time_of_day = Some(*self.scene_time_of_day);
                *self.benchmark_saved_time_frozen =
                    Some((*self.time_frozen, *self.frozen_time_of_day_hours));
                if let Some(clock) = self.scene_time_of_day {
                    let (hours, scale, tilt) = resolve_time_of_day(
                        *clock,
                        *self.frozen_time_of_day_hours,
                        current_unix_secs_utc(),
                    );
                    *clock = TimeOfDayClock::Override { hours, scale, tilt };
                }
                *self.time_frozen = false;
                *self.frozen_time_of_day_hours = None;
                *self.last_time_of_day_step = None;
                *self.reset_exposure = true;
                self.frames.limit(self.cvars.settings().frame_limit());
                self.profiler.set_recording(false);
                #[cfg(debug_assertions)]
                {
                    self.captures.cancel_shader_check(ToolError::BenchmarkRunning);
                    if let Err(error) = self.start_benchmark_shader_check() {
                        if let Some(saved) = self.benchmark.fail(error.to_string()) {
                            self.restore_benchmark(saved);
                        }
                        pending.reply(Err(error));
                        return;
                    }
                }
                pending.reply(Ok(Reply::Benchmark(Box::new(self.benchmark.status()))));
            }
            Err(StartError::AlreadyRunning) => pending.reply(Err(ToolError::BenchmarkRunning)),
            Err(StartError::WindowHidden) => pending.reply(Err(ToolError::WindowHidden(
                "a benchmark can't run while the window is hidden or minimized".to_owned(),
            ))),
            Err(StartError::DeviceUnavailable) => {
                pending.reply(Err(ToolError::DeviceLost("no GPU device is ready".to_owned())))
            }
            Err(StartError::NotEnoughViews) => pending.reply(Err(ToolError::InvalidArguments(
                "the open scene needs at least two saved views for a benchmark".to_owned(),
            ))),
            Err(StartError::SettingsRejected) => {
                pending.reply(Ok(Reply::Benchmark(Box::new(self.benchmark.status()))));
            }
        }
    }

    #[cfg(debug_assertions)]
    fn request_shader_check(&mut self) -> Result<(), ToolError> {
        if *self.shader_check_in_flight {
            return Ok(());
        }
        self.render.send(ToRender::CheckShaders).map_err(|failure| match failure {
            SendFailure::Full => ToolError::Busy,
            SendFailure::Stopped => ToolError::Closed,
        })?;
        *self.shader_check_in_flight = true;
        Ok(())
    }

    #[cfg(debug_assertions)]
    fn start_benchmark_shader_check(&mut self) -> Result<(), ToolError> {
        let send = |message| {
            self.render.send(message).map_err(|failure| match failure {
                SendFailure::Full => ToolError::Busy,
                SendFailure::Stopped => ToolError::Closed,
            })
        };
        send(ToRender::SetShaderReloadPaused(true))?;
        send(ToRender::CheckShaders)?;
        *self.shader_check_in_flight = true;
        Ok(())
    }

    fn restore_benchmark(&mut self, saved: SavedState) {
        if let Some(time_of_day) = self.benchmark_saved_time_of_day.take() {
            *self.scene_time_of_day = time_of_day;
            *self.last_time_of_day_step = None;
        }
        if let Some((frozen, frozen_hours)) = self.benchmark_saved_time_frozen.take() {
            *self.time_frozen = frozen;
            *self.frozen_time_of_day_hours = frozen_hours;
        }
        restore_benchmark_state(
            saved,
            self.navigation,
            self.render_size,
            self.cvars,
            self.last_step,
            self.frames,
            self.profiler,
            self.render,
        );
    }

    fn simulate_device_loss(&mut self, pending: Pending) {
        if self.device_recovering || self.pending_device_loss.is_some() {
            pending.reply(Err(ToolError::DeviceLost(
                "the GPU device is already recovering".to_owned(),
            )));
            return;
        }
        let Some(generation) = self.device_generation else {
            pending.reply(Err(ToolError::DeviceLost("no GPU device is ready".to_owned())));
            return;
        };
        match self.render.send(ToRender::SimulateDeviceLoss) {
            Ok(()) => *self.pending_device_loss = Some((generation, pending)),
            Err(SendFailure::Full) => pending.reply(Err(ToolError::Busy)),
            Err(SendFailure::Stopped) => pending.reply(Err(ToolError::Closed)),
        }
    }

    fn state(&self) -> State {
        build_state(StateInputs {
            scene: self.loader.status().as_ref().map(mcp_bridge::scene_status),
            environment: self.environment.mcp_state(),
            time_of_day: time_of_day_state(*self.scene_time_of_day, *self.frozen_time_of_day_hours),
            time_frozen: *self.time_frozen,
            saved_views: mcp_bridge::saved_views(&self.loader.views()),
            benchmark: self.benchmark,
            navigation: self.navigation,
            cvars: self.cvars,
            render_size: *self.render_size,
            profiler: self.profiler,
            capabilities: self.capabilities,
            draw_error: self.draw_error,
            last_frame: self.last_frame,
            device_generation: self.device_generation,
            device_recovering: self.device_recovering,
        })
    }
}

struct StateInputs<'a> {
    scene: Option<SceneState>,
    environment: EnvironmentState,
    time_of_day: Option<TimeOfDayState>,
    time_frozen: bool,
    saved_views: Vec<SavedViewState>,
    benchmark: &'a Benchmark,
    navigation: &'a Navigation,
    cvars: &'a Registry<Settings>,
    render_size: RenderSize,
    profiler: &'a Profiler,
    capabilities: Option<Capabilities>,
    draw_error: Option<&'a str>,
    last_frame: Option<u64>,
    device_generation: Option<DeviceGeneration>,
    device_recovering: bool,
}

fn build_state(inputs: StateInputs<'_>) -> State {
    let settings = inputs.cvars.settings();
    let camera = inputs
        .benchmark
        .active_camera(settings.fov_y())
        .unwrap_or_else(|| inputs.navigation.camera(settings.fov_y()));
    let forward = camera.rotation * Vec3::NEG_Z;
    State {
        frame: inputs.last_frame,
        build: if cfg!(debug_assertions) { "dev" } else { "release" },
        scene: inputs.scene,
        environment: inputs.environment,
        time_of_day: inputs.time_of_day,
        time_frozen: inputs.time_frozen,
        camera: CameraState {
            position: camera.position.to_array(),
            forward: forward.to_array(),
            fov_degrees: settings.fov_degrees,
            speed: inputs.navigation.speed(),
        },
        saved_views: inputs.saved_views,
        cvars: mcp_bridge::cvar_values(inputs.cvars),
        render_size: match inputs.render_size {
            RenderSize::Window => None,
            RenderSize::Fixed(size) => Some([size.width.get(), size.height.get()]),
        },
        capabilities: inputs.capabilities.map(|capabilities| mcp::Capabilities {
            wireframe: capabilities.wireframe,
            timestamps: capabilities.timestamps,
        }),
        draw_error: inputs.draw_error.map(str::to_owned),
        profiler_recording: inputs.profiler.recording(),
        benchmark_running: inputs.benchmark.is_running(),
        device_generation: inputs.device_generation.map(DeviceGeneration::get),
        device_recovering: inputs.device_recovering,
    }
}

fn restore_benchmark_state(
    saved: SavedState,
    navigation: &mut Navigation,
    render_size: &mut RenderSize,
    cvars: &mut Registry<Settings>,
    last_step: &mut Option<Instant>,
    frames: &mut FrameClock,
    profiler: &mut Profiler,
    render: &RenderThread<EguiOverlay>,
) {
    *navigation = saved.navigation;
    *render_size = saved.render_size;
    if let Err(error) = cvars.restore(Layer::Session, saved.session) {
        warn!(%error, "the settings from before the benchmark weren't restored");
    }
    *last_step = None;
    frames.limit(cvars.settings().frame_limit());
    profiler.set_recording(saved.recording);
    #[cfg(debug_assertions)]
    if let Err(failure) = render.send(ToRender::SetShaderReloadPaused(false)) {
        warn!(?failure, "resuming shader reload failed");
    }
    #[cfg(not(debug_assertions))]
    let _ = render;
}

fn current_unix_secs_utc() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |duration| duration.as_secs_f64())
}

fn resolve_time_of_day(
    clock: TimeOfDayClock,
    frozen_hours: Option<f32>,
    unix_secs_utc: f64,
) -> (f32, f32, f32) {
    let (hours, scale, tilt) = clock.resolve(unix_secs_utc);
    (frozen_hours.unwrap_or(hours), scale, tilt)
}

fn time_of_day_state(
    time_of_day: Option<TimeOfDayClock>,
    frozen_hours: Option<f32>,
) -> Option<TimeOfDayState> {
    let unix_secs = current_unix_secs_utc();
    time_of_day.map(|clock| {
        let (hours, scale, tilt) = resolve_time_of_day(clock, frozen_hours, unix_secs);
        TimeOfDayState { hours, scale, tilt }
    })
}

fn apply_time_frozen_change(
    time_frozen: &mut bool,
    frozen_time_of_day_hours: &mut Option<f32>,
    scene_time_of_day: Option<TimeOfDayClock>,
    last_time_of_day_step: &mut Option<Instant>,
    frozen: bool,
    unix_secs_utc: f64,
) {
    if frozen {
        if !*time_frozen {
            *frozen_time_of_day_hours =
                scene_time_of_day.map(|clock| clock.resolve(unix_secs_utc).0);
        }
        *time_frozen = true;
    } else {
        *time_frozen = false;
        *frozen_time_of_day_hours = None;
    }
    *last_time_of_day_step = None;
}

fn apply_time_of_day_change(
    scene_time_of_day: &mut Option<TimeOfDayClock>,
    last_time_of_day_step: &mut Option<Instant>,
    time_frozen: bool,
    frozen_time_of_day_hours: &mut Option<f32>,
    hours: Option<f32>,
    scale: Option<f32>,
    unix_secs_utc: f64,
) -> Result<(), String> {
    if let Some(hours) = hours
        && !(0.0..=24.0).contains(&hours)
    {
        return Err("hours must be finite and from 0 to 24".to_owned());
    }
    if let Some(scale) = scale
        && !(-1440.0..=1440.0).contains(&scale)
    {
        return Err("scale must be finite and from -1440 to 1440".to_owned());
    }
    let (current_hours, current_scale, current_tilt) = scene_time_of_day
        .map_or((DEFAULT_TIME_OF_DAY_HOURS, 0.0, DEFAULT_TIME_OF_DAY_TILT), |clock| {
            resolve_time_of_day(clock, *frozen_time_of_day_hours, unix_secs_utc)
        });
    let next_hours = hours.unwrap_or(current_hours);
    *scene_time_of_day = Some(TimeOfDayClock::Override {
        hours: next_hours,
        scale: scale.unwrap_or(current_scale),
        tilt: current_tilt,
    });
    if time_frozen {
        *frozen_time_of_day_hours = Some(next_hours);
    }
    *last_time_of_day_step = None;
    Ok(())
}

fn resolve_render_size_change(change: RenderSizeChange) -> Result<RenderSize, String> {
    match change {
        RenderSizeChange::Window => Ok(RenderSize::Window),
        RenderSizeChange::Fixed { width, height } => {
            let in_range = RENDER_SIDE.contains(&width) && RENDER_SIDE.contains(&height);
            SurfaceSize::new(width, height).filter(|_| in_range).map(RenderSize::Fixed).ok_or_else(
                || {
                    format!(
                        "each side must be from {} to {}",
                        RENDER_SIDE.start(),
                        RENDER_SIDE.end()
                    )
                },
            )
        }
    }
}

fn move_camera(
    navigation: &mut Navigation,
    cvars: &mut Registry<Settings>,
    views: &[View],
    camera: &CameraChange,
) -> Result<(), String> {
    let (position, forward, fov_degrees) = match camera {
        CameraChange::View(name) => {
            let Some(view) = views.iter().find(|view| view.name == *name) else {
                return Err(format!("no saved view is named \"{name}\""));
            };
            (view.position, view.forward, view.fov_degrees)
        }
        &CameraChange::Look { position, forward } => {
            (Vec3::from_array(position), Vec3::from_array(forward), None)
        }
    };
    if !position.is_finite() || position.length() > MAX_DISTANCE {
        return Err(format!(
            "the position must be finite and within {MAX_DISTANCE} m of the origin"
        ));
    }
    if !forward.is_finite() || forward.length_squared() == 0.0 {
        return Err("the direction must be finite and nonzero".to_owned());
    }
    if let Some(fov_degrees) = fov_degrees {
        cvars
            .set(Layer::Session, [("camera.fov", Value::Float(f64::from(fov_degrees)))])
            .map_err(|error| error.to_string())?;
    }
    navigation.look(position, forward);
    Ok(())
}

fn initial_view(views: &[View], cvars: &mut Registry<Settings>) -> Navigation {
    let view = views.first().cloned().unwrap_or_else(views::fallback_view);
    if let Some(fov_degrees) = view.fov_degrees {
        let fov = [("camera.fov", Value::Float(f64::from(fov_degrees)))];
        if let Err(error) = cvars.set(Layer::Session, fov) {
            warn!(view = %view.name, %error, "the view's field of view wasn't applied");
        }
    }
    view.navigation()
}

fn open_test_scene(loader: &mut Loader, world: &mut World) -> anyhow::Result<OpenId> {
    let test_scene = default::build().context("building the test scene")?;
    let scene_changes = scene::scene_changes(&test_scene.world, test_scene.assets);
    *world = test_scene.world;
    Ok(loader.open_test(scene_changes, default::views()))
}

fn open_in_file_manager(path: &Path) {
    #[cfg(target_os = "windows")]
    let mut command = process::Command::new("explorer");
    #[cfg(target_os = "macos")]
    let mut command = process::Command::new("open");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = process::Command::new("xdg-open");
    command.arg(path);
    if let Err(error) = command.spawn() {
        warn!(path = %path.display(), %error, "couldn't open project folder");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_time_frozen_snapshots_scene_clock_without_clobbering_it() {
        let clock = TimeOfDayClock::Scene(TimeOfDay { scale: 60.0, tilt: 23.4 });
        let mut time_frozen = false;
        let mut frozen_hours = None;
        let mut last_step = Some(Instant::now());

        apply_time_frozen_change(
            &mut time_frozen,
            &mut frozen_hours,
            Some(clock),
            &mut last_step,
            true,
            600.0,
        );
        assert!(time_frozen);
        assert_eq!(last_step, None);
        let expected_hours = time_of_day_hours_at(600.0, 60.0);
        assert_eq!(frozen_hours, Some(expected_hours));
        let (resolved_later, scale, tilt) = resolve_time_of_day(clock, frozen_hours, 1200.0);
        assert_eq!(resolved_later, expected_hours);
        assert_eq!(scale, 60.0);
        assert_eq!(tilt, 23.4);

        apply_time_frozen_change(
            &mut time_frozen,
            &mut frozen_hours,
            Some(clock),
            &mut last_step,
            false,
            1200.0,
        );
        assert!(!time_frozen);
        assert_eq!(frozen_hours, None);
        let (resumed_hours, _, _) = resolve_time_of_day(clock, frozen_hours, 1200.0);
        assert_eq!(resumed_hours, time_of_day_hours_at(1200.0, 60.0));
    }

    #[test]
    fn set_time_of_day_while_frozen_updates_frozen_hours() {
        let mut scene_clock = Some(TimeOfDayClock::Scene(TimeOfDay { scale: 60.0, tilt: 23.4 }));
        let mut time_frozen = false;
        let mut frozen_hours = None;
        let mut last_step = Some(Instant::now());

        apply_time_frozen_change(
            &mut time_frozen,
            &mut frozen_hours,
            scene_clock,
            &mut last_step,
            true,
            600.0,
        );
        apply_time_of_day_change(
            &mut scene_clock,
            &mut last_step,
            time_frozen,
            &mut frozen_hours,
            Some(16.5),
            None,
            900.0,
        )
        .expect("updating hours while frozen failed");
        assert!(time_frozen);
        assert_eq!(frozen_hours, Some(16.5));
        let (hours, scale, tilt) =
            resolve_time_of_day(scene_clock.expect("override clock"), frozen_hours, 1500.0);
        assert_eq!(hours, 16.5);
        assert_eq!(scale, 60.0);
        assert_eq!(tilt, 23.4);
    }
}
