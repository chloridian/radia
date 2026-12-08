use std::{
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use tracing::{debug, info, warn};
use wgpu::util;

use crate::device::Gpu;

const MAX_PIPELINE_CACHE_BYTES: u64 = 64 << 20;
const TEMP_MARKER: &str = ".tmp-";
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

pub(crate) struct PipelineCache {
    cache: wgpu::PipelineCache,
    path: PathBuf,
    last_saved: Option<Vec<u8>>,
    saved_first_frame: bool,
}

impl PipelineCache {
    pub(crate) fn open(gpu: &Gpu, dir: &Path) -> Option<Self> {
        if !gpu.pipeline_cache {
            return None;
        }
        let key = util::pipeline_cache_key(&gpu.adapter.get_info())?;
        let path = dir.join(key);
        let initial = read_limited(&path, MAX_PIPELINE_CACHE_BYTES);
        // SAFETY: `initial` is keyed to this adapter via `pipeline_cache_key`, bounded
        // in size, and `fallback: true` lets wgpu ignore invalid data.
        let cache = unsafe {
            gpu.device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor {
                label: Some("pipeline cache"),
                data: initial.as_deref(),
                fallback: true,
            })
        };
        info!(
            path = %path.display(),
            loaded_bytes = initial.as_ref().map_or(0, Vec::len),
            "pipeline cache opened"
        );
        Some(Self { cache, path, last_saved: initial, saved_first_frame: false })
    }

    pub(crate) fn wgpu(&self) -> &wgpu::PipelineCache {
        &self.cache
    }

    pub(crate) fn save_after_first_frame(&mut self) {
        if !self.saved_first_frame {
            self.saved_first_frame = true;
            self.save_if_changed();
        }
    }

    pub(crate) fn save_if_changed(&mut self) {
        let Some(bytes) = self.cache.get_data() else {
            return;
        };
        if bytes.is_empty() || self.last_saved.as_deref() == Some(bytes.as_slice()) {
            return;
        }
        if bytes.len() as u64 > MAX_PIPELINE_CACHE_BYTES {
            warn!(
                path = %self.path.display(),
                bytes = bytes.len(),
                limit = MAX_PIPELINE_CACHE_BYTES,
                "pipeline cache exceeds size limit, skipping save"
            );
            return;
        }
        match write_atomic(&self.path, &bytes) {
            Ok(()) => {
                info!(path = %self.path.display(), bytes = bytes.len(), "pipeline cache saved");
                self.last_saved = Some(bytes);
            }
            Err(error) => {
                warn!(path = %self.path.display(), %error, "failed to save pipeline cache");
            }
        }
    }
}

fn read_limited(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return None,
        Err(error) => {
            warn!(path = %path.display(), %error, "failed to open pipeline cache");
            return None;
        }
    };
    if let Ok(metadata) = file.metadata()
        && metadata.len() > limit
    {
        warn!(
            path = %path.display(),
            bytes = metadata.len(),
            limit,
            "pipeline cache exceeds size limit, ignoring"
        );
        return None;
    }
    let mut bytes = Vec::new();
    if let Err(error) = file.take(limit.saturating_add(1)).read_to_end(&mut bytes) {
        warn!(path = %path.display(), %error, "failed to read pipeline cache");
        return None;
    }
    if bytes.len() as u64 > limit {
        warn!(path = %path.display(), limit, "pipeline cache exceeds size limit, ignoring");
        return None;
    }
    Some(bytes)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut temp_os = path.as_os_str().to_os_string();
    temp_os.push(format!("{TEMP_MARKER}{}-{seq}", process::id()));
    let temp_path = PathBuf::from(temp_os);
    let write_result = (|| -> io::Result<()> {
        let mut file = File::create(&temp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        if let Err(remove_error) = fs::remove_file(&temp_path) {
            debug!(
                path = %temp_path.display(),
                error = %remove_error,
                "failed to remove temporary pipeline cache"
            );
        }
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        if let Err(remove_error) = fs::remove_file(&temp_path) {
            debug!(
                path = %temp_path.display(),
                error = %remove_error,
                "failed to remove temporary pipeline cache"
            );
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::env;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!("render-{label}-{}-{seq}", process::id()));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.0));
        }
    }

    #[test]
    fn read_limited_handles_missing_valid_and_oversized_files() {
        let dir = TempDir::new("pipeline-cache-read");
        let missing = dir.path().join("missing.bin");
        assert_eq!(read_limited(&missing, 16), None);

        let valid = dir.path().join("valid.bin");
        fs::write(&valid, b"hello pipeline").expect("write valid file");
        assert_eq!(read_limited(&valid, 16), Some(b"hello pipeline".to_vec()));

        let oversized = dir.path().join("oversized.bin");
        fs::write(&oversized, vec![0xAB; 17]).expect("write oversized file");
        assert_eq!(read_limited(&oversized, 16), None);
    }

    #[test]
    fn write_atomic_replaces_existing_and_leaves_no_temp_file() {
        let dir = TempDir::new("pipeline-cache-write");
        let target = dir.path().join("nested").join("cache.bin");

        write_atomic(&target, b"first version").expect("write initial file");
        assert_eq!(fs::read(&target).expect("read initial file"), b"first version");

        write_atomic(&target, b"second version").expect("replace existing file");
        assert_eq!(fs::read(&target).expect("read replaced file"), b"second version");

        let parent = target.parent().expect("target parent");
        let entries: Vec<String> = fs::read_dir(parent)
            .expect("read parent dir")
            .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, vec!["cache.bin".to_owned()]);
        assert!(entries.iter().all(|name| !name.contains(TEMP_MARKER)));
    }
}
