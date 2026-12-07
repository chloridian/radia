use std::sync::Arc;

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;

pub const PAGE_LIMIT: usize = 100;
pub const PROFILE_FRAMES: u32 = 2000;
pub const MAX_READ_PIXELS: usize = 256;

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ChangeId(u64);

impl ChangeId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct CaptureId(u64);

impl CaptureId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Read(Read),
    GetChange(ChangeId),
    Change(ChangeId, Change),
    ListMaps(Page),
    OpenMap { target: MapTarget, wait: bool },
    SetEnvironment { path: Option<String> },
    Capture(CaptureArgs),
    ReadPixels(ReadPixelsArgs),
    CompareCaptures(CompareCapturesArgs),
    SetRecording(bool),
    StartBenchmark,
    GetBenchmark,
    CancelBenchmark,
    SimulateDeviceLoss,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapTarget {
    Name(String),
    Path(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Read {
    State { check_shaders: bool },
    Objects(Page),
    Resources,
    Logs(LogQuery),
    Profile(ProfileQuery),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Camera(CameraChange),
    Settings(SettingsChange),
    ResetSettings,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CameraChange {
    View(String),
    Look { position: [f32; 3], forward: [f32; 3] },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub offset: usize,
    pub limit: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogQuery {
    pub after: u64,
    pub min_level: LogLevel,
    pub limit: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileQuery {
    pub frames: u32,
    pub recent: usize,
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Trace,
    Debug,
    #[default]
    Info,
    Warn,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RenderSize {
    Window,
    Fixed { width: u32, height: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrameLimit {
    Off,
    Fps(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ToneMapper {
    Agx,
    PbrNeutral,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DebugView {
    Lit,
    BaseColor,
    Normal,
    Roughness,
    Metallic,
    Depth,
    Brightness,
    Wireframe,
    ShadowCascades,
    ContactShadows,
    AmbientOcclusion,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureTarget {
    #[default]
    Final,
    Texture(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureChannel {
    #[default]
    Rgb,
    R,
    G,
    B,
    A,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CaptureArgs {
    #[schemars(
        description = "What to capture: \"final\" (default) or {\"texture\": \"<name>\"} from list_resources."
    )]
    pub target: Option<CaptureTarget>,
    #[schemars(description = "Optional debug view override for this capture only.")]
    pub debug_view: Option<DebugView>,
    #[schemars(
        description = "Channel to visualize in the PNG: \"rgb\" (default), \"r\", \"g\", \"b\", or \"a\"."
    )]
    pub channel: Option<CaptureChannel>,
    #[schemars(
        description = "Visualization [min, max] range mapped to 0..1 in the PNG. Both values must be finite with min < max."
    )]
    pub range: Option<[f32; 2]>,
    #[schemars(
        description = "Wait until the rendered frame is at least this frame ID. Never returns an older frame."
    )]
    pub after_frame: Option<u64>,
    #[schemars(
        description = "In dev builds, capture using the last working shaders even when the latest shader edit has errors. Defaults to false."
    )]
    pub allow_stale_shaders: Option<bool>,
    #[schemars(
        description = "In dev builds, run an immediate shader check before capturing when allow_stale_shaders is false. Ignored in release builds. Defaults to true when allow_stale_shaders is false."
    )]
    pub check_shaders: Option<bool>,
    #[schemars(
        description = "Wait until the open map has finished loading before capturing, within the call's 60 s limit. Defaults to true. Set to false to capture straight away; the result then has map_loading set."
    )]
    pub wait_for_loading: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadPixelsArgs {
    #[schemars(description = "ID of a saved capture returned by capture.")]
    pub capture: CaptureId,
    #[schemars(description = "From 1 to 256 pixel coordinates as [x, y] pairs (origin top-left).")]
    pub pixels: Vec<[u32; 2]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompareCapturesArgs {
    #[schemars(description = "ID of the first saved capture.")]
    pub a: CaptureId,
    #[schemars(description = "ID of the second saved capture.")]
    pub b: CaptureId,
    #[schemars(
        description = "Multiplier for the difference image. Must be finite and greater than 0. Defaults to 1.0."
    )]
    pub gain: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LightChange {
    #[schemars(description = "Direction toward the light. Normalized; can't be zero.")]
    pub direction: Option<[f32; 3]>,
    #[schemars(description = "Linear color, each channel from 0 to 1.")]
    pub color: Option<[f32; 3]>,
    #[schemars(description = "Illuminance in lux, from 0 to 200,000.")]
    pub illuminance: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SettingsChange {
    #[schemars(description = "Exposure as EV100, from -10 to 24.")]
    pub ev100: Option<f32>,
    pub light: Option<LightChange>,
    #[schemars(description = "Vertical field of view in degrees, from 30 to 100.")]
    pub fov_degrees: Option<f32>,
    #[schemars(description = "\"window\", or a fixed size from 256 to 4096 on each side.")]
    pub render_size: Option<RenderSize>,
    #[schemars(description = "\"off\", or {\"fps\": n} from 30 to 1000.")]
    pub frame_limit: Option<FrameLimit>,
    pub vsync: Option<bool>,
    pub tone_mapper: Option<ToneMapper>,
    pub debug_view: Option<DebugView>,
    pub show_ground: Option<bool>,
    pub shadows: Option<bool>,
    pub contact_shadows: Option<bool>,
    pub ambient_occlusion: Option<bool>,
    #[schemars(description = "HDR environment intensity multiplier, from 0 to 100,000.")]
    pub sky_intensity: Option<f32>,
    #[schemars(description = "HDR environment azimuth rotation in degrees, from 0 to 360.")]
    pub sky_rotation_degrees: Option<f32>,
    pub panels: Option<bool>,
    pub profiler_window: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    State(Box<State>),
    Change(ChangeId, ChangeStatus),
    Objects(Objects),
    Maps(MapList),
    Map(Box<MapState>),
    Environment(EnvironmentState),
    Resources(Box<Resources>),
    Logs(Logs),
    Profile(Box<Profile>),
    Capture { info: Box<CaptureInfo>, png: Arc<[u8]> },
    Pixels(PixelRead),
    Compare { info: Box<CompareInfo>, png: Vec<u8> },
    Recording(bool),
    Benchmark(Box<BenchmarkStatus>),
    DeviceLossSimulated(u64),
    Quitting,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ChangeStatus {
    Waiting,
    Applied { frame: u64 },
    Failed { error: String },
    NotApplied { reason: String },
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct State {
    pub frame: Option<u64>,
    pub build: &'static str,
    pub map: Option<MapState>,
    pub environment: EnvironmentState,
    pub camera: CameraState,
    pub saved_views: Vec<SavedViewState>,
    pub settings: SettingsState,
    pub capabilities: Option<Capabilities>,
    pub draw_error: Option<String>,
    pub profiler_recording: bool,
    pub benchmark_running: bool,
    pub device_generation: Option<u64>,
    pub device_recovering: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SavedViewState {
    pub name: String,
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub fov_degrees: Option<f32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MapList {
    pub total: usize,
    pub maps: Vec<MapEntry>,
    pub recent: Vec<MapEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MapEntry {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MapLoadStatus {
    Loading,
    Loaded,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MapState {
    pub name: String,
    pub path: Option<String>,
    pub scene: Option<u64>,
    pub status: MapLoadStatus,
    pub jobs_submitted: usize,
    pub jobs_waiting: usize,
    pub jobs_loaded: usize,
    pub error_count: usize,
    pub errors: Vec<String>,
    pub upload_pending_bytes: u64,
    pub cpu_budget_in_use_bytes: u64,
    pub cpu_budget_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EnvironmentState {
    pub mode: &'static str,
    pub path: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CameraState {
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub fov_degrees: f32,
    pub speed: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Capabilities {
    pub wireframe: bool,
    pub timestamps: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SettingsState {
    pub ev100: f32,
    pub light: LightState,
    pub fov_degrees: f32,
    pub render_size: RenderSize,
    pub frame_limit: FrameLimit,
    pub vsync: bool,
    pub tone_mapper: ToneMapper,
    pub debug_view: DebugView,
    pub show_ground: bool,
    pub shadows: bool,
    pub contact_shadows: bool,
    pub ambient_occlusion: bool,
    pub sky_intensity: f32,
    pub sky_rotation_degrees: f32,
    pub panels: bool,
    pub profiler_window: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LightState {
    pub direction: [f32; 3],
    pub color: [f32; 3],
    pub illuminance: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Objects {
    pub total: usize,
    pub next_offset: Option<usize>,
    pub objects: Vec<ObjectState>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ObjectState {
    pub id: u64,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub mesh: u32,
    pub material: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Resources {
    pub frame: Option<u64>,
    pub textures: Vec<TextureResource>,
    pub passes: Vec<PassResource>,
    pub pipelines: Vec<&'static str>,
    pub memory: Option<MemoryResource>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TextureResource {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub samples: u32,
    pub mips: u32,
    pub slot: Option<usize>,
    pub copyable: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PassResource {
    pub name: &'static str,
    pub category: &'static str,
    pub reads: Vec<&'static str>,
    pub writes: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MemoryResource {
    pub total_bytes: u64,
    pub limit_bytes: u64,
    pub pooled_textures: usize,
    pub categories: Vec<CategoryMemory>,
    pub vram: VramState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CategoryMemory {
    pub category: &'static str,
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Logs {
    pub entries: Vec<LogEntry>,
    pub next_after: u64,
    pub removed: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LogEntry {
    pub number: u64,
    pub uptime_ms: u64,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Profile {
    pub recording: bool,
    pub frames: usize,
    pub frame_time: Option<StatsMs>,
    pub over_16_7_ms: usize,
    pub spikes: usize,
    pub input_delay: Option<StatsMs>,
    pub main_thread: Option<StatsMs>,
    pub render_thread: Option<StatsMs>,
    pub gpu: Option<StatsMs>,
    pub gpu_missing: usize,
    pub dropped_timings: u64,
    pub gpu_passes: Vec<PassMs>,
    pub ram_bytes: Option<u64>,
    pub vram: Option<VramState>,
    pub recent: Vec<FrameState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct StatsMs {
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PassMs {
    pub name: &'static str,
    pub mean_ms: f64,
    pub frames: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct VramState {
    pub estimated_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub os_usage_bytes: Option<u64>,
    pub os_budget_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FrameState {
    pub frame: u64,
    pub frame_time_ms: Option<f64>,
    pub main_thread_ms: Option<f64>,
    pub render_thread_ms: Option<f64>,
    pub gpu_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PixelValue {
    Finite(f64),
    Nan,
    Infinity,
    NegInfinity,
}

impl PixelValue {
    pub fn from_f32(value: f32) -> Self {
        Self::from_f64(f64::from(value))
    }

    pub fn from_f64(value: f64) -> Self {
        if value.is_nan() {
            Self::Nan
        } else if value.is_infinite() {
            if value.is_sign_positive() { Self::Infinity } else { Self::NegInfinity }
        } else {
            Self::Finite(value)
        }
    }
}

impl Serialize for PixelValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match *self {
            Self::Finite(value) => serializer.serialize_f64(value),
            Self::Nan => serializer.serialize_str("NaN"),
            Self::Infinity => serializer.serialize_str("Infinity"),
            Self::NegInfinity => serializer.serialize_str("-Infinity"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PixelSample {
    pub x: u32,
    pub y: u32,
    pub values: Vec<PixelValue>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct PixelRead {
    pub capture: CaptureId,
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
    pub pixels: Vec<PixelSample>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CaptureInfo {
    pub capture: CaptureId,
    pub frame: u64,
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
    pub target: CaptureTarget,
    pub channel: CaptureChannel,
    pub range: Option<[f32; 2]>,
    pub png_bytes: usize,
    pub stale_shaders: bool,
    pub shader_error: Option<String>,
    pub map_loading: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CompareInfo {
    pub a: CaptureId,
    pub b: CaptureId,
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
    pub gain: f32,
    pub mae: f64,
    pub rmse: f64,
    pub max_abs_error: f64,
    pub different_pixels: u64,
    pub total_pixels: u64,
    pub png_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BenchmarkStatus {
    Idle,
    Running { phase: &'static str, frame: u32, total: u32 },
    Finished(Box<BenchmarkReport>),
    Canceled,
    Failed { error: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BenchmarkReport {
    pub frames: usize,
    pub frame_time: Option<StatsMs>,
    pub over_16_7_ms: usize,
    pub spikes: usize,
    pub main_thread: Option<StatsMs>,
    pub render_thread: Option<StatsMs>,
    pub gpu: Option<StatsMs>,
    pub gpu_missing: usize,
    pub gpu_passes: Vec<PassMs>,
    pub ram_bytes: Option<u64>,
    pub vram: Option<VramState>,
    pub adapter: String,
    pub backend: String,
    pub driver: String,
    pub present_mode: String,
    pub resolution: [u32; 2],
    pub settings: SettingsState,
    pub build: &'static str,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum ToolError {
    #[error("busy: too many requests are waiting, try again")]
    Busy,
    #[error("timed_out: Radia didn't answer in time")]
    TimedOut,
    #[error("closed: Radia is closing")]
    Closed,
    #[error("invalid_arguments: {0}")]
    InvalidArguments(String),
    #[error("window_hidden: {0}")]
    WindowHidden(String),
    #[error("benchmark_running: a benchmark is running")]
    BenchmarkRunning,
    #[error("no_working_shaders: no shaders have compiled successfully yet")]
    NoWorkingShaders,
    #[error("shader_error: {0}")]
    ShaderError(String),
    #[error("device_lost: {0}")]
    DeviceLost(String),
    #[error("not_found: {0}")]
    NotFound(String),
    #[error("too_large: {0}")]
    TooLarge(String),
    #[error("out_of_memory: {0}")]
    OutOfMemory(String),
    #[error("capture_failed: {0}")]
    CaptureFailed(String),
    #[error("invalid_map: {0}")]
    InvalidMap(String),
    #[error("map_loading: a map is still loading")]
    MapLoading,
    #[error("superseded: a newer open_map replaced this one")]
    Superseded,
}

#[cfg(test)]
mod tests {
    use rmcp::serde_json;

    use super::*;

    #[test]
    fn pixel_value_serializes_finite_as_number_and_non_finite_as_string() {
        let values = [
            PixelValue::from_f32(1.5),
            PixelValue::from_f32(f32::INFINITY),
            PixelValue::from_f32(f32::NEG_INFINITY),
            PixelValue::from_f32(f32::NAN),
        ];
        let json = serde_json::to_string(&values).expect("serialize pixel values failed");
        assert_eq!(json, r#"[1.5,"Infinity","-Infinity","NaN"]"#);
    }

    #[test]
    fn benchmark_status_serializes_with_status_tag() {
        let running = BenchmarkStatus::Running { phase: "warmup", frame: 10, total: 300 };
        let json = serde_json::to_string(&running).expect("serialize running failed");
        assert_eq!(json, r#"{"status":"running","phase":"warmup","frame":10,"total":300}"#);

        let report = BenchmarkReport {
            frames: 1800,
            frame_time: None,
            over_16_7_ms: 0,
            spikes: 0,
            main_thread: None,
            render_thread: None,
            gpu: None,
            gpu_missing: 0,
            gpu_passes: Vec::new(),
            ram_bytes: None,
            vram: None,
            adapter: "GPU".to_owned(),
            backend: "Vulkan".to_owned(),
            driver: "1.0".to_owned(),
            present_mode: "Immediate".to_owned(),
            resolution: [1920, 1080],
            settings: SettingsState {
                ev100: 10.0,
                light: LightState {
                    direction: [0.0, 1.0, 0.0],
                    color: [1.0, 1.0, 1.0],
                    illuminance: 1000.0,
                },
                fov_degrees: 60.0,
                render_size: RenderSize::Fixed { width: 1920, height: 1080 },
                frame_limit: FrameLimit::Off,
                vsync: false,
                tone_mapper: ToneMapper::Agx,
                debug_view: DebugView::Lit,
                show_ground: true,
                shadows: true,
                contact_shadows: true,
                ambient_occlusion: true,
                sky_intensity: 1.0,
                sky_rotation_degrees: 0.0,
                panels: false,
                profiler_window: false,
            },
            build: "dev",
        };
        let finished = BenchmarkStatus::Finished(Box::new(report));
        let json = serde_json::to_string(&finished).expect("serialize finished failed");
        assert!(json.contains(r#""status":"finished""#), "{json}");
        assert!(json.contains(r#""frames":1800"#), "{json}");
    }

    #[test]
    fn map_tool_errors_display_expected_codes() {
        let cases = [
            (ToolError::InvalidMap("bad json".to_owned()), "invalid_map: bad json"),
            (ToolError::MapLoading, "map_loading: a map is still loading"),
            (ToolError::Superseded, "superseded: a newer open_map replaced this one"),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn map_state_serializes_status_in_snake_case() {
        let state = MapState {
            name: "sponza".to_owned(),
            path: Some("lib/maps/sponza.map".to_owned()),
            scene: Some(1),
            status: MapLoadStatus::Loading,
            jobs_submitted: 2,
            jobs_waiting: 1,
            jobs_loaded: 1,
            error_count: 0,
            errors: Vec::new(),
            upload_pending_bytes: 512,
            cpu_budget_in_use_bytes: 1024,
            cpu_budget_bytes: 2048,
        };
        let json = serde_json::to_string(&state).expect("serialize map state failed");
        assert!(json.contains(r#""status":"loading""#), "{json}");
        assert!(json.contains(r#""name":"sponza""#), "{json}");
    }

    #[test]
    fn map_list_serializes_maps_and_recent() {
        let list = MapList {
            total: 2,
            maps: vec![MapEntry { name: "sponza".to_owned(), path: "maps/sponza.map".to_owned() }],
            recent: vec![MapEntry {
                name: "bistro".to_owned(),
                path: "other/bistro.map".to_owned(),
            }],
        };
        let json = serde_json::to_string(&list).expect("serialize map list failed");
        assert!(json.contains(r#""total":2"#), "{json}");
        assert!(json.contains(r#""maps":[{"name":"sponza","path":"maps/sponza.map"}]"#), "{json}");
        assert!(
            json.contains(r#""recent":[{"name":"bistro","path":"other/bistro.map"}]"#),
            "{json}"
        );
    }

    #[test]
    fn ambient_occlusion_setting_and_debug_view_round_trip_json() {
        let view_json = serde_json::to_string(&DebugView::AmbientOcclusion)
            .expect("serialize ambient occlusion debug view failed");
        assert_eq!(view_json, r#""ambient_occlusion""#);
        let parsed_view: DebugView =
            serde_json::from_str(&view_json).expect("deserialize debug view failed");
        assert_eq!(parsed_view, DebugView::AmbientOcclusion);

        let change: SettingsChange =
            serde_json::from_str(r#"{"ambient_occlusion":false,"debug_view":"ambient_occlusion"}"#)
                .expect("deserialize settings change failed");
        assert_eq!(change.ambient_occlusion, Some(false));
        assert_eq!(change.debug_view, Some(DebugView::AmbientOcclusion));
    }
}
