use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext, wrapper::Parameters},
    model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock},
    schemars::{self, JsonSchema},
    service::RequestContext,
    tool, tool_handler, tool_router,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::{
    queue::Queue,
    request::{
        CVarValue, CameraChange, CaptureArgs, CaptureTarget, Change, ChangeId, ChangeStatus,
        CompareCapturesArgs, LogLevel, LogQuery, MAX_READ_PIXELS, PAGE_LIMIT, PROFILE_FRAMES, Page,
        ProfileQuery, Read, ReadPixelsArgs, RenderSizeChange, Reply, Request, SceneTarget,
        ToolError,
    },
};

pub(crate) const CALLS_AT_ONCE: usize = 8;
const DEFAULT_LIMIT: Duration = Duration::from_secs(10);
const WAIT_LIMIT: Duration = Duration::from_secs(60);
const DEFAULT_PROFILE_FRAMES: u32 = 120;
const MAX_TEXTURE_NAME: usize = 128;
const MAX_VIEW_NAME: usize = 128;
const MAX_SCENE_NAME: usize = 128;
const MAX_SCENE_PATH: usize = 1024;
const MAX_CVAR_NAME: usize = 64;
const MAX_CVARS_PER_SET: usize = 256;
const MAX_TIME_OF_DAY_HOURS: f32 = 24.0;
const MAX_TIME_OF_DAY_SCALE: f32 = 1440.0;

#[derive(Clone)]
pub(crate) struct Tools {
    queue: Arc<Queue>,
    calls: Arc<Semaphore>,
    changes: Arc<AtomicU64>,
    tool_router: ToolRouter<Self>,
}
#[tool_router]
impl Tools {
    pub(crate) fn new(queue: Queue) -> Self {
        Self {
            queue: Arc::new(queue),
            calls: Arc::new(Semaphore::new(CALLS_AT_ONCE)),
            changes: Arc::new(AtomicU64::new(0)),
            tool_router: Self::tool_router(),
        }
    }

