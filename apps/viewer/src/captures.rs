#[cfg(debug_assertions)]
use std::time::Instant;
use std::{
    borrow::Cow,
    collections::{HashMap, VecDeque},
    io::{self, Write},
    sync::{
        Arc, OnceLock,
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use cvars::Enumeration;
use mcp::{
    CaptureArgs, CaptureChannel, CaptureId as McpCaptureId, CaptureMetadata, CaptureTarget,
    CompareCapturesArgs, CompareReport, Pending, PixelRead, PixelSample, PixelValue,
    ReadPixelsArgs, Reply, Request, ToolError,
};
use png::{BitDepth, ColorType, Encoder};
#[cfg(debug_assertions)]
use render::ShaderCheckError;
use render::{
    CaptureError, CaptureFormat, CaptureId, CaptureRequest, CaptureResult, CapturedImage,
    CloseOutcome, FrameId, MAX_READBACK_BYTES, ViewMode, WakeMain,
};
use tracing::{debug, error, warn};

#[cfg(debug_assertions)]
use crate::benchmark::SHADER_CHECK_LIMIT;
use crate::mcp_bridge;

pub const MAX_CAPTURES: usize = 8;
pub const MAX_CAPTURE_RAM: usize = 256 * 1024 * 1024;
pub const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_READ_PIXELS: usize = mcp::MAX_READ_PIXELS;

const CAPTURE_RESERVATION: usize = MAX_READBACK_BYTES as usize + MAX_PNG_BYTES;
const WORKER_QUEUE_CAPACITY: usize = 16;
const DEFAULT_COMPARE_GAIN: f32 = 1.0;
const NON_FINITE_RGBA: [u8; 4] = [255, 0, 255, 255];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotRequirement {
    Required,
    NotRequired,
}

struct SavedCapture {
    id: McpCaptureId,
    width: u32,
    height: u32,
    format: CaptureFormat,
    raw: Arc<[u8]>,
    png: Arc<[u8]>,
    in_use: usize,
}

impl SavedCapture {
    fn ram_bytes(&self) -> usize {
        self.raw.len().saturating_add(self.png.len())
    }
}

#[derive(Debug)]
struct PreparedCompare {
    a: McpCaptureId,
    b: McpCaptureId,
    a_raw: Arc<[u8]>,
    b_raw: Arc<[u8]>,
    width: u32,
    height: u32,
    format: CaptureFormat,
    gain: f32,
    reserved_bytes: usize,
}

struct CompareOutput {
    mae: f64,
    rmse: f64,
    max_abs_error: f64,
    different_pixels: u64,
    total_pixels: u64,
    png: Vec<u8>,
}

struct CaptureStore {
    saved: VecDeque<SavedCapture>,
    reserved_bytes: usize,
    next_id: u64,
    max_captures: usize,
    max_ram: usize,
}

impl CaptureStore {
    fn new() -> Self {
        Self::with_limits(MAX_CAPTURES, MAX_CAPTURE_RAM)
    }

    fn with_limits(max_captures: usize, max_ram: usize) -> Self {
        Self {
            saved: VecDeque::with_capacity(max_captures),
            reserved_bytes: 0,
            next_id: 1,
            max_captures,
            max_ram,
        }
    }

    fn saved_bytes(&self) -> usize {
        self.saved.iter().map(SavedCapture::ram_bytes).sum()
    }

    fn used_bytes(&self) -> usize {
        self.saved_bytes().saturating_add(self.reserved_bytes)
    }

    fn next_id(&mut self) -> CaptureId {
        let id = CaptureId::new(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn reserve(&mut self, bytes: usize, slot: SlotRequirement) -> Result<usize, ToolError> {
        let evict_indices = self.plan_eviction(bytes, slot).ok_or_else(|| {
            ToolError::OutOfMemory(format!(
                "reserving {bytes} bytes exceeds the {} byte capture RAM limit (currently {} bytes in use)",
                self.max_ram,
                self.used_bytes()
            ))
        })?;
        for &index in evict_indices.iter().rev() {
            self.saved.remove(index);
        }
        self.reserved_bytes = self.reserved_bytes.saturating_add(bytes);
        Ok(bytes)
    }

    fn release(&mut self, bytes: usize) {
        self.reserved_bytes = self.reserved_bytes.saturating_sub(bytes);
    }

    fn insert(&mut self, capture: SavedCapture, reserved: usize) -> Result<(), ToolError> {
        self.release(reserved);
        let entry_bytes = capture.ram_bytes();
        let evict_indices =
            self.plan_eviction(entry_bytes, SlotRequirement::Required).ok_or_else(|| {
                ToolError::OutOfMemory(format!(
                    "saving {entry_bytes} byte capture exceeds the {} byte capture RAM limit",
                    self.max_ram
                ))
            })?;
        for &index in evict_indices.iter().rev() {
            self.saved.remove(index);
        }
        self.saved.push_back(capture);
        Ok(())
    }

    fn plan_eviction(&self, needed_bytes: usize, slot: SlotRequirement) -> Option<Vec<usize>> {
        let mut current_bytes = self.used_bytes();
        let mut current_count = self.saved.len();
        let fits = |bytes: usize, count: usize| {
            bytes.checked_add(needed_bytes).is_some_and(|total| total <= self.max_ram)
                && (slot == SlotRequirement::NotRequired || count < self.max_captures)
        };
        if fits(current_bytes, current_count) {
            return Some(Vec::new());
        }
        let mut to_evict = Vec::new();
        for (index, capture) in self.saved.iter().enumerate() {
            if capture.in_use > 0 {
                continue;
            }
            current_bytes = current_bytes.saturating_sub(capture.ram_bytes());
            current_count -= 1;
            to_evict.push(index);
            if fits(current_bytes, current_count) {
                return Some(to_evict);
            }
        }
        None
    }

    fn read_pixels(&self, args: &ReadPixelsArgs) -> Result<PixelRead, ToolError> {
        if args.pixels.is_empty() || args.pixels.len() > MAX_READ_PIXELS {
            return Err(ToolError::InvalidArguments(format!(
                "pixels must contain from 1 to {MAX_READ_PIXELS} coordinates"
            )));
        }
        let capture = self.get(args.capture).ok_or_else(|| {
            ToolError::NotFound(format!("capture {} was not found", args.capture.get()))
        })?;
        let mut pixels = Vec::with_capacity(args.pixels.len());
        for &[x, y] in &args.pixels {
            if x >= capture.width || y >= capture.height {
                return Err(ToolError::InvalidArguments(format!(
                    "pixel ({x}, {y}) is out of bounds for {}x{} capture",
                    capture.width, capture.height
                )));
            }
            let values = decode_pixel(capture.format, &capture.raw, capture.width, x, y);
            pixels.push(PixelSample { x, y, values });
        }
        Ok(PixelRead {
            capture: capture.id,
            width: capture.width,
            height: capture.height,
            format: capture.format.name(),
            pixels,
        })
    }

    fn begin_compare(&mut self, args: CompareCapturesArgs) -> Result<PreparedCompare, ToolError> {
        let gain = args.gain.unwrap_or(DEFAULT_COMPARE_GAIN);
        if !gain.is_finite() || gain <= 0.0 {
            return Err(ToolError::InvalidArguments(
                "gain must be finite and greater than 0".to_owned(),
            ));
        }
        let a_index = self.position(args.a).ok_or_else(|| {
            ToolError::NotFound(format!("capture {} was not found", args.a.get()))
        })?;
        let b_index = self.position(args.b).ok_or_else(|| {
            ToolError::NotFound(format!("capture {} was not found", args.b.get()))
        })?;
        let (width, height, format) = {
            let a = &self.saved[a_index];
            let b = &self.saved[b_index];
            if a.width != b.width || a.height != b.height {
                return Err(ToolError::InvalidArguments(format!(
                    "capture dimensions don't match: {}x{} vs {}x{}",
                    a.width, a.height, b.width, b.height
                )));
            }
            if a.format != b.format {
                return Err(ToolError::InvalidArguments(format!(
                    "capture formats don't match: {} vs {}",
                    a.format.name(),
                    b.format.name()
                )));
            }
            (a.width, a.height, a.format)
        };
        let a_raw = Arc::clone(&self.saved[a_index].raw);
        let b_raw = Arc::clone(&self.saved[b_index].raw);
        let diff_rgba_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or_else(|| {
                ToolError::TooLarge("comparison image dimensions overflowed".to_owned())
            })?;
        let needed = diff_rgba_bytes.saturating_add(MAX_PNG_BYTES);
        self.saved[a_index].in_use += 1;
        self.saved[b_index].in_use += 1;
        let reserved = match self.reserve(needed, SlotRequirement::NotRequired) {
            Ok(reserved) => reserved,
            Err(error) => {
                self.decrement_in_use(args.a);
                self.decrement_in_use(args.b);
                return Err(error);
            }
        };
        Ok(PreparedCompare {
            a: args.a,
            b: args.b,
            a_raw,
            b_raw,
            width,
            height,
            format,
            gain,
            reserved_bytes: reserved,
        })
    }

    fn finish_compare(&mut self, a: McpCaptureId, b: McpCaptureId, reserved: usize) {
        self.decrement_in_use(a);
        self.decrement_in_use(b);
        self.release(reserved);
    }

    fn get(&self, id: McpCaptureId) -> Option<&SavedCapture> {
        self.saved.iter().find(|capture| capture.id == id)
    }

    fn position(&self, id: McpCaptureId) -> Option<usize> {
        self.saved.iter().position(|capture| capture.id == id)
    }

    fn decrement_in_use(&mut self, id: McpCaptureId) {
        if let Some(capture) = self.saved.iter_mut().find(|capture| capture.id == id) {
            capture.in_use = capture.in_use.saturating_sub(1);
        }
    }
}

enum WorkerJob {
    Encode {
        image: CapturedImage,
        channel: CaptureChannel,
        range: Option<[f32; 2]>,
    },
    Compare {
        job_id: u64,
        a: Arc<[u8]>,
        b: Arc<[u8]>,
        width: u32,
        height: u32,
        format: CaptureFormat,
        gain: f32,
    },
}

enum WorkerDone {
    Encoded { id: CaptureId, image: CapturedImage, png: Result<Vec<u8>, ToolError> },
    Compared { job_id: u64, result: Result<CompareOutput, ToolError> },
}

struct ExitGuard {
    exit: Arc<OnceLock<&'static str>>,
    done: SyncSender<()>,
    wake: WakeMain,
    normal: bool,
}

impl ExitGuard {
    fn finish(mut self) {
        self.normal = true;
    }
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let reason = if thread::panicking() {
            "the capture thread panicked"
        } else if self.normal {
            "the capture thread stopped"
        } else {
            "the capture thread stopped unexpectedly"
        };
        if self.exit.set(reason).is_err() {
            debug!("capture thread exit was already recorded");
        }
        if self.done.try_send(()).is_err() {
            debug!("nothing is waiting for the capture thread to stop");
        }
        (self.wake)();
    }
}

struct CaptureWorker {
    sender: Option<SyncSender<WorkerJob>>,
    receiver: Option<Receiver<WorkerDone>>,
    done: Receiver<()>,
    exit: Arc<OnceLock<&'static str>>,
    join: Option<JoinHandle<()>>,
}

impl CaptureWorker {
    fn spawn(wake: WakeMain) -> io::Result<Self> {
        let (sender, jobs) = mpsc::sync_channel(WORKER_QUEUE_CAPACITY);
        let (results, receiver) = mpsc::sync_channel(WORKER_QUEUE_CAPACITY);
        let (done_sender, done) = mpsc::sync_channel(1);
        let exit = Arc::new(OnceLock::new());
        let thread_exit = Arc::clone(&exit);
        let thread_wake = Arc::clone(&wake);
        let join = thread::Builder::new().name("capture".to_owned()).spawn(move || {
            let guard = ExitGuard {
                exit: thread_exit,
                done: done_sender,
                wake: Arc::clone(&thread_wake),
                normal: false,
            };
            run_worker(&jobs, &results, &thread_wake);
            guard.finish();
        })?;
        Ok(Self { sender: Some(sender), receiver: Some(receiver), done, exit, join: Some(join) })
    }

    fn submit(&self, job: WorkerJob) -> Result<(), ToolError> {
        let Some(sender) = &self.sender else {
            return Err(ToolError::Closed);
        };
        sender.try_send(job).map_err(|error| match error {
            TrySendError::Full(_) => ToolError::Busy,
            TrySendError::Disconnected(_) => {
                ToolError::CaptureFailed("the capture worker thread stopped".to_owned())
            }
        })
    }

    fn try_recv(&self) -> Option<WorkerDone> {
        self.receiver.as_ref()?.try_recv().ok()
    }

    fn exited(&self) -> Option<&'static str> {
        self.exit.get().copied()
    }

    fn close(&mut self, limit: Duration) -> CloseOutcome {
        self.sender = None;
        self.receiver = None;
        let Some(join) = self.join.take() else {
            return CloseOutcome::Stopped;
        };
        match self.done.recv_timeout(limit) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if join.join().is_err() {
                    warn!("the capture thread panicked while closing");
                }
                CloseOutcome::Stopped
            }
            Err(RecvTimeoutError::Timeout) => {
                error!("the capture thread didn't stop in time");
                CloseOutcome::TimedOut
            }
        }
    }
}

