#[cfg(debug_assertions)]
use std::time::{Duration, Instant};
use std::{collections::BTreeMap, f32::consts::TAU, mem, num::NonZeroU32};

use cvars::{Layer, LayerValues, Registry, Value};
use glam::{Quat, Vec3};
use mcp::{BenchmarkReport, BenchmarkStatus, CVarValue};
use profiler::{FrameRecord, GpuFrame, RenderFrame, Summary};
use render::{Camera, FrameId, RenderSize, SurfaceSize};

use crate::{
    mcp_bridge,
    navigation::Navigation,
    settings::Settings,
    views::{self, MAX_VIEWS, View},
};

pub const WARMUP_FRAMES: u32 = 300;
pub const MEASURED_FRAMES: u32 = 1800;
pub const BENCHMARK_FRAME_STEP_SECONDS: f32 = 1.0 / 60.0;
pub const BENCHMARK_WIDTH: u32 = 1920;
pub const BENCHMARK_HEIGHT: u32 = 1080;
const BENCHMARK_SIZE: SurfaceSize = SurfaceSize {
    width: NonZeroU32::new(BENCHMARK_WIDTH).unwrap(),
    height: NonZeroU32::new(BENCHMARK_HEIGHT).unwrap(),
};
#[cfg(debug_assertions)]
pub const SHADER_CHECK_LIMIT: Duration = Duration::from_secs(10);

const GPU_DRAIN_FRAMES: u32 = 4;
const MAX_PITCH: f32 = 89f32.to_radians();

#[derive(Debug)]
pub struct SavedState {
    pub navigation: Navigation,
    pub session: LayerValues,
    pub recording: bool,
    pub render_size: RenderSize,
}

pub struct ReportContext {
    pub adapter: String,
    pub backend: String,
    pub driver: String,
    pub present_mode: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartError {
    AlreadyRunning,
    WindowHidden,
    DeviceUnavailable,
    NotEnoughViews,
    SettingsRejected,
}

#[derive(Debug)]
pub enum FrameAction {
    None,
    StartRecording,
    StopRecording,
    Finished(SavedState),
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    #[cfg(debug_assertions)]
    CheckingShaders {
        started: Instant,
        saved: SavedState,
        benchmark_cvars: BTreeMap<&'static str, CVarValue>,
        resolution: [u32; 2],
        path: Vec<(Vec3, Vec3)>,
    },
    Warmup {
        frame: u32,
        saved: SavedState,
        benchmark_cvars: BTreeMap<&'static str, CVarValue>,
        resolution: [u32; 2],
        path: Vec<(Vec3, Vec3)>,
        pending: Option<FrameId>,
    },
    Measured {
        frame: u32,
        saved: SavedState,
        benchmark_cvars: BTreeMap<&'static str, CVarValue>,
        resolution: [u32; 2],
        path: Vec<(Vec3, Vec3)>,
        records: Vec<FrameRecord>,
        pending: Option<FrameId>,
    },
    Draining {
        remaining: u32,
        saved: SavedState,
        benchmark_cvars: BTreeMap<&'static str, CVarValue>,
        resolution: [u32; 2],
        path: Vec<(Vec3, Vec3)>,
        records: Vec<FrameRecord>,
        pending: Option<FrameId>,
    },
    Finished(Box<BenchmarkReport>),
    Canceled,
    Failed(String),
}

#[derive(Default)]
pub struct Benchmark {
    state: State,
}

impl Benchmark {
    pub fn is_running(&self) -> bool {
        match &self.state {
            #[cfg(debug_assertions)]
            State::CheckingShaders { .. } => true,
            State::Warmup { .. } | State::Measured { .. } | State::Draining { .. } => true,
            State::Idle | State::Finished(_) | State::Canceled | State::Failed(_) => false,
        }
    }

    #[cfg(debug_assertions)]
    pub fn deadline(&self) -> Option<Instant> {
        match &self.state {
            State::CheckingShaders { started, .. } => Some(*started + SHADER_CHECK_LIMIT),
            _ => None,
        }
    }

