mod library;
mod paths;

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

pub use library::{Library, LibraryError, LibraryScene};
pub use paths::PathRule;
use paths::check_relative;
use serde::Deserialize;
use thiserror::Error;

const SCENE_EXTENSION: &str = "scene";
const SCENE_FORMAT_VERSION: u32 = 1;
const MAX_MODELS: usize = 256;
const MAX_SCENE_BYTES: u64 = 1 << 20;

#[derive(Debug, Error)]
pub enum SceneError {
    #[error("couldn't read scene {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{} isn't a .scene file with a UTF-8 name", path.display())]
    NotAScene { path: PathBuf },
    #[error("scene {} is larger than 1 MiB", path.display())]
    TooLarge { path: PathBuf },
    #[error("scene {} isn't valid: {message}", path.display())]
    Json { path: PathBuf, message: String },
    #[error("scene {} has version {version}, and only version 1 is supported", path.display())]
    UnsupportedVersion { path: PathBuf, version: u32 },
    #[error("scene {} names {count} models, more than 256", path.display())]
    TooManyModels { path: PathBuf, count: usize },
    #[error("scene folder {} is missing", path.display())]
    MissingFolder { path: PathBuf, source: io::Error },
    #[error("scene {} names model \"{model}\": {rule}", path.display())]
    ModelPath { path: PathBuf, model: String, rule: PathRule },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SceneFile {
    pub name: String,
    pub path: PathBuf,
    pub folder: PathBuf,
    pub models: Vec<PathBuf>,
    pub light: Option<SceneLight>,
    pub ev100: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneLight {
    pub illuminance: f32,
    pub direction: [f32; 3],
    pub color: [f32; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScene {
    version: u32,
    models: Vec<String>,
    light: Option<SceneLight>,
    ev100: Option<f32>,
}

pub fn read_scene(path: &Path) -> Result<SceneFile, SceneError> {
    let path = fs::canonicalize(path)
        .map_err(|source| SceneError::Io { path: path.to_owned(), source })?;
    let Some(name) = scene_name(&path) else {
        return Err(SceneError::NotAScene { path });
    };
    let name = name.to_owned();
    let bytes = read_limited(&path)?;
    let raw = match serde_json::from_slice::<RawScene>(&bytes) {
        Ok(raw) => raw,
        Err(error) => return Err(SceneError::Json { path, message: error.to_string() }),
    };
    if raw.version != SCENE_FORMAT_VERSION {
        return Err(SceneError::UnsupportedVersion { path, version: raw.version });
    }
    if raw.models.len() > MAX_MODELS {
        return Err(SceneError::TooManyModels { path, count: raw.models.len() });
    }
    let folder = scene_folder(&path, &name)?;
    let mut models = Vec::with_capacity(raw.models.len());
    for model in raw.models {
        match check_relative(&model) {
            Ok(relative) => models.push(folder.join(relative)),
            Err(rule) => return Err(SceneError::ModelPath { path, model, rule }),
        }
    }
    Ok(SceneFile { name, path, folder, models, light: raw.light, ev100: raw.ev100 })
}

fn scene_name(path: &Path) -> Option<&str> {
    if path.extension() != Some(OsStr::new(SCENE_EXTENSION)) {
        return None;
    }
    path.file_stem()?.to_str()
}

fn read_limited(path: &Path) -> Result<Vec<u8>, SceneError> {
    let io_error = |source| SceneError::Io { path: path.to_owned(), source };
    let file = File::open(path).map_err(io_error)?;
    let mut bytes = Vec::new();
    file.take(MAX_SCENE_BYTES + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 > MAX_SCENE_BYTES {
        return Err(SceneError::TooLarge { path: path.to_owned() });
    }
    Ok(bytes)
}

fn scene_folder(path: &Path, name: &str) -> Result<PathBuf, SceneError> {
    let Some(parent) = path.parent() else {
        return Err(SceneError::NotAScene { path: path.to_owned() });
    };
    let folder = parent.join(name);
    let missing = |source| SceneError::MissingFolder { path: folder.clone(), source };
    let canonical = fs::canonicalize(&folder).map_err(missing)?;
    if !canonical.is_dir() {
        return Err(missing(io::Error::from(io::ErrorKind::NotADirectory)));
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    const FULL_SCENE: &str = r#"{
        "version": 1,
        "models": ["sponza.gltf", "sponza_curtains.gltf"],
        "light": { "illuminance": 100000, "direction": [0.3, -1.0, 0.2], "color": [1, 1, 1] },
        "ev100": 14
    }"#;

    type ErrorCheck = fn(&SceneError) -> bool;

    fn write_scene(dir: &Path, stem: &str, contents: &[u8]) -> PathBuf {
        fs::create_dir_all(dir.join(stem)).expect("creating the scene folder failed");
        let path = dir.join(format!("{stem}.scene"));
        fs::write(&path, contents).expect("writing the scene failed");
        path
    }

    #[test]
    fn read_scene_reads_full_scene() {
        let dir = TempDir::new();
        let path = write_scene(&dir.0, "sponza", FULL_SCENE.as_bytes());
        let folder = fs::canonicalize(dir.0.join("sponza")).expect("canonicalizing failed");
        let expected = SceneFile {
            name: "sponza".to_owned(),
            path: fs::canonicalize(&path).expect("canonicalizing failed"),
            models: vec![folder.join("sponza.gltf"), folder.join("sponza_curtains.gltf")],
            folder,
            light: Some(SceneLight {
                illuminance: 100_000.0,
                direction: [0.3, -1.0, 0.2],
                color: [1.0, 1.0, 1.0],
            }),
            ev100: Some(14.0),
        };
        assert_eq!(read_scene(&path).expect("reading the scene failed"), expected);
    }

    #[test]
    fn read_scene_reads_minimal_scene() {
        let dir = TempDir::new();
        let path = write_scene(&dir.0, "empty", br#"{"version": 1, "models": []}"#);
        let scene = read_scene(&path).expect("reading the scene failed");
        assert_eq!(scene.models, Vec::<PathBuf>::new());
        assert_eq!(scene.light, None);
        assert_eq!(scene.ev100, None);
    }

    #[test]
    fn read_scene_rejects_bad_files() {
        let too_many: Vec<String> =
            (0..=MAX_MODELS).map(|index| format!("m{index}.gltf")).collect();
        let too_many = format!(r#"{{"version": 1, "models": {too_many:?}}}"#);
        let cases: [(&str, ErrorCheck); 7] = [
            ("not json", |error| matches!(error, SceneError::Json { .. })),
            (r#"{"version": 1, "models": [], "extra": 1}"#, |error| {
                matches!(error, SceneError::Json { .. })
            }),
            (
                r#"{"version": 1, "models": [], "light": {"illuminance": 1, "direction": [0, -1, 0], "color": [1, 1, 1], "extra": 1}}"#,
                |error| matches!(error, SceneError::Json { .. }),
            ),
            (
                r#"{"version": 1, "models": [], "light": {"illuminance": 1, "direction": [0, -1, 0]}}"#,
                |error| matches!(error, SceneError::Json { .. }),
            ),
            (r#"{"version": 2, "models": []}"#, |error| {
                matches!(error, SceneError::UnsupportedVersion { version: 2, .. })
            }),
            (&too_many, |error| matches!(error, SceneError::TooManyModels { count: 257, .. })),
            (r#"{"version": 1, "models": ["../x.gltf"]}"#, |error| {
                matches!(error, SceneError::ModelPath { rule: PathRule::Parent, .. })
            }),
        ];
        let dir = TempDir::new();
        for (index, (contents, expected)) in cases.into_iter().enumerate() {
            let path = write_scene(&dir.0, &format!("case{index}"), contents.as_bytes());
            let error = read_scene(&path).expect_err("a bad scene was accepted");
            assert!(expected(&error), "case {index}: {error:?}");
        }
    }

    #[test]
    fn read_scene_rejects_large_file() {
        let dir = TempDir::new();
        let contents = vec![b' '; (MAX_SCENE_BYTES + 1) as usize];
        let path = write_scene(&dir.0, "large", &contents);
        assert!(matches!(read_scene(&path), Err(SceneError::TooLarge { .. })));
    }

    #[test]
    fn read_scene_rejects_missing_folder() {
        let dir = TempDir::new();
        let path = dir.0.join("lonely.scene");
        fs::write(&path, FULL_SCENE).expect("writing the scene failed");
        assert!(matches!(read_scene(&path), Err(SceneError::MissingFolder { .. })));
    }

    #[test]
    fn read_scene_rejects_other_extensions() {
        let dir = TempDir::new();
        let path = write_scene(&dir.0, "a", FULL_SCENE.as_bytes());
        let json = dir.0.join("a.json");
        fs::rename(&path, &json).expect("renaming the scene failed");
        assert!(matches!(read_scene(&json), Err(SceneError::NotAScene { .. })));
    }
}
