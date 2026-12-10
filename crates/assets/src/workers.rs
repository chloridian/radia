use std::{
    collections::{HashSet, VecDeque},
    io,
    panic::{self, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use thiserror::Error;
use tracing::{debug, error};

use crate::{
    cache::{ProductKey, ProductKind},
    cancel::CancelToken,
    compiled_world::CompiledWorldNode,
    import::{
        ImportError, Importer, LoadedCompiledWorld, ModelImport, TextureImport, WorldPlacement,
    },
    material::TextureJob,
    registry::Asset,
};

pub const HANDOFF_CAPACITY: usize = 64;
pub const JOB_CAPACITY: usize = 65_536;

pub type Wake = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SceneId(pub u64);

#[derive(Clone, Debug, PartialEq)]
pub enum Job {
    Model {
        asset: Asset,
        root: PathBuf,
    },
    Texture(TextureJob),
    CompiledWorld {
        root: PathBuf,
        placements: Vec<WorldPlacement>,
    },
    CachedTexture {
        key: ProductKey,
    },
    SaveCompiledWorld {
        root: PathBuf,
        placements: Vec<WorldPlacement>,
        node: Box<CompiledWorldNode>,
        bounds_min: [f32; 3],
        bounds_max: [f32; 3],
    },
    EvictCache {
        budget_bytes: u64,
        keep: HashSet<(ProductKind, ProductKey)>,
    },
}

#[derive(Debug)]
pub enum Loaded {
    Model {
        scene: SceneId,
        path: PathBuf,
        result: Result<ModelImport, ImportError>,
    },
    Texture {
        scene: SceneId,
        job: TextureJob,
        result: Result<TextureImport, ImportError>,
    },
    CompiledWorld {
        scene: SceneId,
        result: Result<Option<LoadedCompiledWorld>, ImportError>,
    },
    CachedTexture {
        scene: SceneId,
        key: ProductKey,
        result: Result<Option<TextureImport>, ImportError>,
    },
    CompiledWorldSaved {
        scene: SceneId,
        products: Vec<(ProductKind, ProductKey)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum SubmitError {
    #[error("the asset job queue is full")]
    Full,
    #[error("the asset workers have stopped")]
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    Stopped,
    TimedOut,
}

pub struct AssetWorkers {
    shared: Arc<Shared>,
    exit: Receiver<()>,
    handles: Vec<JoinHandle<()>>,
}

impl AssetWorkers {
    pub fn start(
        importer: Importer,
        count: usize,
        wake: Wake,
    ) -> io::Result<(Self, Receiver<Loaded>)> {
        Self::start_with(importer, count, wake, HANDOFF_CAPACITY)
    }

    fn start_with(
        importer: Importer,
        count: usize,
        wake: Wake,
        handoff_capacity: usize,
    ) -> io::Result<(Self, Receiver<Loaded>)> {
        let count = count.max(1);
        let (handoff_tx, handoff_rx) = mpsc::sync_channel(handoff_capacity);
        let (exit_tx, exit_rx) = mpsc::sync_channel(count);
        let shared = Arc::new(Shared {
            importer,
            queue: Mutex::new(Queue::new()),
            ready: Condvar::new(),
            panicked_jobs: AtomicU64::new(0),
        });
        let mut handles = Vec::with_capacity(count);
        for index in 0..count {
            let worker_shared = Arc::clone(&shared);
            let worker_handoff = handoff_tx.clone();
            let worker_exit = exit_tx.clone();
            let worker_wake = Arc::clone(&wake);
            let spawn =
                thread::Builder::new().name(format!("asset worker {index}")).spawn(move || {
                    run_worker(&worker_shared, &worker_handoff, worker_exit, &worker_wake);
                });
            match spawn {
                Ok(handle) => handles.push(handle),
                Err(error) => {
                    stop_queue(&shared);
                    for handle in handles {
                        if handle.join().is_err() {
                            error!("asset worker thread panicked");
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok((Self { shared, exit: exit_rx, handles }, handoff_rx))
    }

    pub fn submit(
        &self,
        scene: SceneId,
        cancel: &CancelToken,
        job: Job,
    ) -> Result<(), SubmitError> {
        let mut queue = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.closed {
            return Err(SubmitError::Closed);
        }
        if queue.jobs.len() >= JOB_CAPACITY {
            return Err(SubmitError::Full);
        }
        queue.jobs.push_back(Queued { scene, cancel: cancel.clone(), job });
        self.shared.ready.notify_one();
        Ok(())
    }

    pub fn importer(&self) -> &Importer {
        &self.shared.importer
    }

    pub fn panicked_jobs(&self) -> u64 {
        self.shared.panicked_jobs.load(Ordering::Relaxed)
    }

    pub fn close(mut self, limit: Duration) -> CloseOutcome {
        stop_queue(&self.shared);
        let deadline = Instant::now().checked_add(limit);
        for _ in 0..self.handles.len() {
            let remaining = deadline
                .map_or(limit, |deadline| deadline.saturating_duration_since(Instant::now()));
            match self.exit.recv_timeout(remaining) {
                Ok(()) => {}
                Err(RecvTimeoutError::Timeout) => return CloseOutcome::TimedOut,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        for handle in self.handles.drain(..) {
            if handle.join().is_err() {
                error!("asset worker thread panicked");
            }
        }
        CloseOutcome::Stopped
    }
}

impl Drop for AssetWorkers {
    fn drop(&mut self) {
        stop_queue(&self.shared);
    }
}

struct Shared {
    importer: Importer,
    queue: Mutex<Queue>,
    ready: Condvar,
    panicked_jobs: AtomicU64,
}

struct Queue {
    jobs: VecDeque<Queued>,
    closed: bool,
}

impl Queue {
    fn new() -> Self {
        Self { jobs: VecDeque::new(), closed: false }
    }
}

struct Queued {
    scene: SceneId,
    cancel: CancelToken,
    job: Job,
}

struct ExitGuard {
    exit: SyncSender<()>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        if self.exit.try_send(()).is_err() {
            debug!("nothing is waiting for the asset worker to exit");
        }
    }
}

fn stop_queue(shared: &Shared) {
    let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
    queue.closed = true;
    queue.jobs.clear();
    shared.ready.notify_all();
}

fn run_worker(shared: &Shared, handoff: &SyncSender<Loaded>, exit: SyncSender<()>, wake: &Wake) {
    let _guard = ExitGuard { exit };
    loop {
        let queued = {
            let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if queue.closed {
                    return;
                }
                if let Some(job) = queue.jobs.pop_front() {
                    break job;
                }
                queue = shared.ready.wait(queue).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let Queued { scene, cancel, job } = queued;
        if cancel.is_canceled() {
            continue;
        }
        let label = job_label(&job);
        let loaded = match panic::catch_unwind(AssertUnwindSafe(|| {
            run_job(&shared.importer, scene, &cancel, job)
        })) {
            Ok(Some(loaded)) => loaded,
            Ok(None) => continue,
            Err(_) => {
                error!(%label, "asset worker panicked while importing");
                shared.panicked_jobs.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        if handoff.send(loaded).is_err() {
            return;
        }
        wake();
    }
}

fn run_job(importer: &Importer, scene: SceneId, cancel: &CancelToken, job: Job) -> Option<Loaded> {
    let loaded = match job {
        Job::Model { asset, root } => {
            let result = importer.import_model(&asset, &root, cancel);
            Loaded::Model { scene, path: asset.path, result }
        }
        Job::Texture(job) => {
            let result = importer.import_texture(&job, cancel);
            Loaded::Texture { scene, job, result }
        }
        Job::CompiledWorld { root, placements } => {
            let result = importer.load_compiled_world(&root, &placements, cancel);
            Loaded::CompiledWorld { scene, result }
        }
        Job::CachedTexture { key } => {
            let result = importer.load_cached_texture(key, cancel);
            Loaded::CachedTexture { scene, key, result }
        }
        Job::SaveCompiledWorld { root, placements, node, bounds_min, bounds_max } => {
            let products =
                importer.save_compiled_world(&root, &placements, &node, bounds_min, bounds_max);
            Loaded::CompiledWorldSaved { scene, products }
        }
        Job::EvictCache { budget_bytes, keep } => {
            importer.evict_cache(budget_bytes, &keep);
            return None;
        }
    };
    match &loaded {
        Loaded::Model { result: Err(ImportError::Canceled), .. }
        | Loaded::Texture { result: Err(ImportError::Canceled), .. }
        | Loaded::CompiledWorld { result: Err(ImportError::Canceled), .. }
        | Loaded::CachedTexture { result: Err(ImportError::Canceled), .. } => None,
        _ => Some(loaded),
    }
}

fn job_label(job: &Job) -> String {
    match job {
        Job::Model { asset, .. } => asset.path.display().to_string(),
        Job::Texture(
            TextureJob::BaseColor { image }
            | TextureJob::Normal { image }
            | TextureJob::RoughnessMetallic { image, .. }
            | TextureJob::Occlusion { image },
        ) => image.display().to_string(),
        Job::CompiledWorld { root, .. } | Job::SaveCompiledWorld { root, .. } => {
            root.display().to_string()
        }
        Job::CachedTexture { key } => format!("{key}.tex_c"),
        Job::EvictCache { .. } => "cache eviction".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        io::BufWriter,
        path::{Path, PathBuf},
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
            mpsc::{RecvError, TryRecvError},
        },
        time::Duration,
    };

    use png::{BitDepth, ColorType, Encoder};

    use super::{
        AssetWorkers, CloseOutcome, JOB_CAPACITY, Job, Loaded, SceneId, SubmitError, Wake,
    };
    use crate::{
        budget::CpuBudget, cancel::CancelToken, import::Importer, material::TextureJob,
        test_dir::TempDir,
    };

    fn write_png(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let file = File::create(&path).unwrap();
        let mut encoder = Encoder::new(BufWriter::new(file), 8, 8);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let pixels = vec![128u8; 8 * 8 * 4];
        writer.write_image_data(&pixels).unwrap();
        path
    }

    fn wake_counter() -> (Wake, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let wake_count = Arc::clone(&count);
        let wake: Wake = Arc::new(move || {
            wake_count.fetch_add(1, Ordering::Release);
        });
        (wake, count)
    }

    fn base_color_job(path: PathBuf) -> Job {
        Job::Texture(TextureJob::BaseColor { image: path })
    }

    #[test]
    fn workers_hand_off_results_with_their_scene() {
        let dir = TempDir::new();
        let path = write_png(&dir.0, "albedo.png");
        let (wake, wakes) = wake_counter();
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let (workers, rx) = AssetWorkers::start(importer, 1, wake).unwrap();
        let cancel = CancelToken::new();
        let expected_job = TextureJob::BaseColor { image: path.clone() };
        workers.submit(SceneId(7), &cancel, base_color_job(path)).unwrap();

        let loaded = rx.recv().unwrap();
        match loaded {
            Loaded::Texture { scene, job, result } => {
                assert_eq!(scene, SceneId(7));
                assert_eq!(job, expected_job);
                assert!(result.is_ok());
            }
            Loaded::Model { .. }
            | Loaded::CompiledWorld { .. }
            | Loaded::CachedTexture { .. }
            | Loaded::CompiledWorldSaved { .. } => panic!("expected texture result"),
        }
        assert_eq!(workers.close(Duration::from_secs(3)), CloseOutcome::Stopped);
        assert!(wakes.load(Ordering::Acquire) >= 1);
    }

    #[test]
    fn workers_skip_canceled_jobs() {
        let dir = TempDir::new();
        let path = write_png(&dir.0, "albedo.png");
        let (wake, _) = wake_counter();
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let (workers, rx) = AssetWorkers::start(importer, 1, wake).unwrap();
        let canceled = CancelToken::new();
        canceled.cancel();
        let live = CancelToken::new();
        for _ in 0..3 {
            workers.submit(SceneId(1), &canceled, base_color_job(path.clone())).unwrap();
        }
        workers.submit(SceneId(2), &live, base_color_job(path)).unwrap();

        let loaded = rx.recv().unwrap();
        match loaded {
            Loaded::Texture { scene, result, .. } => {
                assert_eq!(scene, SceneId(2));
                assert!(result.is_ok());
            }
            Loaded::Model { .. }
            | Loaded::CompiledWorld { .. }
            | Loaded::CachedTexture { .. }
            | Loaded::CompiledWorldSaved { .. } => panic!("expected texture result"),
        }
        assert_eq!(workers.close(Duration::from_secs(3)), CloseOutcome::Stopped);
        assert!(matches!(rx.try_recv(), Err(TryRecvError::Disconnected | TryRecvError::Empty)));
    }

    #[test]
    fn full_job_queue_rejects_submit() {
        let dir = TempDir::new();
        let path = write_png(&dir.0, "albedo.png");
        let (wake, _) = wake_counter();
        let budget = CpuBudget::new(32 << 20);
        let cancel = CancelToken::new();
        let hold = budget.reserve(32 << 20, &cancel).unwrap();
        let importer = Importer::new(None, budget);
        let (workers, _rx) = AssetWorkers::start(importer, 1, wake).unwrap();
        let job = base_color_job(path);

        let accepted = (0..=JOB_CAPACITY)
            .take_while(|_| workers.submit(SceneId(1), &cancel, job.clone()).is_ok())
            .count();

        assert!(accepted >= JOB_CAPACITY);
        assert_eq!(workers.submit(SceneId(1), &cancel, job), Err(SubmitError::Full));

        cancel.cancel();
        drop(hold);
        assert_eq!(workers.close(Duration::from_secs(3)), CloseOutcome::Stopped);
    }

    #[test]
    fn workers_wait_while_handoff_is_full() {
        let dir = TempDir::new();
        let paths =
            [write_png(&dir.0, "a.png"), write_png(&dir.0, "b.png"), write_png(&dir.0, "c.png")];
        let (wake, _) = wake_counter();
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let (workers, rx) = AssetWorkers::start_with(importer, 1, wake, 1).unwrap();
        let cancel = CancelToken::new();
        for path in &paths {
            workers.submit(SceneId(3), &cancel, base_color_job(path.clone())).unwrap();
        }

        for expected in &paths {
            let loaded = rx.recv().unwrap();
            match loaded {
                Loaded::Texture { scene, job, result } => {
                    assert_eq!(scene, SceneId(3));
                    assert_eq!(job, TextureJob::BaseColor { image: expected.clone() });
                    assert!(result.is_ok());
                }
                Loaded::Model { .. }
                | Loaded::CompiledWorld { .. }
                | Loaded::CachedTexture { .. }
                | Loaded::CompiledWorldSaved { .. } => panic!("expected texture result"),
            }
        }
        assert_eq!(workers.close(Duration::from_secs(3)), CloseOutcome::Stopped);
    }

    #[test]
    fn close_stops_waiting_workers() {
        let dir = TempDir::new();
        let path = write_png(&dir.0, "albedo.png");
        let (wake, _) = wake_counter();
        let budget = CpuBudget::new(32 << 20);
        let cancel = CancelToken::new();
        let hold = budget.reserve(32 << 20, &cancel).unwrap();
        let importer = Importer::new(None, budget);
        let (workers, _rx) = AssetWorkers::start(importer, 2, wake).unwrap();
        workers.submit(SceneId(1), &cancel, base_color_job(path.clone())).unwrap();
        workers.submit(SceneId(1), &cancel, base_color_job(path)).unwrap();

        cancel.cancel();
        assert_eq!(workers.close(Duration::from_secs(3)), CloseOutcome::Stopped);
        drop(hold);
    }

    #[test]
    fn dropped_pool_stops_workers() {
        let (wake, _) = wake_counter();
        let importer = Importer::new(None, CpuBudget::new(1 << 30));
        let (workers, rx) = AssetWorkers::start(importer, 2, wake).unwrap();
        drop(workers);
        assert!(matches!(rx.recv(), Err(RecvError)));
    }
}
