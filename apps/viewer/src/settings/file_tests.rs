use std::{
    env, fs, io,
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::Duration,
};

use super::*;

const CLOSE_LIMIT: Duration = Duration::from_secs(10);

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("viewer-settings-{}-{id}", process::id()));
        fs::create_dir_all(&path).expect("creating temp dir failed");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        }
    }
}

#[test]
fn saver_writes_the_latest_submit_and_leaves_no_temporary_file() {
    let dir = TempDir::new();
    let saver = Saver::start(dir.0.clone()).expect("starting the saver failed");
    for text in ["a 1\n", "a 2\n", "a 3\n", "a 4\n"] {
        saver.submit(text.to_owned());
    }
    saver.close(Instant::now() + CLOSE_LIMIT);
    assert_eq!(fs::read_to_string(dir.0.join(FILE_NAME)).expect("reading failed"), "a 4\n");
    let names: Vec<_> = fs::read_dir(&dir.0)
        .expect("listing the temp dir failed")
        .map(|entry| entry.expect("reading a dir entry failed").file_name())
        .collect();
    assert_eq!(names, [FILE_NAME]);
}

#[test]
fn saver_creates_a_missing_config_folder() {
    let dir = TempDir::new();
    let config = dir.0.join("nested").join("config");
    let saver = Saver::start(config.clone()).expect("starting the saver failed");
    saver.submit("a 1\n".to_owned());
    saver.close(Instant::now() + CLOSE_LIMIT);
    assert_eq!(fs::read_to_string(config.join(FILE_NAME)).expect("reading failed"), "a 1\n");
}

#[test]
fn saver_replaces_an_existing_file() {
    let dir = TempDir::new();
    fs::write(dir.0.join(FILE_NAME), "old 1\n").expect("writing failed");
    let saver = Saver::start(dir.0.clone()).expect("starting the saver failed");
    saver.submit(String::new());
    saver.close(Instant::now() + CLOSE_LIMIT);
    assert_eq!(fs::read_to_string(dir.0.join(FILE_NAME)).expect("reading failed"), "");
}

#[test]
fn read_accepts_only_a_valid_file_within_the_limit() {
    let dir = TempDir::new();
    assert_eq!(read(&dir.0), None);

    let cases: [(&str, Vec<u8>, Option<usize>); 3] = [
        ("at the limit", vec![b'a'; MAX_CFG_BYTES], Some(MAX_CFG_BYTES)),
        ("over the limit", vec![b'a'; MAX_CFG_BYTES + 1], None),
        ("not UTF-8", vec![0xff, 0xfe], None),
    ];
    for (name, bytes, expected) in cases {
        fs::write(dir.0.join(FILE_NAME), bytes).expect("writing failed");
        assert_eq!(read(&dir.0).map(|text| text.len()), expected, "{name}");
    }
}

fn block(dir: &TempDir) -> PathBuf {
    let blocker = dir.0.join(FILE_NAME);
    fs::create_dir(&blocker).expect("creating the blocker failed");
    blocker
}

fn wait_for_content(dir: &TempDir, expected: &str) {
    let deadline = Instant::now() + CLOSE_LIMIT;
    while Instant::now() < deadline {
        if fs::read_to_string(dir.0.join(FILE_NAME)).is_ok_and(|text| text == expected) {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("the settings file never held {expected:?}");
}

fn wait_for_failed_writes(saver: &Saver, count: u64) {
    let deadline = Instant::now() + CLOSE_LIMIT;
    while Instant::now() < deadline {
        if saver.failed_writes() >= count {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    panic!("the saver never failed {count} writes");
}

#[test]
fn saver_retries_a_failed_write() {
    let dir = TempDir::new();
    let blocker = block(&dir);
    let saver = Saver::with_retry_delay(dir.0.clone(), Duration::from_millis(10))
        .expect("starting the saver failed");
    saver.submit(
        "a 1
"
        .to_owned(),
    );
    wait_for_failed_writes(&saver, 1);
    fs::remove_dir(&blocker).expect("removing the blocker failed");
    wait_for_content(
        &dir, "a 1
",
    );
    saver.close(Instant::now() + CLOSE_LIMIT);
}

#[test]
fn newer_submit_replaces_a_failed_text() {
    let dir = TempDir::new();
    let blocker = block(&dir);
    let saver = Saver::with_retry_delay(dir.0.clone(), Duration::from_secs(3600))
        .expect("starting the saver failed");
    saver.submit(
        "old 1
"
        .to_owned(),
    );
    wait_for_failed_writes(&saver, 1);
    saver.submit(
        "new 1
"
        .to_owned(),
    );
    wait_for_failed_writes(&saver, 2);
    fs::remove_dir(&blocker).expect("removing the blocker failed");
    saver.close(Instant::now() + CLOSE_LIMIT);
    assert_eq!(
        fs::read_to_string(dir.0.join(FILE_NAME)).expect("reading failed"),
        "new 1
"
    );
}

#[test]
fn close_makes_a_last_attempt_with_the_failed_text() {
    let dir = TempDir::new();
    let blocker = block(&dir);
    let saver = Saver::with_retry_delay(dir.0.clone(), Duration::from_secs(3600))
        .expect("starting the saver failed");
    saver.submit(
        "a 1
"
        .to_owned(),
    );
    wait_for_failed_writes(&saver, 1);
    fs::remove_dir(&blocker).expect("removing the blocker failed");
    saver.close(Instant::now() + CLOSE_LIMIT);
    assert_eq!(
        fs::read_to_string(dir.0.join(FILE_NAME)).expect("reading failed"),
        "a 1
"
    );
}
