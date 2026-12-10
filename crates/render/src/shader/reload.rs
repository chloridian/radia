use std::{
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use tracing::{debug, error, warn};

use crate::{
    frame::ShaderCheckError,
    pipelines::{self, Layouts, Pipelines},
    shader::{
        ShaderError, Sources,
        files::{self, Tree},
    },
    thread::WakeMain,
};

const CHECK_INTERVAL: Duration = Duration::from_millis(250);
const UNREADABLE_LIMIT: Duration = Duration::from_secs(2);
const SHUTDOWN_LIMIT: Duration = Duration::from_millis(500);
const COMMAND_CAPACITY: usize = 4;

type CheckResult = Arc<Mutex<Option<(u64, Result<(), ShaderCheckError>)>>>;

#[derive(Debug)]
pub(crate) enum Reload<P = Pipelines> {
    Built(P, Sources),
    Failed(ShaderError),
    Cleared,
}

enum Command {
    Check(u64),
}

struct RunningReloader {
    commands: Option<SyncSender<Command>>,
    done: Receiver<()>,
    slot: Arc<Mutex<Option<Reload>>>,
    check_result: CheckResult,
    paused: Arc<AtomicBool>,
    exit: Arc<OnceLock<&'static str>>,
    join: Option<JoinHandle<()>>,
    exit_logged: bool,
    next_check: u64,
    pending_check: Option<u64>,
}

impl RunningReloader {
    fn take(&mut self) -> Option<Reload> {
        let reload = self.slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if reload.is_none()
            && !self.exit_logged
            && let Some(reason) = self.exit.get()
        {
            self.exit_logged = true;
            warn!(%reason, "shader reloading stopped");
        }
        reload
    }

    fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    fn start_check(&mut self) -> Option<Result<(), ShaderCheckError>> {
        let Some(commands) = &self.commands else {
            return Some(Err(ShaderCheckError::Unavailable("shader reloading stopped".to_owned())));
        };
        self.next_check = self.next_check.wrapping_add(1);
        let id = self.next_check;
        *self.check_result.lock().unwrap_or_else(PoisonError::into_inner) = None;
        match commands.try_send(Command::Check(id)) {
            Ok(()) => {
                self.pending_check = Some(id);
                None
            }
            Err(TrySendError::Full(_)) => {
                Some(Err(ShaderCheckError::Unavailable("shader check is already busy".to_owned())))
            }
            Err(TrySendError::Disconnected(_)) => {
                Some(Err(ShaderCheckError::Unavailable("shader reloading stopped".to_owned())))
            }
        }
    }

    fn has_pending_check(&self) -> bool {
        self.pending_check.is_some()
    }

    fn poll_check(&mut self) -> Option<Result<(), ShaderCheckError>> {
        let expected = self.pending_check?;
        let mut guard = self.check_result.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((id, result)) = guard.take() else {
            let reason = self.exit.get()?;
            self.pending_check = None;
            return Some(Err(ShaderCheckError::Unavailable((*reason).to_owned())));
        };
        if id == expected {
            self.pending_check = None;
            Some(result)
        } else {
            None
        }
    }
}

impl Drop for RunningReloader {
    fn drop(&mut self) {
        self.commands = None;
        let Some(join) = self.join.take() else {
            return;
        };
        match self.done.recv_timeout(SHUTDOWN_LIMIT) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if join.join().is_err() {
                    warn!("the shader reload thread panicked");
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                warn!("the shader reload thread didn't stop in time");
            }
        }
    }
}

pub(crate) struct Reloader {
    running: Option<RunningReloader>,
}