enum WorkerState {
    Running(CaptureWorker),
    Unavailable(String),
}

enum CaptureStage {
    #[cfg(debug_assertions)]
    CheckingShaders {
        started: Instant,
        after_frame: Option<u64>,
        target: render::CaptureTarget,
        view_mode: Option<ViewMode>,
    },
    Waiting {
        after_frame: Option<u64>,
        target: render::CaptureTarget,
        view_mode: Option<ViewMode>,
        allow_stale_shaders: bool,
    },
    Gpu,
    Encoding,
}

struct ActiveCapture {
    id: CaptureId,
    mcp_target: CaptureTarget,
    channel: CaptureChannel,
    range: Option<[f32; 2]>,
    scene_loading: bool,
    reserved_bytes: usize,
    pending: Pending,
    stage: CaptureStage,
}

struct ActiveCompare {
    a: McpCaptureId,
    b: McpCaptureId,
    width: u32,
    height: u32,
    format: CaptureFormat,
    gain: f32,
    reserved_bytes: usize,
    pending: Pending,
}

pub struct Captures {
    store: CaptureStore,
    worker: WorkerState,
    active: Option<ActiveCapture>,
    compares: HashMap<u64, ActiveCompare>,
    next_compare_job: u64,
}

impl Captures {
    pub fn start(wake: WakeMain) -> Self {
        let worker = match CaptureWorker::spawn(wake) {
            Ok(worker) => WorkerState::Running(worker),
            Err(error) => {
                error!(%error, "the capture worker couldn't start");
                WorkerState::Unavailable(format!("capture worker couldn't start: {error}"))
            }
        };
        Self {
            store: CaptureStore::new(),
            worker,
            active: None,
            compares: HashMap::new(),
            next_compare_job: 1,
        }
    }

