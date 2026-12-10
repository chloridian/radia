mod model;
mod texture;

use std::{
    collections::HashSet,
    fmt::Display,
    io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub use model::ModelImport;
pub use texture::TextureImport;
use thiserror::Error;
use tracing::{debug, warn};

use crate::{
    budget::{BudgetError, CpuBudget},
    cache::{Cache, ProductKey, ProductKind},
    gltf::GltfError,
    material::ImageProblem,
    model::{CompileError, PayloadError},
    texture::{TextureError, TexturePayloadError},
};

const JSON_PEAK_FACTOR: u64 = 16;
const MODEL_PEAK_NUMERATOR: u64 = 9;
const MODEL_PEAK_DENOMINATOR: u64 = 4;
const CACHED_TEXTURE_BYTES: u64 = 12 << 20;
const TAG_BASE_COLOR: u8 = 1;
const TAG_NORMAL: u8 = 2;
const TAG_ROUGHNESS_METALLIC: u8 = 3;
const TAG_OCCLUSION: u8 = 4;

#[derive(Debug)]
pub struct Importer {
    cache: Option<Cache>,
    budget: CpuBudget,
    cache_warned: AtomicBool,
}

impl Importer {
    #[must_use]
    pub fn new(cache: Option<Cache>, budget: CpuBudget) -> Self {
        Self { cache, budget, cache_warned: AtomicBool::new(false) }
    }

    pub fn evict_cache(&self, budget_bytes: u64, keep: &HashSet<(ProductKind, ProductKey)>) {
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        if let Err(error) = cache.evict(budget_bytes, keep) {
            self.cache_failed(&error);
        }
    }

    pub fn budget(&self) -> &CpuBudget {
        &self.budget
    }

    fn cache_failed(&self, error: &dyn Display) {
        if self.cache_warned.swap(true, Ordering::Relaxed) {
            debug!(%error, "asset cache failed");
        } else {
            warn!(%error, "asset cache failed");
        }
    }

    fn product_key(&self, sources: &[&Path], version: u32, settings: &[u8]) -> Option<ProductKey> {
        let cache = self.cache.as_ref()?;
        let mut hashes = Vec::with_capacity(sources.len());
        for path in sources {
            match cache.source_hash(path) {
                Ok(hash) => hashes.push(hash),
                Err(error) => {
                    self.cache_failed(&error);
                    return None;
                }
            }
        }
        Some(ProductKey::derive(&hashes, version, settings))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportNote {
    UnusableImage { index: usize, problem: ImageProblem },
    BakeSkipped { normal: (u32, u32), roughness: (u32, u32) },
}

#[derive(Debug, Error)]
pub enum ImportError {
    #[error(transparent)]
    Gltf(#[from] GltfError),
    #[error("{}: {source}", path.display())]
    Compile { path: PathBuf, source: CompileError },
    #[error("{}: {source}", path.display())]
    Texture { path: PathBuf, source: TextureError },
    #[error("{} couldn't be read: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{0}")]
    TooLarge(BudgetError),
    #[error("the import was canceled")]
    Canceled,
    #[error(transparent)]
    ModelPayload(#[from] PayloadError),
    #[error(transparent)]
    TexturePayload(#[from] TexturePayloadError),
}

fn budget_error(error: BudgetError) -> ImportError {
    match error {
        BudgetError::Canceled => ImportError::Canceled,
        other @ BudgetError::TooLarge { .. } => ImportError::TooLarge(other),
    }
}