    pub fn status(&self) -> BenchmarkStatus {
        match &self.state {
            State::Idle => BenchmarkStatus::Idle,
            #[cfg(debug_assertions)]
            State::CheckingShaders { .. } => {
                BenchmarkStatus::Running { phase: "checking_shaders", frame: 0, total: 0 }
            }
            State::Warmup { frame, .. } => {
                BenchmarkStatus::Running { phase: "warmup", frame: *frame, total: WARMUP_FRAMES }
            }
            State::Measured { frame, .. } => BenchmarkStatus::Running {
                phase: "measured",
                frame: *frame,
                total: MEASURED_FRAMES,
            },
            State::Draining { .. } => BenchmarkStatus::Running {
                phase: "measured",
                frame: MEASURED_FRAMES,
                total: MEASURED_FRAMES,
            },
            State::Finished(report) => BenchmarkStatus::Finished(report.clone()),
            State::Canceled => BenchmarkStatus::Canceled,
            State::Failed(error) => BenchmarkStatus::Failed { error: error.clone() },
        }
    }

    pub fn start(
        &mut self,
        views: &[View],
        navigation: &mut Navigation,
        render_size: &mut RenderSize,
        cvars: &mut Registry<Settings>,
        recording: bool,
        window_visible: bool,
        device_ready: bool,
        #[cfg(debug_assertions)] now: Instant,
    ) -> Result<(), StartError> {
        if self.is_running() {
            return Err(StartError::AlreadyRunning);
        }
        if views.len() < 2 {
            self.state = State::Failed(
                "the open scene needs at least two saved views for a benchmark".to_owned(),
            );
            return Err(StartError::NotEnoughViews);
        }
        if !window_visible {
            self.state = State::Failed(
                "a benchmark can't run while the window is hidden or minimized".to_owned(),
            );
            return Err(StartError::WindowHidden);
        }
        if !device_ready {
            self.state = State::Failed("no GPU device is ready".to_owned());
            return Err(StartError::DeviceUnavailable);
        }
        let path = build_path(views);
        let session = cvars.layer(Layer::Session);
        let overrides = [
            ("ui.panels", Value::Bool(false)),
            ("ui.profiler_window", Value::Bool(false)),
            ("r.vsync", Value::Bool(false)),
            ("t.max_fps", Value::Int(0)),
        ];
        if let Err(error) = cvars.set(Layer::Session, overrides) {
            self.state = State::Failed(error.to_string());
            return Err(StartError::SettingsRejected);
        }
        let saved = SavedState {
            navigation: navigation.clone(),
            session,
            recording,
            render_size: *render_size,
        };
        navigation.release();
        *render_size = RenderSize::Fixed(BENCHMARK_SIZE);
        let scaled = render_size.resolve(cvars.settings().render.render_scale, BENCHMARK_SIZE);
        let resolution = [scaled.width.get(), scaled.height.get()];
        let benchmark_cvars = mcp_bridge::cvar_values(cvars);
        #[cfg(debug_assertions)]
        {
            self.state =
                State::CheckingShaders { started: now, saved, benchmark_cvars, resolution, path };
        }
        #[cfg(not(debug_assertions))]
        {
            self.state =
                State::Warmup { frame: 0, saved, benchmark_cvars, resolution, path, pending: None };
        }
        Ok(())
    }

    #[cfg(debug_assertions)]
    pub fn shader_check_done(&mut self, result: Result<(), String>) -> Option<SavedState> {
        if !matches!(self.state, State::CheckingShaders { .. }) {
            return None;
        }
        let State::CheckingShaders { saved, benchmark_cvars, resolution, path, .. } =
            mem::replace(&mut self.state, State::Idle)
        else {
            return None;
        };
        match result {
            Ok(()) => {
                self.state = State::Warmup {
                    frame: 0,
                    saved,
                    benchmark_cvars,
                    resolution,
                    path,
                    pending: None,
                };
                None
            }
            Err(error) => {
                self.state = State::Failed(error);
                Some(saved)
            }
        }
    }

    #[cfg(debug_assertions)]
    pub fn check_timeout(&mut self, now: Instant) -> Option<SavedState> {
        let timed_out = matches!(
            &self.state,
            State::CheckingShaders { started, .. }
                if now.saturating_duration_since(*started) >= SHADER_CHECK_LIMIT
        );
        if timed_out {
            self.fail("shader check timed out after 10 seconds".to_owned())
        } else {
            None
        }
    }