impl Reloader {
    pub(crate) fn spawn(
        device: wgpu::Device,
        layouts: Layouts,
        wireframe: bool,
        pipeline_cache: Option<wgpu::PipelineCache>,
        tried: Option<(Sources, Option<ShaderError>)>,
        wake: WakeMain,
    ) -> Self {
        let (commands, receiver) = mpsc::sync_channel(COMMAND_CAPACITY);
        let (done_sender, done) = mpsc::sync_channel(1);
        let slot = Arc::new(Mutex::new(None));
        let check_result = Arc::new(Mutex::new(None));
        let paused = Arc::new(AtomicBool::new(false));
        let exit = Arc::new(OnceLock::new());
        let watch = Watch::new(tried);
        let thread_slot = Arc::clone(&slot);
        let thread_check = Arc::clone(&check_result);
        let thread_paused = Arc::clone(&paused);
        let thread_exit = Arc::clone(&exit);
        let join = thread::Builder::new().name("Shader Reload".to_owned()).spawn(move || {
            let guard = ExitGuard {
                exit: thread_exit,
                done: done_sender,
                wake: Arc::clone(&wake),
                normal: false,
            };
            let shared = WatchShared {
                slot: &thread_slot,
                check_result: &thread_check,
                paused: &thread_paused,
                wake: &wake,
            };
            run_watch(watch, device, layouts, wireframe, pipeline_cache, &receiver, shared);
            guard.finish();
        });
        let running = match join {
            Ok(join) => Some(RunningReloader {
                commands: Some(commands),
                done,
                slot,
                check_result,
                paused,
                exit,
                join: Some(join),
                exit_logged: false,
                next_check: 0,
                pending_check: None,
            }),
            Err(error) => {
                error!(%error, "shader reloading couldn't start");
                None
            }
        };
        Self { running }
    }

    pub(crate) fn take(&mut self) -> Option<Reload> {
        self.running.as_mut().and_then(RunningReloader::take)
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        if let Some(running) = &self.running {
            running.set_paused(paused);
        }
    }

    pub(crate) fn start_check(&mut self) -> Option<Result<(), ShaderCheckError>> {
        match &mut self.running {
            Some(running) => running.start_check(),
            None => Some(Err(ShaderCheckError::Unavailable(
                "shader reloading isn't available".to_owned(),
            ))),
        }
    }

    pub(crate) fn has_pending_check(&self) -> bool {
        self.running.as_ref().is_some_and(RunningReloader::has_pending_check)
    }

    pub(crate) fn poll_check(&mut self) -> Option<Result<(), ShaderCheckError>> {
        self.running.as_mut().and_then(RunningReloader::poll_check)
    }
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
            "the shader reload thread panicked"
        } else if self.normal {
            "shader reloading stopped"
        } else {
            "the shader reload thread stopped unexpectedly"
        };
        if self.exit.set(reason).is_err() {
            debug!("shader reload exit was already recorded");
        }
        if self.done.try_send(()).is_err() {
            debug!("nothing is waiting for the shader reload thread to stop");
        }
        (self.wake)();
    }
}

struct Tried {
    tree: Arc<Tree>,
    error: Option<ShaderError>,
}

struct Watch {
    built: Option<Sources>,
    tried: Option<Tried>,
    pending: Option<Arc<Tree>>,
    unreadable_since: Option<Instant>,
    reported: Option<ShaderError>,
}

impl Watch {
    fn new(tried: Option<(Sources, Option<ShaderError>)>) -> Self {
        let (built, tried) = match tried {
            Some((sources, error)) => {
                let tried = Tried { tree: Arc::clone(sources.tree()), error };
                (Some(sources), Some(tried))
            }
            None => (None, None),
        };
        Self { built, tried, pending: None, unreadable_since: None, reported: None }
    }

    fn check<P>(
        &mut self,
        now: Instant,
        mut read: impl FnMut() -> Result<Arc<Tree>, ShaderError>,
        build: impl FnOnce(Option<&Sources>, Arc<Tree>) -> Result<(P, Sources), ShaderError>,
    ) -> Option<Reload<P>> {
        match read() {
            Ok(tree) => self.readable(tree, read, build),
            Err(error @ ShaderError::Unreadable { .. }) => {
                let since = *self.unreadable_since.get_or_insert(now);
                if now.saturating_duration_since(since) >= UNREADABLE_LIMIT {
                    self.fail(error)
                } else {
                    None
                }
            }
            Err(error) => {
                self.unreadable_since = None;
                self.fail(error)
            }
        }
    }

    fn readable<P>(
        &mut self,
        tree: Arc<Tree>,
        read: impl FnOnce() -> Result<Arc<Tree>, ShaderError>,
        build: impl FnOnce(Option<&Sources>, Arc<Tree>) -> Result<(P, Sources), ShaderError>,
    ) -> Option<Reload<P>> {
        self.unreadable_since = None;
        if let Some(tried) = self.tried.as_ref().filter(|tried| tried.tree == tree) {
            self.pending = None;
            return self.reported.take().map(|_| match &tried.error {
                Some(error) => Reload::Failed(error.clone()),
                None => Reload::Cleared,
            });
        }
        if self.pending.as_ref() != Some(&tree) {
            self.pending = Some(tree);
            return None;
        }
        self.pending = None;
        let (reload, _) = self.build(tree, read, build)?;
        self.reported = None;
        Some(reload)
    }