    #[tool(
        description = "Gets the current frame, build type, camera, time of day, console variables, the open scene's cameras, GPU capabilities, device status, benchmark status, render size and draw errors. In dev builds, set check_shaders to run an immediate shader check first."
    )]
    async fn get_state(
        &self,
        Parameters(args): Parameters<GetStateArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let check_shaders = args.check_shaders.unwrap_or(false);
        self.read(Request::Read(Read::State { check_shaders }), cancel).await
    }

    #[tool(
        description = "Gets the result of an earlier change: waiting, applied with the first frame that uses it, failed, not applied, or unknown. The last 256 results are kept."
    )]
    async fn get_change(
        &self,
        Parameters(args): Parameters<GetChangeArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.read(Request::GetChange(args.change), cancel).await
    }

    #[tool(
        description = "Moves the camera to one of the open scene's cameras by name, or to a position looking in a direction. Stops any camera movement. Returns the change ID and the first frame that uses it."
    )]
    async fn set_camera(
        &self,
        Parameters(args): Parameters<SetCameraArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let camera = match (args.view, args.position, args.forward) {
            (Some(view), None, None) => {
                if view.is_empty() || view.len() > MAX_VIEW_NAME {
                    return Ok(failed(&ToolError::InvalidArguments(
                        "view name must be non-empty and at most 128 bytes".to_owned(),
                    )));
                }
                CameraChange::View(view)
            }
            (None, Some(position), Some(forward)) => CameraChange::Look { position, forward },
            _ => {
                return Ok(failed(&ToolError::InvalidArguments(
                    "give either view, or both position and forward".to_owned(),
                )));
            }
        };
        self.change(Change::Camera(camera), cancel).await
    }

    #[tool(
        description = "Renders at a fixed size, or follows the window when width and height are omitted. r.render_scale still applies. Returns the change ID and the first frame that uses it."
    )]
    async fn set_render_size(
        &self,
        Parameters(args): Parameters<SetRenderSizeArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let size = match (args.width, args.height) {
            (None, None) => RenderSizeChange::Window,
            (Some(width), Some(height)) => RenderSizeChange::Fixed { width, height },
            _ => {
                return Ok(failed(&ToolError::InvalidArguments(
                    "give both width and height, or neither".to_owned(),
                )));
            }
        };
        self.change(Change::RenderSize(size), cancel).await
    }

    #[tool(
        description = "Sets the scene's time-of-day clock hours (0 to 24) and/or scale in game-minutes per real second (-1440 to 1440; 0 pauses). Returns the change ID and the first frame that uses it."
    )]
    async fn set_time_of_day(
        &self,
        Parameters(args): Parameters<SetTimeOfDayArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        if let Err(error) = validate_time_of_day(args.hours, args.scale) {
            return Ok(failed(&error));
        }
        self.change(Change::TimeOfDay { hours: args.hours, scale: args.scale }, cancel).await
    }

    #[tool(
        description = "Freezes or unfreezes simulation time (cloud wind and time-of-day progression) for deterministic captures. Returns the change ID and the first frame that uses it."
    )]
    async fn set_time_frozen(
        &self,
        Parameters(args): Parameters<SetTimeFrozenArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.change(Change::SetTimeFrozen(args.frozen), cancel).await
    }

    #[tool(
        description = "Lists console variables with their value, type, range or names, help and the layer the value comes from."
    )]
    async fn get_cvars(
        &self,
        Parameters(args): Parameters<GetCVarsArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let prefix = args.prefix.unwrap_or_default();
        if prefix.len() > MAX_CVAR_NAME {
            return Ok(failed(&ToolError::InvalidArguments(
                "prefix must be at most 64 bytes".to_owned(),
            )));
        }
        match self.queue.call(Request::Read(Read::CVars), cancel, DEFAULT_LIMIT).await {
            Ok(Reply::CVars(mut cvars)) => {
                cvars.retain(|cvar| cvar.name.starts_with(&prefix));
                json(cvars)
            }
            Ok(_) => Err(ErrorData::internal_error("the engine sent the wrong reply", None)),
            Err(error) => Ok(failed(&error)),
        }
    }

    #[tool(
        description = "Sets console variables for this session. Scene values, such as env.*, last until the next scene opens. If any value is invalid, nothing changes. Returns the change ID and the first frame that uses it."
    )]
    async fn set_cvars(
        &self,
        Parameters(args): Parameters<SetCVarsArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        if args.values.is_empty() || args.values.len() > MAX_CVARS_PER_SET {
            return Ok(failed(&ToolError::InvalidArguments(
                "values must have from 1 to 256 entries".to_owned(),
            )));
        }
        if args.values.keys().any(|name| name.len() > MAX_CVAR_NAME) {
            return Ok(failed(&ToolError::InvalidArguments(
                "variable names must be at most 64 bytes".to_owned(),
            )));
        }
        self.change(Change::SetCVars(args.values), cancel).await
    }

    #[tool(
        description = "Clears this session's console variable changes. With user: true, also clears the user's own settings, back to the defaults."
    )]
    async fn reset_cvars(
        &self,
        Parameters(args): Parameters<ResetCVarsArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.change(Change::ResetCVars { user: args.user.unwrap_or(false) }, cancel).await
    }

    #[tool(
        description = "Lists objects with their transform, mesh and material, one page at a time."
    )]
    async fn list_objects(
        &self,
        Parameters(args): Parameters<PageArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let Some(limit) = page_limit(args.limit) else {
            return Ok(failed(&ToolError::InvalidArguments(
                "limit must be from 1 to 100".to_owned(),
            )));
        };
        let page = Page { offset: args.offset.unwrap_or(0), limit };
        self.read(Request::Read(Read::Objects(page)), cancel).await
    }

    #[tool(
        description = "Lists the scenes in the open project by name and path, one page at a time."
    )]
    async fn list_scenes(
        &self,
        Parameters(args): Parameters<PageArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let Some(limit) = page_limit(args.limit) else {
            return Ok(failed(&ToolError::InvalidArguments(
                "limit must be from 1 to 100".to_owned(),
            )));
        };
        let page = Page { offset: args.offset.unwrap_or(0), limit };
        self.read(Request::ListScenes(page), cancel).await
    }

    #[tool(
        description = "Opens a scene from the open project by name, or a .scn file inside the project by path. The name \"test\" opens the test scene. Reopening the open scene reloads changed files. Replies once the scene is read and checked; set wait to also wait until loading finishes. The current scene stays open if the new one can't be read."
    )]
    async fn open_scene(
        &self,
        Parameters(args): Parameters<OpenSceneArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let target = match (args.name, args.path) {
            (Some(name), None) => {
                if name.is_empty()
                    || name.len() > MAX_SCENE_NAME
                    || name.contains(['/', '\\', ':', '\0'])
                {
                    return Ok(failed(&ToolError::InvalidArguments(
                        "name must be 1 to 128 bytes with no '/', '\\', ':' or NUL".to_owned(),
                    )));
                }
                SceneTarget::Name(name)
            }
            (None, Some(path)) => {
                if path.is_empty() || path.len() > MAX_SCENE_PATH || path.contains('\0') {
                    return Ok(failed(&ToolError::InvalidArguments(
                        "path must be 1 to 1024 bytes with no NUL".to_owned(),
                    )));
                }
                SceneTarget::Path(path)
            }
            _ => {
                return Ok(failed(&ToolError::InvalidArguments(
                    "give either name or path, not both".to_owned(),
                )));
            }
        };
        let wait = args.wait.unwrap_or(false);
        let limit = if wait { WAIT_LIMIT } else { DEFAULT_LIMIT };
        self.call(Request::OpenScene { target, wait }, cancel, limit).await
    }

    #[tool(
        description = "Loads a local .hdr or .exr equirectangular environment map for skybox and IBL, or clears back to the procedural sky when path is omitted or null."
    )]
    async fn set_environment(
        &self,
        Parameters(args): Parameters<SetEnvironmentArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(path) = &args.path
            && (path.is_empty() || path.len() > MAX_SCENE_PATH || path.contains('\0'))
        {
            return Ok(failed(&ToolError::InvalidArguments(
                "path must be 1 to 1024 bytes with no NUL".to_owned(),
            )));
        }
        self.call(Request::SetEnvironment { path: args.path }, cancel, WAIT_LIMIT).await
    }

    #[tool(
        description = "Lists the current render graph textures and passes, active pipelines, and GPU memory use."
    )]
    async fn list_resources(&self, cancel: CancellationToken) -> Result<CallToolResult, ErrorData> {
        self.read(Request::Read(Read::Resources), cancel).await
    }

    #[tool(
        description = "Gets log entries numbered after a given number, oldest first, with an optional minimum level. Also returns how many old entries were removed."
    )]
    async fn get_logs(
        &self,
        Parameters(args): Parameters<LogArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let Some(limit) = page_limit(args.limit) else {
            return Ok(failed(&ToolError::InvalidArguments(
                "limit must be from 1 to 100".to_owned(),
            )));
        };
        let query = LogQuery {
            after: args.after.unwrap_or(0),
            min_level: args.min_level.unwrap_or_default(),
            limit,
        };
        self.read(Request::Read(Read::Logs(query)), cancel).await
    }

    #[tool(
        description = "Summarizes the newest recorded profiler frames: frame time percentiles, spikes, frames over 16.7 ms, CPU and GPU time, GPU passes and memory. Can also list recent frames. The profiler records only while recording is on."
    )]
    async fn get_profile(
        &self,
        Parameters(args): Parameters<ProfileArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let frames = args.frames.unwrap_or(DEFAULT_PROFILE_FRAMES);
        let recent = args.recent.unwrap_or(0);
        if !(1..=PROFILE_FRAMES).contains(&frames) || recent > PAGE_LIMIT {
            return Ok(failed(&ToolError::InvalidArguments(
                "frames must be from 1 to 2000, and recent from 0 to 100".to_owned(),
            )));
        }
        self.read(Request::Read(Read::Profile(ProfileQuery { frames, recent })), cancel).await
    }

    #[tool(
        description = "Captures the final image, a view mode, or a copyable render graph texture as a PNG, and saves its raw values for read_pixels and compare_captures. Waits for scene loading to finish by default; set wait_for_loading to false to capture straight away. Returns metadata JSON and a PNG image."
    )]
    async fn capture(
        &self,
        Parameters(args): Parameters<CaptureArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some([min, max]) = args.range
            && (!min.is_finite() || !max.is_finite() || min >= max)
        {
            return Ok(failed(&ToolError::InvalidArguments(
                "range must be two finite numbers with min < max".to_owned(),
            )));
        }
        if let Some(CaptureTarget::Texture(name)) = &args.target
            && (name.is_empty() || name.len() > MAX_TEXTURE_NAME)
        {
            return Ok(failed(&ToolError::InvalidArguments(
                "texture name must be non-empty and at most 128 bytes".to_owned(),
            )));
        }
        self.call(Request::Capture(args), cancel, WAIT_LIMIT).await
    }

    #[tool(
        description = "Reads original raw pixel values for 1 to 256 coordinates from a saved capture. Non-finite values are returned as strings (\"NaN\", \"Infinity\", \"-Infinity\")."
    )]
    async fn read_pixels(
        &self,
        Parameters(args): Parameters<ReadPixelsArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        if args.pixels.is_empty() || args.pixels.len() > MAX_READ_PIXELS {
            return Ok(failed(&ToolError::InvalidArguments(
                "pixels must contain from 1 to 256 coordinates".to_owned(),
            )));
        }
        self.read(Request::ReadPixels(args), cancel).await
    }

    #[tool(
        description = "Compares two saved captures of the same size and format. Returns error metrics (MAE, RMSE, max_abs_error, different_pixels, total_pixels) and an amplified difference PNG."
    )]
    async fn compare_captures(
        &self,
        Parameters(args): Parameters<CompareCapturesArgs>,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        if let Some(gain) = args.gain
            && (!gain.is_finite() || gain <= 0.0)
        {
            return Ok(failed(&ToolError::InvalidArguments(
                "gain must be finite and greater than 0".to_owned(),
            )));
        }
        self.call(Request::CompareCaptures(args), cancel, WAIT_LIMIT).await
    }

    #[tool(description = "Starts recording profiler frame data.")]
    async fn start_recording(
        &self,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.read(Request::SetRecording(true), cancel).await
    }

    #[tool(description = "Stops recording profiler frame data.")]
    async fn stop_recording(&self, cancel: CancellationToken) -> Result<CallToolResult, ErrorData> {
        self.read(Request::SetRecording(false), cancel).await
    }

    #[tool(
        description = "Starts an automated benchmark at 1920x1080 with panels hidden, vsync off and no frame limit. Draws 300 warmup frames and 1800 measured frames along a deterministic path through the open scene's cameras. Returns immediately; poll get_benchmark for status and results."
    )]
    async fn start_benchmark(
        &self,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.read(Request::StartBenchmark, cancel).await
    }

    #[tool(description = "Gets the current benchmark status, progress, or finished report.")]
    async fn get_benchmark(&self, cancel: CancellationToken) -> Result<CallToolResult, ErrorData> {
        self.read(Request::GetBenchmark, cancel).await
    }

    #[tool(
        description = "Cancels a running benchmark and restores the previous camera, settings and panels."
    )]
    async fn cancel_benchmark(
        &self,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.read(Request::CancelBenchmark, cancel).await
    }

    #[tool(
        description = "Destroys the current GPU device and triggers device-loss recovery immediately."
    )]
    async fn simulate_device_loss(
        &self,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.read(Request::SimulateDeviceLoss, cancel).await
    }

    #[tool(description = "Replies, then quits.")]
    async fn quit(&self, cancel: CancellationToken) -> Result<CallToolResult, ErrorData> {
        self.read(Request::Quit, cancel).await
    }
}