    pub fn cancel(&mut self) -> Option<SavedState> {
        self.take_saved(State::Canceled)
    }

    pub fn fail(&mut self, error: String) -> Option<SavedState> {
        self.take_saved(State::Failed(error))
    }

    pub fn active_camera(&self, fov_y: f32) -> Option<Camera> {
        match &self.state {
            #[cfg(debug_assertions)]
            State::CheckingShaders { path, .. } => Some(camera_at(path, 0, MEASURED_FRAMES, fov_y)),
            State::Warmup { path, .. } => Some(camera_at(path, 0, MEASURED_FRAMES, fov_y)),
            State::Measured { frame, path, .. } => {
                Some(camera_at(path, *frame, MEASURED_FRAMES, fov_y))
            }
            State::Draining { path, .. } => {
                Some(camera_at(path, MEASURED_FRAMES, MEASURED_FRAMES, fov_y))
            }
            State::Idle | State::Finished(_) | State::Canceled | State::Failed(_) => None,
        }
    }

    pub fn begin_frame(&mut self, frame: FrameId, fov_y: f32) -> Option<Camera> {
        match &mut self.state {
            #[cfg(debug_assertions)]
            State::CheckingShaders { path, .. } => Some(camera_at(path, 0, MEASURED_FRAMES, fov_y)),
            State::Warmup { path, pending, .. } => {
                *pending = Some(frame);
                Some(camera_at(path, 0, MEASURED_FRAMES, fov_y))
            }
            State::Measured { frame: measured_frame, path, pending, .. } => {
                *pending = Some(frame);
                Some(camera_at(path, *measured_frame, MEASURED_FRAMES, fov_y))
            }
            State::Draining { path, pending, .. } => {
                *pending = Some(frame);
                Some(camera_at(path, MEASURED_FRAMES, MEASURED_FRAMES, fov_y))
            }
            State::Idle | State::Finished(_) | State::Canceled | State::Failed(_) => None,
        }
    }

    pub fn apply_gpu_results(&mut self, results: &[(RenderFrame, GpuFrame)]) {
        if let State::Measured { records, .. } | State::Draining { records, .. } = &mut self.state {
            apply_gpu_results_to(records, results);
        }
    }

    pub fn frame_presented(
        &mut self,
        frame: FrameId,
        record: Option<FrameRecord>,
        context: &ReportContext,
    ) -> FrameAction {
        match &mut self.state {
            State::Warmup { frame: count, pending, .. } => {
                if pending.take_if(|id| *id == frame).is_none() {
                    return FrameAction::None;
                }
                *count += 1;
                if *count < WARMUP_FRAMES {
                    return FrameAction::None;
                }
                let State::Warmup { saved, benchmark_cvars, resolution, path, .. } =
                    mem::replace(&mut self.state, State::Idle)
                else {
                    return FrameAction::None;
                };
                self.state = State::Measured {
                    frame: 0,
                    saved,
                    benchmark_cvars,
                    resolution,
                    path,
                    records: Vec::with_capacity(MEASURED_FRAMES as usize),
                    pending: None,
                };
                FrameAction::StartRecording
            }
            State::Measured { frame: count, records, pending, .. } => {
                if pending.take_if(|id| *id == frame).is_none() {
                    return FrameAction::None;
                }
                if let Some(record) = record {
                    records.push(record);
                }
                *count += 1;
                if *count < MEASURED_FRAMES {
                    return FrameAction::None;
                }
                let State::Measured { saved, benchmark_cvars, resolution, path, records, .. } =
                    mem::replace(&mut self.state, State::Idle)
                else {
                    return FrameAction::None;
                };
                if has_pending_gpu(&records) {
                    self.state = State::Draining {
                        remaining: GPU_DRAIN_FRAMES,
                        saved,
                        benchmark_cvars,
                        resolution,
                        path,
                        records,
                        pending: None,
                    };
                    FrameAction::StopRecording
                } else {
                    let report = build_report(&records, benchmark_cvars, resolution, context);
                    self.state = State::Finished(Box::new(report));
                    FrameAction::Finished(saved)
                }
            }
            State::Draining { remaining, records, pending, .. } => {
                if pending.take_if(|id| *id == frame).is_some() {
                    *remaining = remaining.saturating_sub(1);
                }
                if has_pending_gpu(records) && *remaining > 0 {
                    return FrameAction::None;
                }
                let State::Draining { saved, benchmark_cvars, resolution, records, .. } =
                    mem::replace(&mut self.state, State::Idle)
                else {
                    return FrameAction::None;
                };
                let report = build_report(&records, benchmark_cvars, resolution, context);
                self.state = State::Finished(Box::new(report));
                FrameAction::Finished(saved)
            }
            #[cfg(debug_assertions)]
            State::CheckingShaders { .. } => FrameAction::None,
            State::Idle | State::Finished(_) | State::Canceled | State::Failed(_) => {
                FrameAction::None
            }
        }
    }