    pub fn needs_frame(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            matches!(active.stage, CaptureStage::Waiting { .. }) && !active.pending.is_abandoned()
        })
    }

    pub fn handle(
        &mut self,
        pending: Pending,
        off_screen: bool,
        next_frame: u64,
        scene_loading: bool,
        #[cfg(debug_assertions)] device_ready: bool,
        #[cfg(debug_assertions)] now: Instant,
    ) -> bool {
        if pending.is_abandoned() {
            return false;
        }
        match pending.request().clone() {
            Request::Capture(args) => self.start_capture(
                pending,
                args,
                off_screen,
                next_frame,
                scene_loading,
                #[cfg(debug_assertions)]
                device_ready,
                #[cfg(debug_assertions)]
                now,
            ),
            Request::ReadPixels(args) => {
                let reply = self.store.read_pixels(&args).map(Reply::Pixels);
                pending.reply(reply);
                false
            }
            Request::CompareCaptures(args) => {
                self.start_compare(pending, args);
                false
            }
            _ => {
                pending
                    .reply(Err(ToolError::CaptureFailed("unexpected capture request".to_owned())));
                false
            }
        }
    }

    #[cfg(debug_assertions)]
    pub fn deadline(&self) -> Option<Instant> {
        match self.active.as_ref().map(|active| &active.stage) {
            Some(CaptureStage::CheckingShaders { started, .. }) => {
                Some(*started + SHADER_CHECK_LIMIT)
            }
            _ => None,
        }
    }

    #[cfg(debug_assertions)]
    pub fn check_timeout(&mut self, now: Instant) {
        self.prune_abandoned();
        let timed_out = matches!(
            self.active.as_ref().map(|active| &active.stage),
            Some(CaptureStage::CheckingShaders { started, .. })
                if now.saturating_duration_since(*started) >= SHADER_CHECK_LIMIT
        );
        if timed_out && let Some(active) = self.active.take() {
            self.store.release(active.reserved_bytes);
            active.pending.reply(Err(ToolError::TimedOut));
        }
    }

    #[cfg(debug_assertions)]
    pub fn cancel_shader_check(&mut self, error: ToolError) {
        let checking = self
            .active
            .as_ref()
            .is_some_and(|active| matches!(active.stage, CaptureStage::CheckingShaders { .. }));
        if checking && let Some(active) = self.active.take() {
            self.store.release(active.reserved_bytes);
            active.pending.reply(Err(error));
        }
    }

    #[cfg(debug_assertions)]
    pub fn shader_check_done(&mut self, result: &Result<(), ShaderCheckError>) {
        self.prune_abandoned();
        let checking = self
            .active
            .as_ref()
            .is_some_and(|active| matches!(active.stage, CaptureStage::CheckingShaders { .. }));
        if !checking {
            return;
        }
        let Some(mut active) = self.active.take() else {
            return;
        };
        let CaptureStage::CheckingShaders { after_frame, target, view_mode, .. } = active.stage
        else {
            self.active = Some(active);
            return;
        };
        match result {
            Ok(()) => {
                active.stage = CaptureStage::Waiting {
                    after_frame,
                    target,
                    view_mode,
                    allow_stale_shaders: false,
                };
                self.active = Some(active);
            }
            Err(ShaderCheckError::Shader(message) | ShaderCheckError::Unavailable(message)) => {
                self.store.release(active.reserved_bytes);
                active.pending.reply(Err(ToolError::ShaderError(message.clone())));
            }
            Err(ShaderCheckError::DeviceLost(reason)) => {
                self.store.release(active.reserved_bytes);
                active.pending.reply(Err(ToolError::DeviceLost(reason.clone())));
            }
        }
    }

    pub fn check_window_hidden(&mut self, next_frame: u64) {
        let unreachable = match self.active.as_ref().map(|active| &active.stage) {
            #[cfg(debug_assertions)]
            Some(CaptureStage::CheckingShaders { after_frame: Some(target), .. }) => {
                (*target > next_frame).then_some(*target)
            }
            Some(CaptureStage::Waiting { after_frame: Some(target), .. }) => {
                (*target > next_frame).then_some(*target)
            }
            _ => None,
        };
        if let Some(target) = unreachable
            && let Some(active) = self.active.take()
        {
            self.store.release(active.reserved_bytes);
            active.pending.reply(Err(ToolError::WindowHidden(format!(
                "frame {target} cannot be reached while the window is hidden (next frame is {next_frame})"
            ))));
        }
    }

    pub fn take_gpu_request(&mut self, frame: FrameId) -> Option<CaptureRequest> {
        self.prune_abandoned();
        let active = self.active.as_mut()?;
        let CaptureStage::Waiting { after_frame, target, view_mode, allow_stale_shaders } =
            &active.stage
        else {
            return None;
        };
        if let Some(min_frame) = *after_frame
            && frame.get() < min_frame
        {
            return None;
        }
        let request = CaptureRequest {
            id: active.id,
            target: target.clone(),
            view_mode: *view_mode,
            allow_stale_shaders: *allow_stale_shaders,
        };
        active.stage = CaptureStage::Gpu;
        Some(request)
    }

    pub fn gpu_done(&mut self, result: CaptureResult) {
        let matches_active = self.active.as_ref().is_some_and(|active| {
            active.id == result.id && matches!(active.stage, CaptureStage::Gpu)
        });
        if !matches_active {
            return;
        }
        let Some(mut active) = self.active.take() else {
            return;
        };
        if active.pending.is_abandoned() {
            self.store.release(active.reserved_bytes);
            return;
        }
        let image = match result.result {
            Ok(image) => image,
            Err(error) => {
                self.store.release(active.reserved_bytes);
                active.pending.reply(Err(map_capture_error(error)));
                return;
            }
        };
        let submit = match &self.worker {
            WorkerState::Running(worker) => worker.submit(WorkerJob::Encode {
                image,
                channel: active.channel,
                range: active.range,
            }),
            WorkerState::Unavailable(reason) => Err(ToolError::CaptureFailed(reason.clone())),
        };
        match submit {
            Ok(()) => {
                active.stage = CaptureStage::Encoding;
                self.active = Some(active);
            }
            Err(error) => {
                self.store.release(active.reserved_bytes);
                active.pending.reply(Err(error));
            }
        }
    }

    pub fn poll(&mut self) {
        self.prune_abandoned();
        let mut finished = Vec::new();
        let mut exited = None;
        if let WorkerState::Running(worker) = &self.worker {
            while let Some(done) = worker.try_recv() {
                finished.push(done);
            }
            exited = worker.exited();
        }
        for done in finished {
            match done {
                WorkerDone::Encoded { id, image, png } => self.finish_encode(id, image, png),
                WorkerDone::Compared { job_id, result } => self.finish_compare(job_id, result),
            }
        }
        if let Some(reason) = exited {
            error!(%reason, "the capture worker stopped");
            self.worker = WorkerState::Unavailable(reason.to_owned());
            self.fail_worker_jobs(reason);
        }
    }

    pub fn device_lost(&mut self) {
        let cancel_gpu = self.active.as_ref().is_some_and(|active| match &active.stage {
            #[cfg(debug_assertions)]
            CaptureStage::CheckingShaders { .. } => true,
            CaptureStage::Waiting { .. } | CaptureStage::Gpu => true,
            CaptureStage::Encoding => false,
        });
        if cancel_gpu && let Some(active) = self.active.take() {
            self.store.release(active.reserved_bytes);
            active.pending.reply(Err(ToolError::DeviceLost("the GPU device was lost".to_owned())));
        }
    }

    pub fn cancel_pending(&mut self) {
        if let Some(active) = self.active.take() {
            self.store.release(active.reserved_bytes);
            active.pending.reply(Err(ToolError::Closed));
        }
        for (_, compare) in self.compares.drain() {
            self.store.finish_compare(compare.a, compare.b, compare.reserved_bytes);
            compare.pending.reply(Err(ToolError::Closed));
        }
    }

    pub fn close(&mut self, limit: Duration) -> CloseOutcome {
        self.cancel_pending();
        match &mut self.worker {
            WorkerState::Running(worker) => worker.close(limit),
            WorkerState::Unavailable(_) => CloseOutcome::Stopped,
        }
    }

    fn start_capture(
        &mut self,
        pending: Pending,
        args: CaptureArgs,
        off_screen: bool,
        next_frame: u64,
        scene_loading: bool,
        #[cfg(debug_assertions)] device_ready: bool,
        #[cfg(debug_assertions)] now: Instant,
    ) -> bool {
        self.prune_abandoned();
        if self.active.is_some() {
            pending.reply(Err(ToolError::Busy));
            return false;
        }
        if let WorkerState::Unavailable(reason) = &self.worker {
            pending.reply(Err(ToolError::CaptureFailed(reason.clone())));
            return false;
        }
        if let Some([min, max]) = args.range
            && (!min.is_finite() || !max.is_finite() || min >= max)
        {
            pending.reply(Err(ToolError::InvalidArguments(
                "range must be two finite numbers with min < max".to_owned(),
            )));
            return false;
        }
        let view_mode = match parse_view_mode(args.view_mode.as_deref()) {
            Ok(view_mode) => view_mode,
            Err(error) => {
                pending.reply(Err(error));
                return false;
            }
        };
        if off_screen
            && let Some(after_frame) = args.after_frame
            && after_frame > next_frame
        {
            pending.reply(Err(ToolError::WindowHidden(format!(
                "frame {after_frame} cannot be reached while the window is hidden (next frame is {next_frame})"
            ))));
            return false;
        }
        let allow_stale_shaders = args.allow_stale_shaders.unwrap_or(false);
        #[cfg(debug_assertions)]
        let check_shaders = !allow_stale_shaders && args.check_shaders.unwrap_or(true);
        #[cfg(debug_assertions)]
        if check_shaders && !device_ready {
            pending.reply(Err(ToolError::DeviceLost("no GPU device is ready".to_owned())));
            return false;
        }
        let reserved_bytes =
            match self.store.reserve(CAPTURE_RESERVATION, SlotRequirement::Required) {
                Ok(bytes) => bytes,
                Err(error) => {
                    pending.reply(Err(error));
                    return false;
                }
            };
        let mcp_target = args.target.unwrap_or_default();
        let target = mcp_bridge::capture_target(&mcp_target);
        let id = self.store.next_id();
        #[cfg(debug_assertions)]
        let (stage, needs_shader_check) = if check_shaders {
            (
                CaptureStage::CheckingShaders {
                    started: now,
                    after_frame: args.after_frame,
                    target,
                    view_mode,
                },
                true,
            )
        } else {
            (
                CaptureStage::Waiting {
                    after_frame: args.after_frame,
                    target,
                    view_mode,
                    allow_stale_shaders,
                },
                false,
            )
        };
        #[cfg(not(debug_assertions))]
        let (stage, needs_shader_check) = (
            CaptureStage::Waiting {
                after_frame: args.after_frame,
                target,
                view_mode,
                allow_stale_shaders,
            },
            false,
        );
        self.active = Some(ActiveCapture {
            id,
            mcp_target,
            channel: args.channel.unwrap_or_default(),
            range: args.range,
            scene_loading,
            reserved_bytes,
            pending,
            stage,
        });
        needs_shader_check
    }

    fn start_compare(&mut self, pending: Pending, args: CompareCapturesArgs) {
        if let WorkerState::Unavailable(reason) = &self.worker {
            pending.reply(Err(ToolError::CaptureFailed(reason.clone())));
            return;
        }
        let prepared = match self.store.begin_compare(args) {
            Ok(prepared) => prepared,
            Err(error) => {
                pending.reply(Err(error));
                return;
            }
        };
        let job_id = self.next_compare_job;
        self.next_compare_job = self.next_compare_job.saturating_add(1);
        let submit = match &self.worker {
            WorkerState::Running(worker) => worker.submit(WorkerJob::Compare {
                job_id,
                a: prepared.a_raw,
                b: prepared.b_raw,
                width: prepared.width,
                height: prepared.height,
                format: prepared.format,
                gain: prepared.gain,
            }),
            WorkerState::Unavailable(reason) => Err(ToolError::CaptureFailed(reason.clone())),
        };
        match submit {
            Ok(()) => {
                self.compares.insert(
                    job_id,
                    ActiveCompare {
                        a: prepared.a,
                        b: prepared.b,
                        width: prepared.width,
                        height: prepared.height,
                        format: prepared.format,
                        gain: prepared.gain,
                        reserved_bytes: prepared.reserved_bytes,
                        pending,
                    },
                );
            }
            Err(error) => {
                self.store.finish_compare(prepared.a, prepared.b, prepared.reserved_bytes);
                pending.reply(Err(error));
            }
        }
    }

    fn finish_encode(
        &mut self,
        id: CaptureId,
        image: CapturedImage,
        png: Result<Vec<u8>, ToolError>,
    ) {
        let matches_active = self.active.as_ref().is_some_and(|active| active.id == id);
        if !matches_active {
            return;
        }
        let Some(active) = self.active.take() else {
            return;
        };
        if active.pending.is_abandoned() {
            self.store.release(active.reserved_bytes);
            return;
        }
        let png = match png {
            Ok(png) => png,
            Err(error) => {
                self.store.release(active.reserved_bytes);
                active.pending.reply(Err(error));
                return;
            }
        };
        let png: Arc<[u8]> = Arc::from(png);
        let mcp_id = McpCaptureId::new(id.get());
        let metadata = CaptureMetadata {
            capture: mcp_id,
            frame: image.frame.get(),
            width: image.width,
            height: image.height,
            format: image.format.name(),
            target: active.mcp_target,
            channel: active.channel,
            range: active.range,
            png_bytes: png.len(),
            stale_shaders: image.stale_shaders,
            shader_error: image.shader_error,
            scene_loading: active.scene_loading,
        };
        let saved = SavedCapture {
            id: mcp_id,
            width: image.width,
            height: image.height,
            format: image.format,
            raw: Arc::from(image.bytes),
            png: Arc::clone(&png),
            in_use: 0,
        };
        match self.store.insert(saved, active.reserved_bytes) {
            Ok(()) => {
                active.pending.reply(Ok(Reply::Capture { metadata: Box::new(metadata), png }))
            }
            Err(error) => active.pending.reply(Err(error)),
        }
    }

    fn finish_compare(&mut self, job_id: u64, result: Result<CompareOutput, ToolError>) {
        let Some(active) = self.compares.remove(&job_id) else {
            return;
        };
        self.store.finish_compare(active.a, active.b, active.reserved_bytes);
        if active.pending.is_abandoned() {
            return;
        }
        match result {
            Ok(output) => {
                let report = CompareReport {
                    a: active.a,
                    b: active.b,
                    width: active.width,
                    height: active.height,
                    format: active.format.name(),
                    gain: active.gain,
                    mae: output.mae,
                    rmse: output.rmse,
                    max_abs_error: output.max_abs_error,
                    different_pixels: output.different_pixels,
                    total_pixels: output.total_pixels,
                    png_bytes: output.png.len(),
                };
                active
                    .pending
                    .reply(Ok(Reply::Compare { report: Box::new(report), png: output.png }));
            }
            Err(error) => active.pending.reply(Err(error)),
        }
    }

    fn prune_abandoned(&mut self) {
        let abandoned = self.active.as_ref().is_some_and(|active| {
            let waiting = match &active.stage {
                #[cfg(debug_assertions)]
                CaptureStage::CheckingShaders { .. } => true,
                CaptureStage::Waiting { .. } => true,
                CaptureStage::Gpu | CaptureStage::Encoding => false,
            };
            waiting && active.pending.is_abandoned()
        });
        if abandoned && let Some(active) = self.active.take() {
            self.store.release(active.reserved_bytes);
        }
    }

    fn fail_worker_jobs(&mut self, reason: &str) {
        if self.active.as_ref().is_some_and(|active| matches!(active.stage, CaptureStage::Encoding))
            && let Some(active) = self.active.take()
        {
            self.store.release(active.reserved_bytes);
            active.pending.reply(Err(ToolError::CaptureFailed(reason.to_owned())));
        }
        for (_, compare) in self.compares.drain() {
            self.store.finish_compare(compare.a, compare.b, compare.reserved_bytes);
            compare.pending.reply(Err(ToolError::CaptureFailed(reason.to_owned())));
        }
    }
}