impl Tools {
    async fn read(
        &self,
        request: Request,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        self.call(request, cancel, DEFAULT_LIMIT).await
    }

    async fn call(
        &self,
        request: Request,
        cancel: CancellationToken,
        limit: Duration,
    ) -> Result<CallToolResult, ErrorData> {
        match self.queue.call(request, cancel, limit).await {
            Ok(Reply::State(state)) => json(state),
            Ok(Reply::Change(change, status)) => json(ChangeReply { change, status }),
            Ok(Reply::Objects(objects)) => json(objects),
            Ok(Reply::Scenes(scenes)) => json(scenes),
            Ok(Reply::Scene(scene)) => json(scene),
            Ok(Reply::Environment(environment)) => json(environment),
            Ok(Reply::Resources(resources)) => json(resources),
            Ok(Reply::Logs(logs)) => json(logs),
            Ok(Reply::Profile(profile)) => json(profile),
            Ok(Reply::CVars(cvars)) => json(cvars),
            Ok(Reply::Capture { metadata, png }) => json_and_image(metadata, &png),
            Ok(Reply::Pixels(pixels)) => json(pixels),
            Ok(Reply::Compare { report, png }) => json_and_image(report, &png),
            Ok(Reply::Recording(recording)) => json(RecordingReply { recording }),
            Ok(Reply::Benchmark(status)) => json(status),
            Ok(Reply::DeviceLossSimulated(generation)) => json(DeviceLossReply { generation }),
            Ok(Reply::Quitting) => Ok(CallToolResult::success(vec![ContentBlock::text("closing")])),
            Err(error) => Ok(failed(&error)),
        }
    }