    pub fn needs_gpu_results(&self) -> bool {
        matches!(self.state, State::Measured { .. } | State::Draining { .. })
    }

    fn take_saved(&mut self, next: State) -> Option<SavedState> {
        if !self.is_running() {
            return None;
        }
        match mem::replace(&mut self.state, next) {
            #[cfg(debug_assertions)]
            State::CheckingShaders { saved, .. } => Some(saved),
            State::Warmup { saved, .. }
            | State::Measured { saved, .. }
            | State::Draining { saved, .. } => Some(saved),
            State::Idle | State::Finished(_) | State::Canceled | State::Failed(_) => None,
        }
    }
}

pub fn camera_at(path: &[(Vec3, Vec3)], measured_frame: u32, total: u32, fov_y: f32) -> Camera {
    let Some(&(first_position, first_forward)) = path.first() else {
        let fallback = views::fallback_view();
        return Camera {
            position: fallback.position,
            rotation: look_rotation(fallback.forward),
            fov_y,
        };
    };
    if total == 0 || path.len() < 2 {
        return Camera { position: first_position, rotation: look_rotation(first_forward), fov_y };
    }
    let progress = measured_frame.min(total) as f32 / total as f32;
    let segments = (path.len() - 1) as f32;
    let scaled = progress * segments;
    let segment = (scaled.floor() as usize).min(path.len() - 2);
    let local = (scaled - segment as f32).clamp(0.0, 1.0);
    let smooth = local * local * (3.0 - 2.0 * local);
    let (pos_a, fwd_a) = path[segment];
    let (pos_b, fwd_b) = path[segment + 1];
    let position = pos_a.lerp(pos_b, smooth);
    let dir_a = fwd_a.normalize_or(Vec3::NEG_Z);
    let dir_b = fwd_b.normalize_or(Vec3::NEG_Z);
    let forward = dir_a.lerp(dir_b, smooth).normalize_or(dir_a);
    Camera { position, rotation: look_rotation(forward), fov_y }
}

fn build_path(views: &[View]) -> Vec<(Vec3, Vec3)> {
    let mut path: Vec<(Vec3, Vec3)> =
        views.iter().take(MAX_VIEWS).map(|view| (view.position, view.forward)).collect();
    if let Some(&first) = path.first() {
        path.push(first);
    }
    path
}

fn look_rotation(forward: Vec3) -> Quat {
    let direction = forward.normalize_or(Vec3::NEG_Z);
    let yaw = (-direction.x).atan2(-direction.z).rem_euclid(TAU);
    let pitch = direction.y.asin().clamp(-MAX_PITCH, MAX_PITCH);
    Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch)
}

fn apply_gpu_results_to(records: &mut [FrameRecord], results: &[(RenderFrame, GpuFrame)]) {
    for (frame, gpu) in results {
        if let Ok(index) = records.binary_search_by_key(frame, |record| record.rendered)
            && records[index].gpu == GpuFrame::Pending
        {
            records[index].gpu = gpu.clone();
        }
    }
}

fn has_pending_gpu(records: &[FrameRecord]) -> bool {
    records.iter().rev().any(|record| record.gpu == GpuFrame::Pending)
}