struct LimitedWriter {
    buf: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl LimitedWriter {
    fn new(limit: usize) -> Self {
        Self { buf: Vec::new(), limit, exceeded: false }
    }
}

impl Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len().saturating_add(data.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "encoded PNG exceeded the size limit",
            ));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exponent = u32::from((bits >> 10) & 0x1f);
    let mantissa = u32::from(bits & 0x03ff);
    let f32_bits = if exponent == 0 {
        if mantissa == 0 {
            sign
        } else {
            let mut shifted = mantissa;
            let mut exp = 127 - 14;
            while (shifted & 0x0400) == 0 {
                shifted <<= 1;
                exp -= 1;
            }
            shifted &= 0x03ff;
            sign | (exp << 23) | (shifted << 13)
        }
    } else if exponent == 0x1f {
        if mantissa == 0 { sign | 0x7f80_0000 } else { sign | 0x7fc0_0000 | (mantissa << 13) }
    } else {
        let exp = exponent + (127 - 15);
        sign | (exp << 23) | (mantissa << 13)
    };
    f32::from_bits(f32_bits)
}

fn run_worker(receiver: &Receiver<WorkerJob>, sender: &SyncSender<WorkerDone>, wake: &WakeMain) {
    while let Ok(job) = receiver.recv() {
        let done = match job {
            WorkerJob::Encode { image, channel, range } => {
                let id = image.id;
                let png = encode_capture_png(&image, channel, range);
                WorkerDone::Encoded { id, image, png }
            }
            WorkerJob::Compare { job_id, a, b, width, height, format, gain } => {
                let result = compute_compare(&a, &b, width, height, format, gain);
                WorkerDone::Compared { job_id, result }
            }
        };
        if sender.send(done).is_err() {
            return;
        }
        (wake)();
    }
}