    async fn change(
        &self,
        change: Change,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, ErrorData> {
        let id = ChangeId::new(self.changes.fetch_add(1, Ordering::Relaxed) + 1);
        match self.queue.call(Request::Change(id, change), cancel, DEFAULT_LIMIT).await {
            Ok(Reply::Change(change, ChangeStatus::Failed { error })) => Ok(CallToolResult::error(
                vec![ContentBlock::text(format!("change {} failed: {error}", change.get()))],
            )),
            Ok(Reply::Change(change, status)) => json(ChangeReply { change, status }),
            Ok(_) => Err(ErrorData::internal_error("the engine sent the wrong reply", None)),
            Err(ToolError::TimedOut) => {
                Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                    "timed_out: change {} may still have been applied; check it with get_change",
                    id.get()
                ))]))
            }
            Err(error) => Ok(failed(&error)),
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Tools {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Ok(_call) = Arc::clone(&self.calls).try_acquire_owned() else {
            return Ok(failed(&ToolError::Busy).into());
        };
        debug!(tool = ?request.name, protocol = ?context.protocol_version(), "MCP call");
        self.tool_router.call(ToolCallContext::new(self, request, context)).await
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetStateArgs {
    #[schemars(
        description = "In dev builds, run an immediate shader check before reading state so draw_error reflects the latest shader files. Ignored in release builds. Defaults to false."
    )]
    check_shaders: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetCVarsArgs {
    #[schemars(description = "Only variables whose name starts with this, such as \"r.shadow\".")]
    prefix: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetCVarsArgs {
    #[schemars(
        description = "Variable names from get_cvars, mapped to true/false, a number or a string."
    )]
    values: BTreeMap<String, CVarValue>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ResetCVarsArgs {
    #[schemars(
        description = "Also clear the user's own settings, back to the defaults. Defaults to false."
    )]
    user: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct GetChangeArgs {
    #[schemars(description = "The change ID returned by a tool that changed something.")]
    change: ChangeId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetCameraArgs {
    #[schemars(
        description = "Name of a saved view from get_state. Use this or position and forward, not both."
    )]
    view: Option<String>,
    #[schemars(description = "Position in meters, at most 10 km from the origin.")]
    position: Option<[f32; 3]>,
    #[schemars(description = "Direction to look in. Can't be zero; pitch is limited to 89°.")]
    forward: Option<[f32; 3]>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetRenderSizeArgs {
    #[schemars(
        description = "Fixed render width in pixels, from 256 to 4096. Give with height, or omit both to follow the window."
    )]
    width: Option<u32>,
    #[schemars(
        description = "Fixed render height in pixels, from 256 to 4096. Give with width, or omit both to follow the window."
    )]
    height: Option<u32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTimeOfDayArgs {
    #[schemars(
        description = "Time of day in hours, from 0 to 24 (6 is sunrise, 12 is solar noon, 18 is sunset)."
    )]
    hours: Option<f32>,
    #[schemars(
        description = "Clock speed in game-minutes per real second, from -1440 to 1440 (0 pauses)."
    )]
    scale: Option<f32>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetTimeFrozenArgs {
    #[schemars(
        description = "True to freeze simulation time and time-of-day progression; false to resume."
    )]
    frozen: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PageArgs {
    #[schemars(description = "Index of the first object. Defaults to 0.")]
    offset: Option<usize>,
    #[schemars(description = "Objects to return, from 1 to 100. Defaults to 100.")]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct OpenSceneArgs {
    #[schemars(
        description = "Name of a scene in the open project, or \"test\" for the test scene."
    )]
    name: Option<String>,
    #[schemars(description = "Path to a .scn file inside the open project.")]
    path: Option<String>,
    #[schemars(description = "Wait until loading finishes before replying. Defaults to false.")]
    wait: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SetEnvironmentArgs {
    #[schemars(
        description = "Path to a local .hdr or .exr equirectangular environment map, or omit/null to restore the procedural sky."
    )]
    path: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct LogArgs {
    #[schemars(description = "Return entries numbered after this. Defaults to 0.")]
    after: Option<u64>,
    #[schemars(description = "The lowest level to return. Defaults to info.")]
    min_level: Option<LogLevel>,
    #[schemars(description = "Entries to return, from 1 to 100. Defaults to 100.")]
    limit: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProfileArgs {
    #[schemars(
        description = "Newest recorded frames to summarize, from 1 to 2000. Defaults to 120."
    )]
    frames: Option<u32>,
    #[schemars(description = "Newest frames to list one by one, from 0 to 100. Defaults to 0.")]
    recent: Option<usize>,
}