fn build_report(
    records: &[FrameRecord],
    cvars: BTreeMap<&'static str, CVarValue>,
    resolution: [u32; 2],
    context: &ReportContext,
) -> BenchmarkReport {
    let summary = Summary::of(records);
    let ram_bytes = records.iter().rev().find_map(|record| record.ram);
    let vram = records.last().map(|record| mcp_bridge::vram_state(record.vram));
    BenchmarkReport {
        frames: summary.frames,
        frame_time: summary.frame_time.map(mcp_bridge::stats_ms),
        over_16_7_ms: summary.over_budget,
        spikes: summary.spikes,
        main_thread: summary.main.map(mcp_bridge::stats_ms),
        render_thread: summary.render.map(mcp_bridge::stats_ms),
        gpu: summary.gpu.map(mcp_bridge::stats_ms),
        gpu_missing: summary.gpu_missing,
        gpu_passes: summary.passes.iter().map(mcp_bridge::pass_ms).collect(),
        ram_bytes,
        vram,
        adapter: context.adapter.clone(),
        backend: context.backend.clone(),
        driver: context.driver.clone(),
        present_mode: context.present_mode.clone(),
        resolution,
        cvars,
        build: if cfg!(debug_assertions) { "dev" } else { "release" },
    }
}

#[cfg(test)]
mod tests {
    use std::{assert_matches, time::Duration};

    use profiler::{
        GpuCategory, GpuEntry, GpuEntryKind, GpuPass, GpuTimes, PassStats, RecordedFrame, Vram,
    };
    use winit::{event::MouseButton, keyboard::KeyCode};

    use super::*;
    use crate::{settings, test_scenes::correctness::default};

    fn moving_navigation() -> Navigation {
        let mut navigation = Navigation::looking_at(Vec3::new(3.0, 2.0, 5.0), Vec3::ZERO);
        navigation.button(MouseButton::Right, true, 0.0);
        navigation.key(KeyCode::KeyW, true);
        navigation.advance(Duration::from_millis(100));
        navigation
    }

    fn custom_cvars() -> Registry<Settings> {
        let mut cvars = settings::registry().unwrap();
        cvars
            .set(
                Layer::User,
                [
                    ("camera.fov", Value::Float(75.0)),
                    ("t.max_fps", Value::Int(120)),
                    ("ui.profiler_window", Value::Bool(true)),
                ],
            )
            .unwrap();
        cvars
    }

    fn context() -> ReportContext {
        ReportContext {
            adapter: "Test GPU".to_owned(),
            backend: "Vulkan".to_owned(),
            driver: "1.0".to_owned(),
            present_mode: "Immediate".to_owned(),
        }
    }

    fn record(frame: FrameId, gpu: GpuFrame) -> FrameRecord {
        FrameRecord {
            frame: RecordedFrame::new(frame.get()),
            rendered: frame.into(),
            frame_time: Some(Duration::from_millis(8)),
            input_delay: None,
            main: None,
            render: None,
            workers: Vec::new(),
            gpu,
            ram: Some(128 * 1024 * 1024),
            vram: Vram { estimated: 64 * 1024 * 1024, allocator: None, os: None },
        }
    }

    fn measured_gpu() -> GpuFrame {
        GpuFrame::Measured(GpuTimes {
            span: Duration::from_millis(4),
            passes: vec![GpuPass {
                entry: GpuEntry {
                    name: "OpaquePass",
                    kind: GpuEntryKind::Pass(GpuCategory::Opaque),
                    depth: 0,
                    stats: PassStats::default(),
                },
                start: Duration::ZERO,
                duration: Duration::from_millis(3),
            }],
        })
    }

    #[test]
    fn camera_path_is_deterministic_and_finite_across_all_frames() {
        let views = default::views();
        let path = build_path(&views);
        let fov_y = 60f32.to_radians();
        for frame in 0..=MEASURED_FRAMES {
            let first = camera_at(&path, frame, MEASURED_FRAMES, fov_y);
            let second = camera_at(&path, frame, MEASURED_FRAMES, fov_y);
            assert_eq!(first, second, "frame {frame} wasn't deterministic");
            assert!(first.position.is_finite(), "non-finite position at frame {frame}");
            assert!(first.rotation.is_finite(), "non-finite rotation at frame {frame}");
            assert!(
                (first.rotation.length() - 1.0).abs() < 1e-4,
                "unnormalized rotation at {frame}"
            );
        }
        let start = camera_at(&path, 0, MEASURED_FRAMES, fov_y);
        let end = camera_at(&path, MEASURED_FRAMES, MEASURED_FRAMES, fov_y);
        assert!(start.position.abs_diff_eq(end.position, 1e-4));
        assert!(start.position.abs_diff_eq(views[0].position, 1e-4));
        let quarter = camera_at(&path, MEASURED_FRAMES / 4, MEASURED_FRAMES, fov_y);
        assert!(quarter.position.abs_diff_eq(views[1].position, 1e-4));
    }