fn encode_capture_png(
    image: &CapturedImage,
    channel: CaptureChannel,
    range: Option<[f32; 2]>,
) -> Result<Vec<u8>, ToolError> {
    let rgba = visualize_rgba(image, channel, range)?;
    encode_rgba_png(image.width, image.height, &rgba)
}

fn visualize_rgba(
    image: &CapturedImage,
    channel: CaptureChannel,
    range: Option<[f32; 2]>,
) -> Result<Cow<'_, [u8]>, ToolError> {
    let pixel_count = (image.width as usize)
        .checked_mul(image.height as usize)
        .ok_or_else(|| ToolError::TooLarge("capture dimensions overflowed".to_owned()))?;
    let expected_bytes = pixel_count
        .checked_mul(image.format.bytes_per_pixel() as usize)
        .ok_or_else(|| ToolError::TooLarge("capture byte count overflowed".to_owned()))?;
    if image.bytes.len() < expected_bytes {
        return Err(ToolError::CaptureFailed("capture image was truncated".to_owned()));
    }
    if channel == CaptureChannel::Rgb && range.is_none() {
        match image.format {
            CaptureFormat::Rgba8Unorm => return Ok(Cow::Borrowed(&image.bytes[..expected_bytes])),
            CaptureFormat::Bgra8Unorm => {
                let mut out = vec![0u8; pixel_count * 4];
                for (src, dst) in image.bytes[..expected_bytes]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(out.as_chunks_mut::<4>().0.iter_mut())
                {
                    *dst = [src[2], src[1], src[0], src[3]];
                }
                return Ok(Cow::Owned(out));
            }
            _ => {}
        }
    }
    let [min, max] = range.unwrap_or([0.0, 1.0]);
    let inv_span = 1.0 / (max - min);
    let mut out = vec![0u8; pixel_count * 4];
    let bpp = image.format.bytes_per_pixel() as usize;
    for (index, dst) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let offset = index * bpp;
        let pixel = &image.bytes[offset..offset + bpp];
        *dst = match image.format {
            CaptureFormat::Rgba8Unorm | CaptureFormat::Bgra8Unorm | CaptureFormat::Rgba16Float => {
                let [r, g, b, a] = read_rgba_f32(image.format, pixel);
                match channel {
                    CaptureChannel::Rgb => {
                        if !r.is_finite() || !g.is_finite() || !b.is_finite() {
                            NON_FINITE_RGBA
                        } else {
                            [
                                map_to_u8(r, min, inv_span),
                                map_to_u8(g, min, inv_span),
                                map_to_u8(b, min, inv_span),
                                255,
                            ]
                        }
                    }
                    CaptureChannel::R => map_scalar_rgba(r, min, inv_span),
                    CaptureChannel::G => map_scalar_rgba(g, min, inv_span),
                    CaptureChannel::B => map_scalar_rgba(b, min, inv_span),
                    CaptureChannel::A => map_scalar_rgba(a, min, inv_span),
                }
            }
            CaptureFormat::R32Float | CaptureFormat::Depth32Float => {
                let scalar = read_scalar_f32(pixel);
                let value = match channel {
                    CaptureChannel::Rgb | CaptureChannel::R => scalar,
                    CaptureChannel::G | CaptureChannel::B => 0.0,
                    CaptureChannel::A => 1.0,
                };
                map_scalar_rgba(value, min, inv_span)
            }
        };
    }
    Ok(Cow::Owned(out))
}

fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, ToolError> {
    let mut writer = LimitedWriter::new(MAX_PNG_BYTES);
    let encode_result = {
        let mut encoder = Encoder::new(&mut writer, width, height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.write_header().and_then(|mut png_writer| png_writer.write_image_data(rgba))
    };
    if writer.exceeded || writer.buf.len() > MAX_PNG_BYTES {
        return Err(ToolError::TooLarge(
            "encoded PNG exceeded the 16 MiB limit; try a smaller size with set_render_size"
                .to_owned(),
        ));
    }
    encode_result
        .map_err(|error| ToolError::CaptureFailed(format!("encoding PNG failed: {error}")))?;
    Ok(writer.buf)
}

fn compute_compare(
    a_raw: &[u8],
    b_raw: &[u8],
    width: u32,
    height: u32,
    format: CaptureFormat,
    gain: f32,
) -> Result<CompareOutput, ToolError> {
    let pixel_count = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| ToolError::TooLarge("capture dimensions overflowed".to_owned()))?;
    let bpp = format.bytes_per_pixel() as usize;
    let expected_bytes = pixel_count
        .checked_mul(bpp)
        .ok_or_else(|| ToolError::TooLarge("capture byte count overflowed".to_owned()))?;
    if a_raw.len() < expected_bytes || b_raw.len() < expected_bytes {
        return Err(ToolError::CaptureFailed("capture data was truncated".to_owned()));
    }
    let mut diff_rgba = vec![0u8; pixel_count * 4];
    let mut sum_abs = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut max_abs = 0.0f64;
    let mut finite_samples = 0u64;
    let mut different_pixels = 0u64;
    let gain_f64 = f64::from(gain);
    match format {
        CaptureFormat::Rgba8Unorm | CaptureFormat::Bgra8Unorm | CaptureFormat::Rgba16Float => {
            for (index, dst) in diff_rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let offset = index * bpp;
                let va = read_rgba_f32(format, &a_raw[offset..offset + bpp]);
                let vb = read_rgba_f32(format, &b_raw[offset..offset + bpp]);
                let mut pixel_differs = false;
                let mut non_finite_diff = false;
                let mut channel_diffs = [0.0f64; 4];
                for channel in 0..4 {
                    let (ca, cb) = (va[channel], vb[channel]);
                    if ca.is_finite() && cb.is_finite() {
                        let diff = (f64::from(ca) - f64::from(cb)).abs();
                        channel_diffs[channel] = diff;
                        sum_abs += diff;
                        sum_sq += diff * diff;
                        max_abs = max_abs.max(diff);
                        finite_samples += 1;
                        if diff > 0.0 {
                            pixel_differs = true;
                        }
                    } else if !same_non_finite(ca, cb) {
                        pixel_differs = true;
                        non_finite_diff = true;
                    }
                }
                if pixel_differs {
                    different_pixels += 1;
                }
                *dst = if non_finite_diff {
                    NON_FINITE_RGBA
                } else {
                    [
                        unit_to_u8(channel_diffs[0] * gain_f64),
                        unit_to_u8(channel_diffs[1] * gain_f64),
                        unit_to_u8(channel_diffs[2] * gain_f64),
                        255,
                    ]
                };
            }
        }
        CaptureFormat::R32Float | CaptureFormat::Depth32Float => {
            for (index, dst) in diff_rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let offset = index * bpp;
                let ca = read_scalar_f32(&a_raw[offset..offset + bpp]);
                let cb = read_scalar_f32(&b_raw[offset..offset + bpp]);
                if ca.is_finite() && cb.is_finite() {
                    let diff = (f64::from(ca) - f64::from(cb)).abs();
                    sum_abs += diff;
                    sum_sq += diff * diff;
                    max_abs = max_abs.max(diff);
                    finite_samples += 1;
                    if diff > 0.0 {
                        different_pixels += 1;
                    }
                    let shade = unit_to_u8(diff * gain_f64);
                    *dst = [shade, shade, shade, 255];
                } else if same_non_finite(ca, cb) {
                    *dst = [0, 0, 0, 255];
                } else {
                    different_pixels += 1;
                    *dst = NON_FINITE_RGBA;
                }
            }
        }
    }
    let png = encode_rgba_png(width, height, &diff_rgba)?;
    let (mae, rmse) = if finite_samples > 0 {
        let count = finite_samples as f64;
        (sum_abs / count, (sum_sq / count).sqrt())
    } else {
        (0.0, 0.0)
    };
    Ok(CompareOutput {
        mae,
        rmse,
        max_abs_error: max_abs,
        different_pixels,
        total_pixels: pixel_count as u64,
        png,
    })
}