#[derive(Serialize)]
struct ChangeReply {
    change: ChangeId,
    #[serde(flatten)]
    status: ChangeStatus,
}

#[derive(Serialize)]
struct RecordingReply {
    recording: bool,
}

#[derive(Serialize)]
struct DeviceLossReply {
    generation: u64,
}

fn validate_time_of_day(hours: Option<f32>, scale: Option<f32>) -> Result<(), ToolError> {
    if hours.is_none() && scale.is_none() {
        return Err(ToolError::InvalidArguments("give hours, scale, or both".to_owned()));
    }
    if let Some(hours) = hours
        && !(0.0..=MAX_TIME_OF_DAY_HOURS).contains(&hours)
    {
        return Err(ToolError::InvalidArguments(
            "hours must be finite and from 0 to 24".to_owned(),
        ));
    }
    if let Some(scale) = scale
        && !(-MAX_TIME_OF_DAY_SCALE..=MAX_TIME_OF_DAY_SCALE).contains(&scale)
    {
        return Err(ToolError::InvalidArguments(
            "scale must be finite and from -1440 to 1440".to_owned(),
        ));
    }
    Ok(())
}

fn page_limit(limit: Option<usize>) -> Option<usize> {
    let limit = limit.unwrap_or(PAGE_LIMIT);
    (1..=PAGE_LIMIT).contains(&limit).then_some(limit)
}

