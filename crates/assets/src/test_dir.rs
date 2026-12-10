use std::{
    env, fs, io,
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use crate::{paths, project::Project};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("assets-test-{}-{id}", process::id()));
        fs::create_dir_all(&path).expect("creating temp dir failed");
        Self(paths::canonical(&path).expect("canonicalizing temp dir failed"))
    }

    pub(crate) fn open_project(&self) -> Project {
        fs::write(self.0.join("test.proj"), "Title: Test\nStartupScene: start.scn\n")
            .expect("writing the manifest failed");
        Project::open(&self.0).expect("opening the project failed")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        }
    }
}