fn decode_pixel(format: CaptureFormat, raw: &[u8], width: u32, x: u32, y: u32) -> Vec<PixelValue> {
    let bpp = format.bytes_per_pixel() as usize;
    let index = (y as usize) * (width as usize) + (x as usize);
    let offset = index * bpp;
    let pixel = &raw[offset..offset + bpp];
    match format {
        CaptureFormat::Rgba8Unorm | CaptureFormat::Bgra8Unorm | CaptureFormat::Rgba16Float => {
            read_rgba_f32(format, pixel).into_iter().map(PixelValue::from_f32).collect()
        }
        CaptureFormat::R32Float | CaptureFormat::Depth32Float => {
            vec![PixelValue::from_f32(read_scalar_f32(pixel))]
        }
    }
}

fn read_rgba_f32(format: CaptureFormat, pixel: &[u8]) -> [f32; 4] {
    match format {
        CaptureFormat::Rgba8Unorm => [
            f32::from(pixel[0]) / 255.0,
            f32::from(pixel[1]) / 255.0,
            f32::from(pixel[2]) / 255.0,
            f32::from(pixel[3]) / 255.0,
        ],
        CaptureFormat::Bgra8Unorm => [
            f32::from(pixel[2]) / 255.0,
            f32::from(pixel[1]) / 255.0,
            f32::from(pixel[0]) / 255.0,
            f32::from(pixel[3]) / 255.0,
        ],
        CaptureFormat::Rgba16Float => [
            f16_to_f32(u16::from_le_bytes([pixel[0], pixel[1]])),
            f16_to_f32(u16::from_le_bytes([pixel[2], pixel[3]])),
            f16_to_f32(u16::from_le_bytes([pixel[4], pixel[5]])),
            f16_to_f32(u16::from_le_bytes([pixel[6], pixel[7]])),
        ],
        CaptureFormat::R32Float | CaptureFormat::Depth32Float => {
            [read_scalar_f32(pixel), 0.0, 0.0, 1.0]
        }
    }
}

fn read_scalar_f32(pixel: &[u8]) -> f32 {
    f32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]])
}

fn map_to_u8(value: f32, min: f32, inv_span: f32) -> u8 {
    let t = ((value - min) * inv_span).clamp(0.0, 1.0);
    (t * 255.0).round() as u8
}

fn map_scalar_rgba(value: f32, min: f32, inv_span: f32) -> [u8; 4] {
    if !value.is_finite() {
        return NON_FINITE_RGBA;
    }
    let shade = map_to_u8(value, min, inv_span);
    [shade, shade, shade, 255]
}

fn unit_to_u8(value: f64) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn same_non_finite(a: f32, b: f32) -> bool {
    (a.is_nan() && b.is_nan()) || (a.is_infinite() && b.is_infinite() && a.signum() == b.signum())
}

fn parse_view_mode(name: Option<&str>) -> Result<Option<ViewMode>, ToolError> {
    let Some(name) = name else {
        return Ok(None);
    };
    match ViewMode::NAMES.iter().find(|(candidate, _)| *candidate == name) {
        Some((_, mode)) => Ok(Some(*mode)),
        None => {
            let names: Vec<&str> = ViewMode::NAMES.iter().map(|(name, _)| *name).collect();
            Err(ToolError::InvalidArguments(format!(
                "unknown view_mode \"{name}\"; valid names: {}",
                names.join(", ")
            )))
        }
    }
}