    #[test]
    fn start_with_fewer_than_two_views_is_rejected() {
        let mut benchmark = Benchmark::default();
        let mut navigation = moving_navigation();
        let mut render_size = RenderSize::Window;
        let mut cvars = custom_cvars();
        let original_nav = navigation.clone();
        let original_settings = *cvars.settings();
        let original_entries = cvars.entries();
        let single_view = &default::views()[..1];

        let result = benchmark.start(
            single_view,
            &mut navigation,
            &mut render_size,
            &mut cvars,
            true,
            true,
            true,
            #[cfg(debug_assertions)]
            Instant::now(),
        );
        assert_eq!(result, Err(StartError::NotEnoughViews));
        assert!(!benchmark.is_running());
        assert_eq!(navigation, original_nav);
        assert_eq!(*cvars.settings(), original_settings);
        assert_eq!(cvars.entries(), original_entries);
    }

    #[test]
    fn start_while_hidden_fails_without_modifying_state() {
        let mut benchmark = Benchmark::default();
        let views = default::views();
        let mut navigation = moving_navigation();
        let mut render_size = RenderSize::Window;
        let mut cvars = custom_cvars();
        let original_nav = navigation.clone();
        let original_settings = *cvars.settings();
        let original_entries = cvars.entries();

        let result = benchmark.start(
            &views,
            &mut navigation,
            &mut render_size,
            &mut cvars,
            true,
            false,
            true,
            #[cfg(debug_assertions)]
            Instant::now(),
        );
        assert_eq!(result, Err(StartError::WindowHidden));
        assert!(!benchmark.is_running());
        assert_matches!(benchmark.status(), BenchmarkStatus::Failed { .. });
        assert_eq!(navigation, original_nav);
        assert_eq!(*cvars.settings(), original_settings);
        assert_eq!(cvars.entries(), original_entries);
    }

    #[test]
    fn second_start_is_rejected_and_cancel_restores_saved_state() {
        let mut benchmark = Benchmark::default();
        let views = default::views();
        let mut navigation = moving_navigation();
        let mut render_size = RenderSize::Window;
        let mut cvars = custom_cvars();
        let original_nav = navigation.clone();
        let original_settings = *cvars.settings();
        let original_entries = cvars.entries();
        #[cfg(debug_assertions)]
        let now = Instant::now();

        benchmark
            .start(
                &views,
                &mut navigation,
                &mut render_size,
                &mut cvars,
                true,
                true,
                true,
                #[cfg(debug_assertions)]
                now,
            )
            .unwrap();
        assert!(benchmark.is_running());
        assert_eq!(render_size, RenderSize::Fixed(BENCHMARK_SIZE));
        assert!(!cvars.settings().panels);
        assert!(!cvars.settings().profiler_window);
        assert!(!cvars.settings().vsync);
        assert_eq!(cvars.settings().frame_limit(), None);

        let second = benchmark.start(
            &views,
            &mut navigation,
            &mut render_size,
            &mut cvars,
            false,
            true,
            true,
            #[cfg(debug_assertions)]
            now,
        );
        assert_eq!(second, Err(StartError::AlreadyRunning));

        let saved = benchmark.cancel().unwrap();
        assert!(!benchmark.is_running());
        assert_eq!(benchmark.status(), BenchmarkStatus::Canceled);
        assert_eq!(saved.navigation, original_nav);
        assert_eq!(saved.render_size, RenderSize::Window);
        assert!(saved.recording);
        cvars.restore(Layer::Session, saved.session).unwrap();
        assert_eq!(*cvars.settings(), original_settings);
        assert_eq!(cvars.entries(), original_entries);
    }

