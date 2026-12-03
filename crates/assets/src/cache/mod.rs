mod product;
mod source;
mod write;

use std::{
    env,
    fmt::{self, Display, Formatter},
    io,
    path::{Path, PathBuf},
};

use thiserror::Error;
use write::write_atomic;

const TEMP_MARKER: &str = ".tmp-";

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("cache file {path} couldn't be accessed")]
    Io { path: PathBuf, source: io::Error },
    #[error("product {path} has {bytes} bytes, more than the cache accepts")]
    TooLarge { path: PathBuf, bytes: u64 },
    #[error("source file {path} changed while it was being hashed")]
    SourceChanged { path: PathBuf },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProductKind {
    Texture,
    Model,
    Material,
}

impl ProductKind {
    const ALL: [Self; 3] = [Self::Texture, Self::Model, Self::Material];

    fn extension(self) -> &'static str {
        match self {
            Self::Texture => "tex",
            Self::Model => "mdl",
            Self::Material => "mat",
        }
    }

    fn tag(self) -> u8 {
        match self {
            Self::Texture => 1,
            Self::Model => 2,
            Self::Material => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProductKey([u8; 32]);

impl ProductKey {
    pub fn derive(sources: &[ContentHash], importer_version: u32, settings: &[u8]) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(&(sources.len() as u64).to_le_bytes());
        for source in sources {
            hasher.update(&source.0);
        }
        hasher.update(&importer_version.to_le_bytes());
        hasher.update(settings);
        Self(*hasher.finalize().as_bytes())
    }
}

impl Display for ProductKey {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EvictReport {
    pub removed_files: u64,
    pub removed_bytes: u64,
    pub kept_bytes: u64,
}

#[derive(Debug)]
pub struct Cache {
    assets: PathBuf,
    sources: PathBuf,
}

struct LeBytes<'a>(&'a [u8]);

impl<'a> LeBytes<'a> {
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn rest(self) -> &'a [u8] {
        self.0
    }
}

#[cfg(target_os = "windows")]
pub fn default_root() -> Option<PathBuf> {
    absolute_var("LOCALAPPDATA").map(|local| local.join("Radia").join("cache"))
}

#[cfg(target_os = "macos")]
pub fn default_root() -> Option<PathBuf> {
    absolute_var("HOME").map(|home| home.join("Library").join("Caches").join("Radia"))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
pub fn default_root() -> Option<PathBuf> {
    absolute_var("XDG_CACHE_HOME")
        .map(|cache| cache.join("radia"))
        .or_else(|| absolute_var("HOME").map(|home| home.join(".cache").join("radia")))
}

fn absolute_var(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(env::var_os(name)?);
    path.is_absolute().then_some(path)
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> CacheError {
    move |source| CacheError::Io { path: path.to_owned(), source }
}

#[cfg(test)]
mod tests {
    use std::{
        fs, process,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    pub(super) struct TempDir(pub(super) PathBuf);

    impl TempDir {
        pub(super) fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!("radia-assets-cache-{}-{id}", process::id()));
            fs::create_dir_all(&path).expect("creating temp dir failed");
            Self(path)
        }

        pub(super) fn cache(&self) -> Cache {
            Cache::open(self.0.join("cache")).expect("opening the cache failed")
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
    fn product_key_changes_with_every_input() {
        let first = ContentHash([1; 32]);
        let second = ContentHash([2; 32]);
        let base = ProductKey::derive(&[first, second], 7, b"settings");
        let shifted_version = u32::from_le_bytes([2; 4]);
        let shifted_settings = [[2; 28].as_slice(), &7u32.to_le_bytes(), b"settings"].concat();
        let variants = [
            ProductKey::derive(&[first], shifted_version, &shifted_settings),
            ProductKey::derive(&[ContentHash([3; 32]), second], 7, b"settings"),
            ProductKey::derive(&[second, first], 7, b"settings"),
            ProductKey::derive(&[first, second], 8, b"settings"),
            ProductKey::derive(&[first, second], 7, b"settinga"),
        ];
        for variant in variants {
            assert_ne!(variant, base);
        }
        assert_eq!(ProductKey::derive(&[first, second], 7, b"settings"), base);
        let text = base.to_string();
        assert_eq!(text.len(), 64);
        assert!(text.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    }
}