fn map_capture_error(error: CaptureError) -> ToolError {
    match error {
        CaptureError::Busy => ToolError::Busy,
        CaptureError::UnknownTexture { .. } => ToolError::NotFound(error.to_string()),
        CaptureError::UnsupportedFormat { .. } | CaptureError::NotCopyable { .. } => {
            ToolError::InvalidArguments(error.to_string())
        }
        CaptureError::TooLarge { .. } => ToolError::TooLarge(error.to_string()),
        CaptureError::Memory(_) => ToolError::OutOfMemory(error.to_string()),
        CaptureError::NoWorkingShaders => ToolError::NoWorkingShaders,
        CaptureError::ShaderError(message) => ToolError::ShaderError(message),
        CaptureError::DeviceLost => ToolError::DeviceLost(error.to_string()),
        CaptureError::FrameNotDrawn(_)
        | CaptureError::BufferCreate(_)
        | CaptureError::MapFailed(_) => ToolError::CaptureFailed(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;

    fn save_capture(
        store: &mut CaptureStore,
        width: u32,
        height: u32,
        format: CaptureFormat,
        raw: Vec<u8>,
        png: Vec<u8>,
    ) -> McpCaptureId {
        let id = McpCaptureId::new(store.next_id().get());
        let saved = SavedCapture {
            id,
            width,
            height,
            format,
            raw: Arc::from(raw),
            png: Arc::from(png),
            in_use: 0,
        };
        store.insert(saved, 0).expect("insert failed");
        id
    }

    #[test]
    fn capture_rejects_unknown_view_mode() {
        let args = CaptureArgs { view_mode: Some("nope".into()), ..CaptureArgs::default() };
        match parse_view_mode(args.view_mode.as_deref()) {
            Err(ToolError::InvalidArguments(message)) => {
                assert!(message.contains("ao"), "{message}")
            }
            other => panic!("expected InvalidArguments, got {other:?}"),
        }
        assert_matches!(parse_view_mode(Some("ao")), Ok(Some(ViewMode::AmbientOcclusion)));
    }

    #[test]
    fn f16_to_f32_converts_special_and_normal_values() {
        let cases = [
            (0x0000u16, 0.0f32),
            (0x3c00, 1.0),
            (0xbc00, -1.0),
            (0x4000, 2.0),
            (0x3800, 0.5),
            (0x7bff, 65_504.0),
            (0x0400, 2.0f32.powi(-14)),
            (0x0001, 2.0f32.powi(-24)),
            (0x03ff, 1023.0 * 2.0f32.powi(-24)),
        ];
        for (bits, expected) in cases {
            assert_eq!(f16_to_f32(bits), expected, "bits={bits:#06x}");
        }
        let neg_zero = f16_to_f32(0x8000);
        assert_eq!(neg_zero, 0.0);
        assert!(neg_zero.is_sign_negative());

        let pos_inf = f16_to_f32(0x7c00);
        assert!(pos_inf.is_infinite() && pos_inf.is_sign_positive());

        let neg_inf = f16_to_f32(0xfc00);
        assert!(neg_inf.is_infinite() && neg_inf.is_sign_negative());

        assert!(f16_to_f32(0x7e00).is_nan());
        assert!(f16_to_f32(0x7c01).is_nan());
        assert!(f16_to_f32(0xfe00).is_nan());
    }

    #[test]
    fn read_pixels_returns_raw_values_and_rejects_out_of_bounds() {
        let mut store = CaptureStore::new();

        let rgba8_id = save_capture(
            &mut store,
            2,
            1,
            CaptureFormat::Rgba8Unorm,
            vec![255, 0, 128, 255, 0, 255, 0, 128],
            Vec::new(),
        );
        let read = store
            .read_pixels(&ReadPixelsArgs { capture: rgba8_id, pixels: vec![[0, 0], [1, 0]] })
            .expect("read rgba8 failed");
        assert_eq!(read.format, "Rgba8Unorm");
        assert_eq!(read.pixels.len(), 2);
        assert_eq!(
            read.pixels[0].values,
            vec![
                PixelValue::Finite(1.0),
                PixelValue::Finite(0.0),
                PixelValue::Finite(f64::from(128.0f32 / 255.0)),
                PixelValue::Finite(1.0),
            ]
        );
        let oob = store.read_pixels(&ReadPixelsArgs { capture: rgba8_id, pixels: vec![[2, 0]] });
        assert_matches!(oob, Err(ToolError::InvalidArguments(_)));

        let mut f16_bytes = Vec::new();
        for bits in [0x3c00u16, 0x7c00, 0xfc00, 0x7e00] {
            f16_bytes.extend_from_slice(&bits.to_le_bytes());
        }
        let f16_id =
            save_capture(&mut store, 1, 1, CaptureFormat::Rgba16Float, f16_bytes, Vec::new());
        let f16_read = store
            .read_pixels(&ReadPixelsArgs { capture: f16_id, pixels: vec![[0, 0]] })
            .expect("read rgba16f failed");
        assert_eq!(
            f16_read.pixels[0].values,
            vec![
                PixelValue::Finite(1.0),
                PixelValue::Infinity,
                PixelValue::NegInfinity,
                PixelValue::Nan,
            ]
        );

        let depth_bytes: Vec<u8> =
            [0.25f32, 0.75f32].into_iter().flat_map(f32::to_le_bytes).collect();
        let depth_id =
            save_capture(&mut store, 2, 1, CaptureFormat::Depth32Float, depth_bytes, Vec::new());
        let depth_read = store
            .read_pixels(&ReadPixelsArgs { capture: depth_id, pixels: vec![[0, 0], [1, 0]] })
            .expect("read depth failed");
        assert_eq!(depth_read.format, "Depth32Float");
        assert_eq!(depth_read.pixels[0].values, vec![PixelValue::Finite(0.25)]);
        assert_eq!(depth_read.pixels[1].values, vec![PixelValue::Finite(0.75)]);
    }

    #[test]
    fn compare_captures_computes_exact_metrics_and_rejects_mismatches() {
        let identical_raw = vec![50, 100, 150, 255, 10, 20, 30, 255];
        let identical =
            compute_compare(&identical_raw, &identical_raw, 2, 1, CaptureFormat::Rgba8Unorm, 4.0)
                .expect("identical compare failed");
        assert_eq!(identical.mae, 0.0);
        assert_eq!(identical.rmse, 0.0);
        assert_eq!(identical.max_abs_error, 0.0);
        assert_eq!(identical.different_pixels, 0);
        assert_eq!(identical.total_pixels, 2);
        assert!(!identical.png.is_empty());

        let a_depth: Vec<u8> = [0.2f32, 0.5f32].into_iter().flat_map(f32::to_le_bytes).collect();
        let b_depth: Vec<u8> = [0.2f32, 0.9f32].into_iter().flat_map(f32::to_le_bytes).collect();
        let diff = compute_compare(&a_depth, &b_depth, 2, 1, CaptureFormat::Depth32Float, 2.0)
            .expect("depth compare failed");
        let expected_d = (f64::from(0.5f32) - f64::from(0.9f32)).abs();
        assert!((diff.mae - expected_d / 2.0).abs() < 1e-12);
        assert!((diff.rmse - (expected_d * expected_d / 2.0).sqrt()).abs() < 1e-12);
        assert!((diff.max_abs_error - expected_d).abs() < 1e-12);
        assert_eq!(diff.different_pixels, 1);
        assert_eq!(diff.total_pixels, 2);

        let mut store = CaptureStore::new();
        let a = save_capture(
            &mut store,
            2,
            1,
            CaptureFormat::Rgba8Unorm,
            identical_raw.clone(),
            Vec::new(),
        );
        let wrong_size =
            save_capture(&mut store, 1, 1, CaptureFormat::Rgba8Unorm, vec![0; 4], Vec::new());
        let wrong_format =
            save_capture(&mut store, 2, 1, CaptureFormat::Depth32Float, a_depth, Vec::new());

        let size_err = store.begin_compare(CompareCapturesArgs { a, b: wrong_size, gain: None });
        assert_matches!(size_err, Err(ToolError::InvalidArguments(_)));

        let format_err =
            store.begin_compare(CompareCapturesArgs { a, b: wrong_format, gain: None });
        assert_matches!(format_err, Err(ToolError::InvalidArguments(_)));
    }

    #[test]
    fn capture_store_enforces_count_and_ram_limits_skipping_in_use() {
        let mut store = CaptureStore::with_limits(MAX_CAPTURES, 1000);
        let mut ids = Vec::new();
        for _ in 0..MAX_CAPTURES {
            let id =
                save_capture(&mut store, 1, 1, CaptureFormat::Rgba8Unorm, vec![0; 60], vec![0; 40]);
            ids.push(id);
        }
        assert_eq!(store.saved.len(), MAX_CAPTURES);
        assert_eq!(store.saved_bytes(), 800);

        store.saved[0].in_use = 1;

        let ninth =
            save_capture(&mut store, 1, 1, CaptureFormat::Rgba8Unorm, vec![0; 60], vec![0; 40]);
        assert_eq!(ninth.get(), 9);
        assert_eq!(store.saved.len(), MAX_CAPTURES);
        assert!(store.get(ids[0]).is_some());
        assert!(store.get(ids[1]).is_none());
        assert!(store.get(ninth).is_some());

        let reserved =
            store.reserve(500, SlotRequirement::NotRequired).expect("ram eviction failed");
        assert_eq!(reserved, 500);
        assert!(store.used_bytes() <= 1000);
        assert!(store.get(ids[0]).is_some());
        store.release(reserved);

        for capture in &mut store.saved {
            capture.in_use = 1;
        }
        let saved_before = store.saved.len();
        let oom = store.reserve(900, SlotRequirement::NotRequired);
        assert_matches!(oom, Err(ToolError::OutOfMemory(_)));
        assert_eq!(store.saved.len(), saved_before);
    }
}
