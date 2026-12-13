mod meta;
mod scan;

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
};

pub use scan::MetaPolicy;
pub(crate) use scan::{AssetKind, asset_kind};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AssetId(Uuid);

impl AssetId {
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::new_v4())
    }
}

impl fmt::Display for AssetId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.hyphenated().fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct ImportSettings {}

impl ImportSettings {
    pub(crate) fn key_bytes(&self) -> Vec<u8> {
        let Self {} = self;
        Vec::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub id: AssetId,
    pub path: PathBuf,
    pub import: ImportSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RegistryError {
    #[error(
        "{} has no asset ID: it isn't a glTF or HDR file in the project, or its .meta file is missing",
        path.display()
    )]
    Unregistered { path: PathBuf },
    #[error("{} has no asset ID: {reason}", path.display())]
    Unusable { path: PathBuf, reason: String },
    #[error(
        "asset {id} is used by both {} and {}; delete the .meta file of the copy and reopen the project",
        first.display(),
        second.display()
    )]
    Ambiguous { id: AssetId, first: PathBuf, second: PathBuf },
    #[error("asset {id} isn't in the project")]
    UnknownId { id: AssetId },
}

#[derive(Debug, Default)]
pub struct AssetRegistry {
    assets: HashMap<AssetId, Slot>,
    paths: HashMap<PathBuf, PathSlot>,
}

impl AssetRegistry {
    pub fn asset(&self, id: AssetId) -> Result<&Asset, RegistryError> {
        match self.assets.get(&id) {
            Some(Slot::Unique(asset)) => Ok(asset),
            Some(Slot::Ambiguous { first, second }) => {
                Err(RegistryError::Ambiguous { id, first: first.clone(), second: second.clone() })
            }
            None => Err(RegistryError::UnknownId { id }),
        }
    }

    pub fn asset_at(&self, path: &Path) -> Result<&Asset, RegistryError> {
        match self.paths.get(path) {
            Some(PathSlot::Id(id)) => self.asset(*id),
            Some(PathSlot::Unusable(reason)) => {
                Err(RegistryError::Unusable { path: path.to_owned(), reason: reason.clone() })
            }
            None => Err(RegistryError::Unregistered { path: path.to_owned() }),
        }
    }
}

#[derive(Debug)]
enum Slot {
    Unique(Asset),
    Ambiguous { first: PathBuf, second: PathBuf },
}

#[derive(Debug)]
enum PathSlot {
    Id(AssetId),
    Unusable(String),
}