    #[test]
    fn failure_and_shader_timeout_restore_saved_state() {
        let mut benchmark = Benchmark::default();
        let views = default::views();
        let mut navigation = moving_navigation();
        let mut render_size = RenderSize::Window;
        let mut cvars = custom_cvars();
        let original_nav = navigation.clone();
        let original_settings = *cvars.settings();
        let original_entries = cvars.entries();
        #[cfg(debug_assertions)]
        let start = Instant::now();

        benchmark
            .start(
                &views,
                &mut navigation,
                &mut render_size,
                &mut cvars,
                false,
                true,
                true,
                #[cfg(debug_assertions)]
                start,
            )
            .unwrap();
        #[cfg(debug_assertions)]
        {
            assert!(
                benchmark
                    .check_timeout(start + SHADER_CHECK_LIMIT - Duration::from_millis(1))
                    .is_none()
            );
            let saved = benchmark.check_timeout(start + SHADER_CHECK_LIMIT).unwrap();
            assert_eq!(saved.navigation, original_nav);
            assert!(!saved.recording);
            assert_matches!(benchmark.status(), BenchmarkStatus::Failed { .. });
            navigation = saved.navigation;
            cvars.restore(Layer::Session, saved.session).unwrap();
            assert_eq!(*cvars.settings(), original_settings);
            assert_eq!(cvars.entries(), original_entries);

            benchmark
                .start(
                    &views,
                    &mut navigation,
                    &mut render_size,
                    &mut cvars,
                    true,
                    true,
                    true,
                    start,
                )
                .unwrap();
            assert!(benchmark.shader_check_done(Ok(())).is_none());
        }
        let saved = benchmark.fail("device lost".to_owned()).unwrap();
        assert_eq!(saved.navigation, original_nav);
        cvars.restore(Layer::Session, saved.session).unwrap();
        assert_eq!(*cvars.settings(), original_settings);
        assert_eq!(cvars.entries(), original_entries);
        assert_matches!(benchmark.status(), BenchmarkStatus::Failed { error } if error == "device lost");
    }

    #[test]
    fn full_run_collects_gpu_results_and_finishes_with_report() {
        let mut benchmark = Benchmark::default();
        let views = default::views();
        let path = build_path(&views);
        let mut navigation = moving_navigation();
        let mut render_size = RenderSize::Window;
        let mut cvars = custom_cvars();
        let original_nav = navigation.clone();
        let original_settings = *cvars.settings();
        let original_entries = cvars.entries();
        let fov_y = cvars.settings().fov_y();
        let ctx = context();

        benchmark
            .start(
                &views,
                &mut navigation,
                &mut render_size,
                &mut cvars,
                false,
                true,
                true,
                #[cfg(debug_assertions)]
                Instant::now(),
            )
            .unwrap();
        #[cfg(debug_assertions)]
        assert!(benchmark.shader_check_done(Ok(())).is_none());

        let mut frame = FrameId::FIRST;
        for step in 0..WARMUP_FRAMES {
            let camera = benchmark.begin_frame(frame, fov_y).unwrap();
            assert_eq!(camera, camera_at(&path, 0, MEASURED_FRAMES, fov_y));
            let action = benchmark.frame_presented(frame, None, &ctx);
            if step + 1 == WARMUP_FRAMES {
                assert_matches!(action, FrameAction::StartRecording);
            } else {
                assert_matches!(action, FrameAction::None);
            }
            frame = frame.next();
        }

        let mut last_measured = frame;
        for step in 0..MEASURED_FRAMES {
            let camera = benchmark.begin_frame(frame, fov_y).unwrap();
            assert_eq!(camera, camera_at(&path, step, MEASURED_FRAMES, fov_y));
            let gpu = if step + 1 == MEASURED_FRAMES { GpuFrame::Pending } else { measured_gpu() };
            let action = benchmark.frame_presented(frame, Some(record(frame, gpu)), &ctx);
            if step + 1 == MEASURED_FRAMES {
                assert_matches!(action, FrameAction::StopRecording);
                last_measured = frame;
            } else {
                assert_matches!(action, FrameAction::None);
            }
            frame = frame.next();
        }

        assert!(benchmark.begin_frame(frame, fov_y).is_some());
        benchmark.apply_gpu_results(&[(last_measured.into(), measured_gpu())]);
        let FrameAction::Finished(saved) = benchmark.frame_presented(frame, None, &ctx) else {
            panic!("expected benchmark to finish once pending GPU timestamp arrived");
        };
        assert_eq!(saved.navigation, original_nav);
        assert!(!saved.recording);
        cvars.restore(Layer::Session, saved.session).unwrap();
        assert_eq!(*cvars.settings(), original_settings);
        assert_eq!(cvars.entries(), original_entries);
        let BenchmarkStatus::Finished(report) = benchmark.status() else {
            panic!("expected finished report");
        };
        assert_eq!(report.frames, MEASURED_FRAMES as usize);
        assert_eq!(report.gpu_missing, 0);
        assert_eq!(report.resolution, [BENCHMARK_WIDTH, BENCHMARK_HEIGHT]);
        assert_eq!(report.adapter, "Test GPU");
        assert_eq!(report.present_mode, "Immediate");
        assert_eq!(report.gpu_passes.len(), 1);
        assert_eq!(report.gpu_passes[0].frames, MEASURED_FRAMES as usize);
        assert_eq!(report.cvars.get("t.max_fps"), Some(&CVarValue::Int(0)));
    }

