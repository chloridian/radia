use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Write},
    path::{self, Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use serde_saphyr::SerializeError;
use thiserror::Error;
use tracing::warn;

use super::{
    Entity, Id, SceneFile,
    validate::{EntityLabel, SceneFileProblem},
};
use crate::{
    paths,
    project::Project,
    registry::{Asset, AssetId, AssetKind, AssetRegistry, asset_kind},
    yaml::{self, YamlError, YamlLimits, at},
};

pub(super) const SCENE_EXTENSION: &str = "scn";
const MAX_SCENE_BYTES: u64 = 16 << 20;
const MAX_SCENE_DEPTH: usize = 16;
const MAX_SCENE_NODES: usize = 1_500_000;
const MAX_SCENE_EVENTS: usize = 2_000_000;
const TEMP_MARKER: &str = ".tmp-";

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum SceneError {
    #[error("couldn't read scene {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{} isn't a .scn file with a UTF-8 name", path.display())]
    NotAScene { path: PathBuf },
    #[error("{} is outside the open project", path.display())]
    OutsideProject { path: PathBuf },
    #[error("scene {} is larger than 16 MiB", path.display())]
    TooLarge { path: PathBuf },
    #[error("scene {} isn't valid YAML{}", path.display(), at(*line, *column))]
    Malformed { path: PathBuf, line: u64, column: u64 },
    #[error("scene {} has an unknown field{}", path.display(), at(*line, *column))]
    UnknownField { path: PathBuf, line: u64, column: u64 },
    #[error("scene {} is missing the field {field}", path.display())]
    MissingField { path: PathBuf, field: &'static str },
    #[error("scene {} isn't valid: {source}", path.display())]
    Invalid { path: PathBuf, source: SceneFileProblem },
    #[error("couldn't format scene {}", path.display())]
    Format { path: PathBuf, source: SerializeError },
    #[error("couldn't write scene {}", path.display())]
    Write { path: PathBuf, source: io::Error },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub name: String,
    pub path: PathBuf,
    pub root: PathBuf,
    pub file: SceneFile,
    pub models: Vec<SceneModel>,
    pub sky: Option<Asset>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneModel {
    pub entity: Id,
    pub asset: Asset,
}

pub fn read_scene(
    path: &Path,
    project: &Project,
    registry: &AssetRegistry,
) -> Result<Scene, SceneError> {
    let path = project.root().join(path);
    let io_error = |source| SceneError::Io { path: path.clone(), source };
    let shown = path::absolute(&path).map_err(io_error)?;
    let path = paths::canonical(&path).map_err(io_error)?;
    let Some(name) = scene_name(&path) else {
        return Err(SceneError::NotAScene { path });
    };
    let name = name.to_owned();
    if !path.starts_with(project.root()) {
        return Err(SceneError::OutsideProject { path });
    }
    let limits = YamlLimits {
        bytes: MAX_SCENE_BYTES,
        depth: MAX_SCENE_DEPTH,
        nodes: MAX_SCENE_NODES,
        events: MAX_SCENE_EVENTS,
    };
    let file: SceneFile = yaml::read_yaml(&path, limits).map_err(|error| {
        let path = path.clone();
        match error {
            YamlError::Io(source) => SceneError::Io { path, source },
            YamlError::TooLarge => SceneError::TooLarge { path },
            YamlError::UnknownField { line, column } => {
                SceneError::UnknownField { path, line, column }
            }
            YamlError::MissingField { field } => SceneError::MissingField { path, field },
            YamlError::Malformed { line, column } => SceneError::Malformed { path, line, column },
        }
    })?;
    let invalid = |source| SceneError::Invalid { path: path.clone(), source };
    file.check().map_err(invalid)?;
    let (models, sky) = resolve_assets(&file, registry).map_err(invalid)?;
    Ok(Scene { name, path: shown, root: project.root().to_owned(), file, models, sky })
}

pub fn write_scene(path: &Path, file: &SceneFile) -> Result<(), SceneError> {
    let text =
        file.to_yaml().map_err(|source| SceneError::Format { path: path.to_owned(), source })?;
    if text.len() as u64 > MAX_SCENE_BYTES {
        return Err(SceneError::TooLarge { path: path.to_owned() });
    }
    let write_error = |source| SceneError::Write { path: path.to_owned(), source };
    let temp = temp_path(path);
    let written = File::create_new(&temp).and_then(|mut file| {
        file.write_all(text.as_bytes())?;
        file.sync_all()
    });
    let renamed = written.and_then(|()| fs::rename(&temp, path));
    if renamed.is_err()
        && let Err(error) = fs::remove_file(&temp)
        && error.kind() != io::ErrorKind::NotFound
    {
        warn!(path = %temp.display(), %error, "couldn't remove a temporary scene file");
    }
    renamed.map_err(write_error)
}

fn resolve_assets(
    file: &SceneFile,
    registry: &AssetRegistry,
) -> Result<(Vec<SceneModel>, Option<Asset>), SceneFileProblem> {
    let mut models = Vec::new();
    let mut sky = None;
    for entity in &file.entities {
        if let Some(mesh) = entity.mesh {
            let asset = resolve(registry, entity, "MeshId", mesh.mesh_id, AssetKind::Model)?;
            models.push(SceneModel { entity: entity.id, asset });
        }
        if let Some(hdri) = entity.hdri_sky {
            sky = Some(resolve(registry, entity, "SkyId", hdri.sky_id, AssetKind::Sky)?);
        }
    }
    Ok((models, sky))
}

fn resolve(
    registry: &AssetRegistry,
    entity: &Entity,
    role: &'static str,
    id: AssetId,
    kind: AssetKind,
) -> Result<Asset, SceneFileProblem> {
    let label = EntityLabel::of(entity);
    let asset = registry.asset(id).map_err(|source| SceneFileProblem::UnknownAsset {
        entity: label.clone(),
        role,
        source: Box::new(source),
    })?;
    if asset_kind(&asset.path) != Some(kind) {
        let expected = match kind {
            AssetKind::Model => "a glTF model",
            AssetKind::Sky => "an HDR sky",
        };
        return Err(SceneFileProblem::WrongAssetKind {
            entity: label,
            role,
            path: asset.path.display().to_string(),
            expected,
        });
    }
    Ok(asset.clone())
}

pub(super) fn scene_name(path: &Path) -> Option<&str> {
    if path.extension() != Some(OsStr::new(SCENE_EXTENSION)) {
        return None;
    }
    path.file_stem()?.to_str()
}

fn temp_path(path: &Path) -> PathBuf {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let mut name = OsString::from(path.as_os_str());
    name.push(format!("{TEMP_MARKER}{}-{id}", process::id()));
    PathBuf::from(name)
}

#[cfg(test)]
#[path = "read_tests.rs"]
mod tests;
