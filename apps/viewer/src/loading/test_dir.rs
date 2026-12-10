use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use assets::Project;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("viewer-loading-{}-{id}", process::id()));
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

pub(super) fn open_project(root: &Path) -> Project {
    fs::create_dir_all(root).expect("creating project failed");
    fs::write(root.join("game.proj"), "Title: Game\nStartupScene: scenes/sponza.scn\n")
        .expect("writing manifest failed");
    Project::open(root).expect("opening project failed")
}