    fn run_to_finish(benchmark: &mut Benchmark, fov_y: f32) -> SavedState {
        let ctx = context();
        let mut frame = FrameId::FIRST;
        let mut finished = None;
        for _ in 0..WARMUP_FRAMES + MEASURED_FRAMES {
            benchmark.begin_frame(frame, fov_y).unwrap();
            let record = benchmark.needs_gpu_results().then(|| record(frame, measured_gpu()));
            if let FrameAction::Finished(saved) = benchmark.frame_presented(frame, record, &ctx) {
                finished = Some(saved);
            }
            frame = frame.next();
        }
        finished.expect("expected the benchmark to finish")
    }

    #[test]
    fn finished_benchmark_restores_session_layer_exactly() {
        let mut benchmark = Benchmark::default();
        let views = default::views();
        let mut navigation = moving_navigation();
        let mut render_size = RenderSize::Window;
        let mut cvars = custom_cvars();
        cvars.set(Layer::Session, [("camera.fov", Value::Float(90.0))]).unwrap();
        let session = cvars.layer(Layer::Session);
        let fov_y = cvars.settings().fov_y();

        benchmark
            .start(
                &views,
                &mut navigation,
                &mut render_size,
                &mut cvars,
                false,
                true,
                true,
                #[cfg(debug_assertions)]
                Instant::now(),
            )
            .unwrap();
        #[cfg(debug_assertions)]
        assert!(benchmark.shader_check_done(Ok(())).is_none());
        let saved = run_to_finish(&mut benchmark, fov_y);

        render_size = saved.render_size;
        cvars.restore(Layer::Session, saved.session).unwrap();
        assert_eq!(cvars.layer(Layer::Session), session);
        assert_eq!(render_size, RenderSize::Window);
        assert_eq!(cvars.settings().fov_degrees, 90.0);
    }

    #[test]
    fn report_resolution_follows_render_scale() {
        let mut benchmark = Benchmark::default();
        let views = default::views();
        let mut navigation = moving_navigation();
        let mut render_size = RenderSize::Window;
        let mut cvars = custom_cvars();
        cvars.set(Layer::User, [("r.render_scale", Value::Float(0.5))]).unwrap();
        let fov_y = cvars.settings().fov_y();

        benchmark
            .start(
                &views,
                &mut navigation,
                &mut render_size,
                &mut cvars,
                false,
                true,
                true,
                #[cfg(debug_assertions)]
                Instant::now(),
            )
            .unwrap();
        #[cfg(debug_assertions)]
        assert!(benchmark.shader_check_done(Ok(())).is_none());
        run_to_finish(&mut benchmark, fov_y);

        let BenchmarkStatus::Finished(report) = benchmark.status() else {
            panic!("expected finished report");
        };
        assert_eq!(report.resolution, [960, 540]);
    }
}