    fn check_now<P>(
        &mut self,
        mut read: impl FnMut() -> Result<Arc<Tree>, ShaderError>,
        build: impl FnOnce(Option<&Sources>, Arc<Tree>) -> Result<(P, Sources), ShaderError>,
    ) -> (Option<Reload<P>>, Result<(), ShaderCheckError>) {
        self.pending = None;
        match read() {
            Ok(tree) => {
                self.unreadable_since = None;
                if let Some(tried) = self.tried.as_ref().filter(|tried| tried.tree == tree) {
                    let reload = self.reported.take().map(|_| match &tried.error {
                        Some(error) => Reload::Failed(error.clone()),
                        None => Reload::Cleared,
                    });
                    let result = match &tried.error {
                        Some(error) => Err(ShaderCheckError::Shader(error.to_string())),
                        None => Ok(()),
                    };
                    return (reload, result);
                }
                let Some((reload, error)) = self.build(tree, read, build) else {
                    return (
                        None,
                        Err(ShaderCheckError::Unavailable(
                            "shader files changed during the check".to_owned(),
                        )),
                    );
                };
                self.reported = None;
                let result = match error {
                    Some(error) => Err(ShaderCheckError::Shader(error.to_string())),
                    None => Ok(()),
                };
                (Some(reload), result)
            }
            Err(error) => {
                self.unreadable_since = None;
                let message = error.to_string();
                let reload = self.fail(error);
                (reload, Err(ShaderCheckError::Shader(message)))
            }
        }
    }

    fn build<P>(
        &mut self,
        tree: Arc<Tree>,
        read: impl FnOnce() -> Result<Arc<Tree>, ShaderError>,
        build: impl FnOnce(Option<&Sources>, Arc<Tree>) -> Result<(P, Sources), ShaderError>,
    ) -> Option<(Reload<P>, Option<ShaderError>)> {
        let built = build(self.built.as_ref(), Arc::clone(&tree));
        if !read().is_ok_and(|after| after == tree) {
            return None;
        }
        let (reload, error) = match built {
            Ok((pipelines, sources)) => {
                self.built = Some(sources.clone());
                (Reload::Built(pipelines, sources), None)
            }
            Err(error) => (Reload::Failed(error.clone()), Some(error)),
        };
        self.tried = Some(Tried { tree, error: error.clone() });
        Some((reload, error))
    }

    fn fail<P>(&mut self, error: ShaderError) -> Option<Reload<P>> {
        self.pending = None;
        if self.reported.as_ref() != Some(&error) {
            self.reported = Some(error.clone());
            Some(Reload::Failed(error))
        } else {
            None
        }
    }
}

struct WatchShared<'a> {
    slot: &'a Mutex<Option<Reload>>,
    check_result: &'a CheckResult,
    paused: &'a AtomicBool,
    wake: &'a WakeMain,
}

fn run_watch(
    mut watch: Watch,
    device: wgpu::Device,
    layouts: Layouts,
    wireframe: bool,
    pipeline_cache: Option<wgpu::PipelineCache>,
    commands: &Receiver<Command>,
    shared: WatchShared<'_>,
) {
    loop {
        let command = match commands.recv_timeout(CHECK_INTERVAL) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match command {
            Some(Command::Check(id)) => {
                profiler::scope!("ShaderReload.Check");
                let (reload, result) = watch.check_now(files::read_tree, |built, tree| {
                    profiler::scope!("ShaderReload.Build");
                    build(&device, &layouts, wireframe, pipeline_cache.as_ref(), built, tree)
                });
                if let Some(reload) = reload {
                    *shared.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(reload);
                }
                *shared.check_result.lock().unwrap_or_else(PoisonError::into_inner) =
                    Some((id, result));
                (shared.wake)();
            }
            None => {
                if shared.paused.load(Ordering::Acquire) {
                    continue;
                }
                profiler::scope!("ShaderReload.Check");
                if let Some(reload) =
                    watch.check(Instant::now(), files::read_tree, |built, tree| {
                        profiler::scope!("ShaderReload.Build");
                        build(&device, &layouts, wireframe, pipeline_cache.as_ref(), built, tree)
                    })
                {
                    *shared.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(reload);
                    (shared.wake)();
                }
            }
        }
    }
}