fn json(value: impl Serialize) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![ContentBlock::json(value)?]))
}

fn json_and_image(value: impl Serialize, png: &[u8]) -> Result<CallToolResult, ErrorData> {
    Ok(CallToolResult::success(vec![
        ContentBlock::json(value)?,
        ContentBlock::image(STANDARD.encode(png), "image/png"),
    ]))
}

fn failed(error: &ToolError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(error.to_string())])
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    #[test]
    fn validate_time_of_day_accepts_bounds_and_rejects_invalid_inputs() {
        assert_eq!(validate_time_of_day(Some(0.0), None), Ok(()));
        assert_eq!(validate_time_of_day(Some(24.0), Some(-1440.0)), Ok(()));
        assert_eq!(validate_time_of_day(None, Some(1440.0)), Ok(()));

        let cases = [
            (None, None),
            (Some(-0.01), None),
            (Some(24.01), None),
            (Some(f32::NAN), None),
            (Some(f32::INFINITY), None),
            (None, Some(-1440.1)),
            (None, Some(1440.1)),
            (None, Some(f32::NAN)),
            (None, Some(f32::NEG_INFINITY)),
        ];
        for (hours, scale) in cases {
            let error =
                validate_time_of_day(hours, scale).expect_err("invalid time of day was accepted");
            assert_matches!(error, ToolError::InvalidArguments(_), "{hours:?} {scale:?}");
        }
    }
}
