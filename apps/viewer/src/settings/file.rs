#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use cvars::MAX_CFG_BYTES;
use tracing::warn;

const FILE_NAME: &str = "settings.cfg";
const RETRY_DELAY: Duration = Duration::from_secs(1);

#[cfg(target_os = "windows")]
pub fn config_dir() -> Option<PathBuf> {
    absolute_var("APPDATA").map(|roaming| roaming.join("Radia"))
}

#[cfg(target_os = "macos")]
pub fn config_dir() -> Option<PathBuf> {
    absolute_var("HOME").map(|home| home.join("Library").join("Application Support").join("Radia"))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn config_dir() -> Option<PathBuf> {
    absolute_var("XDG_CONFIG_HOME")
        .map(|config| config.join("radia"))
        .or_else(|| absolute_var("HOME").map(|home| home.join(".config").join("radia")))
}

pub fn read(dir: &Path) -> Option<String> {
    let path = dir.join(FILE_NAME);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
        Err(error) => {
            warn!(path = %path.display(), %error, "couldn't read the settings file");
            return None;
        }
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(MAX_CFG_BYTES as u64 + 1).read_to_end(&mut bytes) {
        warn!(path = %path.display(), %error, "couldn't read the settings file");
        return None;
    }
    if bytes.len() > MAX_CFG_BYTES {
        warn!(path = %path.display(), limit = MAX_CFG_BYTES, "the settings file is too large, so it was ignored");
        return None;
    }
    match String::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(error) => {
            warn!(path = %path.display(), %error, "the settings file isn't valid UTF-8, so it was ignored");
            None
        }
    }
}

pub struct Saver {
    shared: Arc<Shared>,
    done: Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

struct Shared {
    slot: Mutex<Slot>,
    wake: Condvar,
    retry_delay: Duration,
    #[cfg(test)]
    failed_writes: AtomicU64,
}

enum Next {
    Text(String),
    Retry,
    Stop,
}

#[derive(Default)]
struct Slot {
    pending: Option<String>,
    stop: bool,
}

impl Saver {
    pub fn start(dir: PathBuf) -> io::Result<Self> {
        Self::with_retry_delay(dir, RETRY_DELAY)
    }

    fn with_retry_delay(dir: PathBuf, retry_delay: Duration) -> io::Result<Self> {
        let shared = Arc::new(Shared {
            slot: Mutex::default(),
            wake: Condvar::new(),
            retry_delay,
            #[cfg(test)]
            failed_writes: AtomicU64::new(0),
        });
        let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
        let thread = thread::Builder::new().name("settings".to_owned()).spawn({
            let shared = Arc::clone(&shared);
            move || {
                shared.run(&dir);
                drop(done_tx);
            }
        })?;
        Ok(Self { shared, done: done_rx, thread: Some(thread) })
    }

    pub fn submit(&self, text: String) {
        self.shared.lock().pending = Some(text);
        self.shared.wake.notify_one();
    }

    pub fn close(mut self, deadline: Instant) {
        self.shared.stop();
        let Some(thread) = self.thread.take() else {
            return;
        };
        match self.done.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                if thread.join().is_err() {
                    warn!("the settings saver panicked");
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                warn!(
                    "the settings saver didn't stop in time, so the last change may not be saved"
                );
            }
        }
    }
}

#[cfg(test)]
impl Saver {
    fn failed_writes(&self) -> u64 {
        self.shared.failed_writes.load(Ordering::Acquire)
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.wake.notify_all();
    }

    fn next(&self, retrying: bool) -> Next {
        let retry_at = Instant::now() + self.retry_delay;
        let mut slot = self.lock();
        loop {
            if let Some(text) = slot.pending.take() {
                return Next::Text(text);
            }
            if slot.stop {
                return Next::Stop;
            }
            if !retrying {
                slot = self.wake.wait(slot).unwrap_or_else(PoisonError::into_inner);
                continue;
            }
            let remaining = retry_at.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Next::Retry;
            }
            slot =
                self.wake.wait_timeout(slot, remaining).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    fn run(&self, dir: &Path) {
        let mut last_failure = None;
        let mut failed: Option<String> = None;
        loop {
            let (text, stopping) = match self.next(failed.is_some()) {
                Next::Text(text) => (text, false),
                Next::Retry => match failed.take() {
                    Some(text) => (text, false),
                    None => continue,
                },
                Next::Stop => match failed.take() {
                    Some(text) => (text, true),
                    None => return,
                },
            };
            match write(dir, &text) {
                Ok(()) => {
                    last_failure = None;
                    failed = None;
                }
                Err(error) => {
                    if last_failure != Some(error.kind()) {
                        warn!(dir = %dir.display(), %error, "couldn't save the settings");
                    }
                    last_failure = Some(error.kind());
                    failed = Some(text);
                    #[cfg(test)]
                    self.failed_writes.fetch_add(1, Ordering::Release);
                }
            }
            if stopping {
                return;
            }
        }
    }
}

fn write(dir: &Path, text: &str) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let temp = dir.join(format!("{FILE_NAME}.{}.tmp", process::id()));
    write_synced(&temp, text).and_then(|()| fs::rename(&temp, dir.join(FILE_NAME))).inspect_err(
        |_| {
            drop(fs::remove_file(&temp));
        },
    )
}

fn write_synced(path: &Path, text: &str) -> io::Result<()> {
    let mut file = File::create(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn absolute_var(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os(name)?);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
#[path = "file_tests.rs"]
mod tests;