fn build(
    device: &wgpu::Device,
    layouts: &Layouts,
    wireframe: bool,
    pipeline_cache: Option<&wgpu::PipelineCache>,
    built: Option<&Sources>,
    tree: Arc<Tree>,
) -> Result<(Pipelines, Sources), ShaderError> {
    let sources = Sources::rebuild(built, tree)?;
    let pipelines = pipelines::build(device, layouts, wireframe, &sources, pipeline_cache)?;
    Ok((pipelines, sources))
}

#[cfg(test)]
mod tests {
    use std::{assert_matches, cell::Cell};

    use super::*;

    type BuildResult = Result<(u32, Sources), ShaderError>;

    fn tree(text: &str) -> Arc<Tree> {
        Arc::new(Tree::from([("passes/opaque.slang".to_owned(), text.to_owned())]))
    }

    fn sources(text: &str) -> Sources {
        Sources::from_tree(tree(text))
    }

    fn unreadable() -> ShaderError {
        ShaderError::Unreadable {
            file: "passes/opaque.slang".to_owned(),
            reason: "not found".to_owned(),
        }
    }

    fn compile_error(message: &str) -> ShaderError {
        ShaderError::pipeline("opaque", message)
    }

    fn building(
        builds: &Cell<u32>,
    ) -> impl FnOnce(Option<&Sources>, Arc<Tree>) -> BuildResult + '_ {
        move |_, tree| {
            builds.set(builds.get() + 1);
            Ok((builds.get(), Sources::from_tree(tree)))
        }
    }

    fn failing(
        builds: &Cell<u32>,
        error: &ShaderError,
    ) -> impl FnOnce(Option<&Sources>, Arc<Tree>) -> BuildResult {
        let error = error.clone();
        move |_, _| {
            builds.set(builds.get() + 1);
            Err(error)
        }
    }

    fn never_built(_: Option<&Sources>, _: Arc<Tree>) -> BuildResult {
        panic!("should not build")
    }

    #[test]
    fn check_requires_two_identical_reads_before_building() {
        let now = Instant::now();
        let mut watch = Watch::new(Some((sources("v1"), None)));
        let builds = Cell::new(0);

        assert!(watch.check(now, || Ok(tree("v2")), building(&builds)).is_none());
        assert_eq!(builds.get(), 0);

        assert!(watch.check(now, || Ok(tree("v3")), building(&builds)).is_none());
        assert_eq!(builds.get(), 0);

        let built = watch.check(now, || Ok(tree("v3")), building(&builds));
        assert_matches!(built, Some(Reload::Built(1, _)));
        assert_eq!(builds.get(), 1);

        assert!(watch.check(now, || Ok(tree("v3")), building(&builds)).is_none());
        assert_eq!(builds.get(), 1);
    }

    #[test]
    fn rebuild_starts_from_the_last_built_sources() {
        let now = Instant::now();
        let mut watch = Watch::new(Some((sources("v1"), None)));
        let previous_trees = Cell::new(0);
        let base = |built: Option<&Sources>, current: Arc<Tree>| -> BuildResult {
            if built.is_some_and(|built| **built.tree() == *tree("v1")) {
                previous_trees.set(previous_trees.get() + 1);
            }
            Ok((0, Sources::from_tree(current)))
        };

        assert!(watch.check(now, || Ok(tree("v2")), never_built).is_none());
        assert!(watch.check(now, || Ok(tree("v2")), base).is_some());
        assert_eq!(previous_trees.get(), 1);
    }

    #[test]
    fn unreadable_waits_for_two_second_grace_period() {
        let start = Instant::now();
        let mut watch = Watch::new(Some((sources("v1"), None)));

        assert!(watch.check(start, || Err(unreadable()), never_built).is_none());
        assert!(
            watch
                .check(
                    start + UNREADABLE_LIMIT - Duration::from_millis(1),
                    || Err(unreadable()),
                    never_built
                )
                .is_none()
        );
        let failed = watch.check(start + UNREADABLE_LIMIT, || Err(unreadable()), never_built);
        assert_matches!(failed, Some(Reload::Failed(ShaderError::Unreadable { .. })));
        assert!(
            watch
                .check(
                    start + UNREADABLE_LIMIT + Duration::from_secs(1),
                    || Err(unreadable()),
                    never_built
                )
                .is_none()
        );

        let cleared = watch.check(start + Duration::from_secs(4), || Ok(tree("v1")), never_built);
        assert_matches!(cleared, Some(Reload::Cleared));

        let again = start + Duration::from_secs(5);
        assert!(watch.check(again, || Err(unreadable()), never_built).is_none());
        assert!(
            watch.check(again + Duration::from_secs(1), || Ok(tree("v1")), never_built).is_none()
        );
        assert!(
            watch
                .check(again + Duration::from_secs(2), || Err(unreadable()), never_built)
                .is_none()
        );
    }

    #[test]
    fn failed_reload_is_retained_and_cleared_on_revert() {
        let now = Instant::now();
        let mut watch = Watch::new(Some((sources("good"), None)));
        let builds = Cell::new(0);
        let err = compile_error("bad shader");

        assert!(watch.check(now, || Ok(tree("bad")), failing(&builds, &err)).is_none());
        let failed = watch.check(now, || Ok(tree("bad")), failing(&builds, &err));
        assert_matches!(failed, Some(Reload::Failed(ref e)) if e == &err);
        assert_eq!(builds.get(), 1);

        assert!(watch.check(now, || Ok(tree("bad")), building(&builds)).is_none());
        assert_eq!(builds.get(), 1);

        let too_large = ShaderError::TooLarge { file: "passes/opaque.slang".to_owned() };
        let transient = watch.check(now, || Err(too_large.clone()), never_built);
        assert_matches!(transient, Some(Reload::Failed(ref e)) if e == &too_large);

        let retained = watch.check(now, || Ok(tree("bad")), never_built);
        assert_matches!(retained, Some(Reload::Failed(ref e)) if e == &err);
        assert_eq!(builds.get(), 1);

        assert!(watch.check(now, || Ok(tree("good")), never_built).is_none());
        let rebuilt = watch.check(now, || Ok(tree("good")), building(&builds));
        assert_matches!(rebuilt, Some(Reload::Built(2, _)));
        assert_eq!(builds.get(), 2);

        let transient = watch.check(now, || Err(too_large.clone()), never_built);
        assert_matches!(transient, Some(Reload::Failed(ref e)) if e == &too_large);
        let cleared = watch.check(now, || Ok(tree("good")), never_built);
        assert_matches!(cleared, Some(Reload::Cleared));
        assert_eq!(builds.get(), 2);
    }

    #[test]
    fn build_is_discarded_when_files_change_during_compilation() {
        let now = Instant::now();
        let mut watch = Watch::new(Some((sources("v1"), None)));
        let builds = Cell::new(0);
        let reads = Cell::new(0);
        let edited_during_build = || {
            reads.set(reads.get() + 1);
            Ok(tree(if reads.get() == 3 { "v2-edited" } else { "v2" }))
        };

        assert!(watch.check(now, edited_during_build, building(&builds)).is_none());
        assert!(watch.check(now, edited_during_build, building(&builds)).is_none());
        assert_eq!(builds.get(), 1);

        let unchanged = || Ok(tree("v2"));
        assert!(watch.check(now, unchanged, building(&builds)).is_none());
        let rebuilt = watch.check(now, unchanged, building(&builds));
        assert_matches!(rebuilt, Some(Reload::Built(2, _)));
        assert_eq!(builds.get(), 2);
    }

    #[test]
    fn on_demand_check_builds_changed_shaders_without_debounce_and_reports_errors() {
        let mut watch = Watch::new(Some((sources("good"), None)));
        let builds = Cell::new(0);

        let (reload, result) = watch.check_now(|| Ok(tree("good")), never_built);
        assert!(reload.is_none());
        assert_eq!(result, Ok(()));
        assert_eq!(builds.get(), 0);

        let err = compile_error("syntax error");
        let (reload, result) = watch.check_now(|| Ok(tree("bad")), failing(&builds, &err));
        assert_matches!(reload, Some(Reload::Failed(ref e)) if e == &err);
        assert!(result.is_err());
        assert_eq!(builds.get(), 1);

        let (reload, result) = watch.check_now(|| Ok(tree("bad")), building(&builds));
        assert!(reload.is_none());
        assert!(result.is_err());
        assert_eq!(builds.get(), 1);

        let (reload, result) = watch.check_now(|| Ok(tree("fixed")), building(&builds));
        assert_matches!(reload, Some(Reload::Built(2, _)));
        assert_eq!(result, Ok(()));
        assert_eq!(builds.get(), 2);

        let (reload, result) = watch.check_now(|| Err(unreadable()), never_built);
        assert_matches!(reload, Some(Reload::Failed(ShaderError::Unreadable { .. })));
        assert!(result.is_err());
    }
}
