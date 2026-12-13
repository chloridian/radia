use std::{collections::BTreeMap, sync::Arc};

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize, Serializer};
use thiserror::Error;

pub const PAGE_LIMIT: usize = 100;
pub const PROFILE_FRAMES: u32 = 2000;
pub const MAX_READ_PIXELS: usize = 256;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct ChangeId(u64);

impl ChangeId {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct CaptureId(u64);

impl CaptureId {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    Read(Read),
    GetChange(ChangeId),
    Change(ChangeId, Change),
    ListScenes(Page),
    OpenScene { target: SceneTarget, wait: bool },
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneTarget {
    Name(String),
    Path(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Read {
    State { check_shaders: bool },
    Objects(Page),
    Resources,
    Logs(LogQuery),
    Profile(ProfileQuery),
    CVars,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Camera(CameraChange),
    SetCVars(BTreeMap<String, CVarValue>),
    ResetCVars { user: bool },
    RenderSize(RenderSizeChange),
    TimeOfDay { hours: Option<f32>, scale: Option<f32> },
    SetTimeFrozen(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderSizeChange {
    Window,
    Fixed { width: u32, height: u32 },
}

#[derive(Debug, Clone, PartialEq)]
pub enum CameraChange {
    View(String),
    Look { position: [f32; 3], forward: [f32; 3] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub offset: usize,
    pub limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogQuery {
    pub after: u64,
    pub min_level: LogLevel,
    pub limit: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProfileQuery {
    pub frames: u32,
    pub recent: usize,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize, JsonSchema,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CVarValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Vec2([f64; 2]),
    Vec3([f64; 3]),
    Vec4([f64; 4]),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureTarget {
    #[default]
    Final,
    Texture(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaptureChannel {
    #[default]
    Rgb,
    R,
    G,
    B,
    A,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CaptureArgs {
    #[schemars(
        description = "What to capture: \"final\" (default) or {\"texture\": \"<name>\"} from list_resources."
    )]
    pub target: Option<CaptureTarget>,
    #[schemars(
        description = "Optional view mode for this capture only, using r.view_mode's names (for example \"ao\")."
    )]
    pub view_mode: Option<String>,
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
        description = "Wait until the open scene has finished loading before capturing, within the call's 60 s limit. Defaults to true. Set to false to capture straight away; the result then has scene_loading set."
    )]
    pub wait_for_loading: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadPixelsArgs {
    #[schemars(description = "ID of a saved capture returned by capture.")]
    pub capture: CaptureId,
    #[schemars(description = "From 1 to 256 pixel coordinates as [x, y] pairs (origin top-left).")]
    pub pixels: Vec<[u32; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, JsonSchema)]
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

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    State(Box<State>),
    Change(ChangeId, ChangeStatus),
    Objects(Objects),
    Scenes(SceneList),
    Scene(Box<SceneState>),
    Environment(EnvironmentState),
    Resources(Box<Resources>),
    Logs(Logs),
    Profile(Box<Profile>),
    CVars(Vec<CVarState>),
    Capture { metadata: Box<CaptureMetadata>, png: Arc<[u8]> },
    Pixels(PixelRead),
    Compare { report: Box<CompareReport>, png: Vec<u8> },
    Recording(bool),
    Benchmark(Box<BenchmarkStatus>),
    DeviceLossSimulated(u64),
    Quitting,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ChangeStatus {
    Waiting,
    Applied { frame: u64 },
    Failed { error: String },
    NotApplied { reason: String },
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct State {
    pub frame: Option<u64>,
    pub build: &'static str,
    pub scene: Option<SceneState>,
    pub environment: EnvironmentState,
    pub time_of_day: Option<TimeOfDayState>,
    pub time_frozen: bool,
    pub camera: CameraState,
    pub saved_views: Vec<SavedViewState>,
    pub cvars: BTreeMap<&'static str, CVarValue>,
    pub render_size: Option<[u32; 2]>,
    pub capabilities: Option<Capabilities>,
    pub draw_error: Option<String>,
    pub profiler_recording: bool,
    pub benchmark_running: bool,
    pub device_generation: Option<u64>,
    pub device_recovering: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct TimeOfDayState {
    pub hours: f32,
    pub scale: f32,
    pub tilt: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SavedViewState {
    pub name: String,
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub fov_degrees: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SceneList {
    pub total: usize,
    pub scenes: Vec<SceneEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SceneEntry {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneLoadStatus {
    Loading,
    Loaded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SceneState {
    pub name: String,
    pub path: Option<String>,
    pub load_id: Option<u64>,
    pub status: SceneLoadStatus,
    pub jobs_submitted: usize,
    pub jobs_waiting: usize,
    pub jobs_loaded: usize,
    pub error_count: usize,
    pub errors: Vec<String>,
    pub upload_pending_bytes: u64,
    pub cpu_budget_in_use_bytes: u64,
    pub cpu_budget_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvironmentState {
    pub mode: &'static str,
    pub path: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CameraState {
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub fov_degrees: f32,
    pub speed: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Capabilities {
    pub wireframe: bool,
    pub timestamps: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CVarState {
    pub name: &'static str,
    pub help: &'static str,
    pub kind: &'static str,
    pub min: Option<f64>,
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<&'static str>,
    pub value: CVarValue,
    pub source: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Objects {
    pub total: usize,
    pub next_offset: Option<usize>,
    pub objects: Vec<ObjectState>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ObjectState {
    pub id: u64,
    pub position: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
    pub mesh: u32,
    pub material: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Resources {
    pub frame: Option<u64>,
    pub textures: Vec<TextureResource>,
    pub passes: Vec<PassResource>,
    pub pipelines: Vec<&'static str>,
    pub memory: Option<MemoryResource>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PassResource {
    pub name: &'static str,
    pub category: &'static str,
    pub reads: Vec<&'static str>,
    pub writes: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MemoryResource {
    pub total_bytes: u64,
    pub limit_bytes: u64,
    pub pooled_textures: usize,
    pub categories: Vec<CategoryMemory>,
    pub vram: VramState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CategoryMemory {
    pub category: &'static str,
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Logs {
    pub entries: Vec<LogEntry>,
    pub next_after: u64,
    pub removed: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LogEntry {
    pub number: u64,
    pub uptime_ms: u64,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StatsMs {
    pub mean: f64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PassMs {
    pub name: &'static str,
    pub mean_ms: f64,
    pub frames: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct VramState {
    pub estimated_bytes: u64,
    pub allocated_bytes: Option<u64>,
    pub os_usage_bytes: Option<u64>,
    pub os_budget_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FrameState {
    pub frame: u64,
    pub frame_time_ms: Option<f64>,
    pub main_thread_ms: Option<f64>,
    pub render_thread_ms: Option<f64>,
    pub gpu_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PixelValue {
    Finite(f64),
    Nan,
    Infinity,
    NegInfinity,
}

impl PixelValue {
    #[must_use]
    pub fn from_f32(value: f32) -> Self {
        Self::from_f64(f64::from(value))
    }

    #[must_use]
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PixelSample {
    pub x: u32,
    pub y: u32,
    pub values: Vec<PixelValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PixelRead {
    pub capture: CaptureId,
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
    pub pixels: Vec<PixelSample>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CaptureMetadata {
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
    pub scene_loading: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CompareReport {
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

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum BenchmarkStatus {
    Idle,
    Running { phase: &'static str, frame: u32, total: u32 },
    Finished(Box<BenchmarkReport>),
    Canceled,
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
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
    pub cvars: BTreeMap<&'static str, CVarValue>,
    pub build: &'static str,
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum ToolError {
    #[error("busy: too many requests are waiting, try again")]
    Busy,
    #[error("timed_out: the engine didn't answer in time")]
    TimedOut,
    #[error("closed: the engine is closing")]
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
    #[error("invalid_scene: {0}")]
    InvalidScene(String),
    #[error("scene_loading: a scene is still loading")]
    SceneLoading,
    #[error("superseded: a newer open_scene replaced this one")]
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
            cvars: BTreeMap::from([
                ("r.view_mode", CVarValue::Text("lit".to_owned())),
                ("r.vsync", CVarValue::Bool(false)),
                ("t.max_fps", CVarValue::Int(0)),
            ]),
            build: "dev",
        };
        let finished = BenchmarkStatus::Finished(Box::new(report));
        let json = serde_json::to_string(&finished).expect("serialize finished failed");
        assert!(json.contains(r#""status":"finished""#), "{json}");
        assert!(json.contains(r#""frames":1800"#), "{json}");
        assert!(json.contains(r#""r.view_mode":"lit""#), "{json}");
    }

    #[test]
    fn scene_tool_errors_display_expected_codes() {
        let cases = [
            (ToolError::InvalidScene("bad json".to_owned()), "invalid_scene: bad json"),
            (ToolError::SceneLoading, "scene_loading: a scene is still loading"),
            (ToolError::Superseded, "superseded: a newer open_scene replaced this one"),
        ];
        for (error, expected) in cases {
            assert_eq!(error.to_string(), expected);
        }
    }

    #[test]
    fn scene_state_serializes_status_in_snake_case() {
        let state = SceneState {
            name: "sponza".to_owned(),
            path: Some("scenes/sponza.scn".to_owned()),
            load_id: Some(1),
            status: SceneLoadStatus::Loading,
            jobs_submitted: 2,
            jobs_waiting: 1,
            jobs_loaded: 1,
            error_count: 0,
            errors: Vec::new(),
            upload_pending_bytes: 512,
            cpu_budget_in_use_bytes: 1024,
            cpu_budget_bytes: 2048,
        };
        let json = serde_json::to_string(&state).expect("serialize scene state failed");
        assert!(json.contains(r#""status":"loading""#), "{json}");
        assert!(json.contains(r#""name":"sponza""#), "{json}");
    }

    #[test]
    fn scene_list_serializes_scenes() {
        let list = SceneList {
            total: 1,
            scenes: vec![SceneEntry {
                name: "sponza".to_owned(),
                path: "scenes/sponza.scn".to_owned(),
            }],
        };
        let json = serde_json::to_string(&list).expect("serialize scene list failed");
        assert!(json.contains(r#""total":1"#), "{json}");
        assert!(
            json.contains(r#""scenes":[{"name":"sponza","path":"scenes/sponza.scn"}]"#),
            "{json}"
        );
    }

    #[test]
    fn cvar_value_json_keeps_its_type() {
        let cases = [
            ("true", CVarValue::Bool(true)),
            ("2", CVarValue::Int(2)),
            ("2.5", CVarValue::Float(2.5)),
            (r#""agx""#, CVarValue::Text("agx".to_owned())),
            ("[1.0,0.5]", CVarValue::Vec2([1.0, 0.5])),
            ("[1.0,0.5,0.0]", CVarValue::Vec3([1.0, 0.5, 0.0])),
            ("[1.0,0.5,0.0,0.25]", CVarValue::Vec4([1.0, 0.5, 0.0, 0.25])),
        ];
        for (json, expected) in cases {
            let parsed: CVarValue =
                serde_json::from_str(json).expect("deserialize cvar value failed");
            assert_eq!(parsed, expected, "{json}");
            let serialized = serde_json::to_string(&parsed).expect("serialize cvar value failed");
            assert_eq!(serialized, json);
        }
    }
}
