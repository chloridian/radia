mod compiled;
mod listing;
mod recent;

use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read},
    path::{self, Path, PathBuf},
};

pub use compiled::{
    CompiledMap, CompiledMapError, CompiledView, CompiledWorld, CompiledWorldNode,
    MAP_COMPILER_VERSION, NodeMaterial, NodeObject, NodeTexture, WorldNodeRef,
};
pub use listing::{ProjectMap, ProjectMapError, find_map, list_maps};
pub use recent::{MAX_RECENT_MAPS, RecentMap, RecentMaps};
use serde::Deserialize;
use thiserror::Error;

use crate::{
    paths::{self, PathRule, check_relative},
    project::Project,
};

const MAP_EXTENSION: &str = "map";
const MAP_FORMAT_VERSION: u32 = 1;
const MAX_MODELS: usize = 256;
const MAX_MAP_BYTES: u64 = 1 << 20;
const MAX_START_DISTANCE: f64 = 10_000.0;
const DEFAULT_ENVIRONMENT_INTENSITY: f32 = 1.0;
const MAX_ENVIRONMENT_INTENSITY: f32 = 100_000.0;
const MAX_ENVIRONMENT_ROTATION_DEGREES: f32 = 360.0;

#[derive(Debug, Error)]
pub enum MapError {
    #[error("couldn't read map {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{} isn't a .map file with a UTF-8 name", path.display())]
    NotAMap { path: PathBuf },
    #[error("map {} is larger than 1 MiB", path.display())]
    TooLarge { path: PathBuf },
    #[error("map {} isn't valid: {message}", path.display())]
    Json { path: PathBuf, message: String },
    #[error("map {} has version {version}, and only version 1 is supported", path.display())]
    UnsupportedVersion { path: PathBuf, version: u32 },
    #[error("map {} names {count} models, more than 256", path.display())]
    TooManyModels { path: PathBuf, count: usize },
    #[error("map folder {} is missing", path.display())]
    MissingFolder { path: PathBuf, source: io::Error },
    #[error("{} is outside the open project", path.display())]
    OutsideProject { path: PathBuf },
    #[error("map {} names model \"{model}\": {rule}", path.display())]
    ModelPath { path: PathBuf, model: String, rule: PathRule },
    #[error("map {} has a bad start view: {problem}", path.display())]
    BadStart { path: PathBuf, problem: &'static str },
    #[error("map {} names environment \"{environment}\": {rule}", path.display())]
    EnvironmentPath { path: PathBuf, environment: String, rule: PathRule },
    #[error("map {} has a bad environment: {problem}", path.display())]
    BadEnvironment { path: PathBuf, problem: &'static str },
}

#[derive(Clone, Debug, PartialEq)]
pub struct MapFile {
    pub name: String,
    pub path: PathBuf,
    pub root: PathBuf,
    pub models: Vec<PathBuf>,
    pub light: Option<MapLight>,
    pub start: Option<MapStart>,
    pub environment: Option<MapEnvironment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MapEnvironment {
    pub path: PathBuf,
    pub intensity: f32,
    pub rotation_degrees: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapLight {
    pub illuminance: f32,
    pub direction: [f32; 3],
    pub color: [f32; 3],
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapStart {
    pub position: [f32; 3],
    pub look_at: [f32; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMapEnvironment {
    path: String,
    #[serde(default = "default_environment_intensity")]
    intensity: f32,
    #[serde(default)]
    rotation_degrees: f32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMap {
    version: u32,
    models: Vec<String>,
    light: Option<MapLight>,
    start: Option<MapStart>,
    environment: Option<RawMapEnvironment>,
}

fn default_environment_intensity() -> f32 {
    DEFAULT_ENVIRONMENT_INTENSITY
}

pub fn read_map(path: &Path, project: &Project) -> Result<MapFile, MapError> {
    let io_error = |source| MapError::Io { path: path.to_owned(), source };
    let shown = path::absolute(path).map_err(io_error)?;
    let path = paths::canonical(path).map_err(io_error)?;
    let Some(name) = map_name(&path) else {
        return Err(MapError::NotAMap { path });
    };
    let name = name.to_owned();
    if !path.starts_with(project.root()) {
        return Err(MapError::OutsideProject { path });
    }
    let bytes = read_limited(&path)?;
    let raw = match serde_json::from_slice::<RawMap>(&bytes) {
        Ok(raw) => raw,
        Err(error) => return Err(MapError::Json { path, message: error.to_string() }),
    };
    if raw.version != MAP_FORMAT_VERSION {
        return Err(MapError::UnsupportedVersion { path, version: raw.version });
    }
    if raw.models.len() > MAX_MODELS {
        return Err(MapError::TooManyModels { path, count: raw.models.len() });
    }
    if let Some(start) = raw.start
        && let Err(problem) = validate_start(start)
    {
        return Err(MapError::BadStart { path, problem });
    }
    let folder = map_folder(&path, &name, project.root())?;
    let mut models = Vec::with_capacity(raw.models.len());
    for model in raw.models {
        match check_relative(&model) {
            Ok(relative) => models.push(folder.join(relative)),
            Err(rule) => return Err(MapError::ModelPath { path, model, rule }),
        }
    }
    let environment = match raw.environment {
        Some(raw_env) => {
            if let Err(problem) = validate_environment(&raw_env) {
                return Err(MapError::BadEnvironment { path, problem });
            }
            let relative = match check_relative(&raw_env.path) {
                Ok(relative) => relative,
                Err(rule) => {
                    return Err(MapError::EnvironmentPath {
                        path,
                        environment: raw_env.path,
                        rule,
                    });
                }
            };
            Some(MapEnvironment {
                path: folder.join(relative),
                intensity: raw_env.intensity,
                rotation_degrees: raw_env.rotation_degrees,
            })
        }
        None => None,
    };
    Ok(MapFile {
        name,
        path: shown,
        root: project.root().to_owned(),
        models,
        light: raw.light,
        start: raw.start,
        environment,
    })
}

fn validate_environment(environment: &RawMapEnvironment) -> Result<(), &'static str> {
    if !environment.intensity.is_finite()
        || !(0.0..=MAX_ENVIRONMENT_INTENSITY).contains(&environment.intensity)
    {
        return Err("environment intensity must be finite and between 0 and 100000");
    }
    if !environment.rotation_degrees.is_finite()
        || !(0.0..=MAX_ENVIRONMENT_ROTATION_DEGREES).contains(&environment.rotation_degrees)
    {
        return Err("environment rotation_degrees must be finite and between 0 and 360");
    }
    Ok(())
}

fn validate_start(start: MapStart) -> Result<(), &'static str> {
    if !start.position.iter().chain(&start.look_at).all(|value| value.is_finite()) {
        return Err("a start value isn't finite");
    }
    let [x, y, z] = start.position.map(f64::from);
    if (x * x + y * y + z * z).sqrt() > MAX_START_DISTANCE {
        return Err("the start position is more than 10 km from the origin");
    }
    if start.position == start.look_at {
        return Err("the start position and look_at are the same");
    }
    Ok(())
}

fn map_name(path: &Path) -> Option<&str> {
    if path.extension() != Some(OsStr::new(MAP_EXTENSION)) {
        return None;
    }
    path.file_stem()?.to_str()
}

fn read_limited(path: &Path) -> Result<Vec<u8>, MapError> {
    let io_error = |source| MapError::Io { path: path.to_owned(), source };
    let file = File::open(path).map_err(io_error)?;
    let mut bytes = Vec::new();
    file.take(MAX_MAP_BYTES + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 > MAX_MAP_BYTES {
        return Err(MapError::TooLarge { path: path.to_owned() });
    }
    Ok(bytes)
}

fn map_folder(path: &Path, name: &str, root: &Path) -> Result<PathBuf, MapError> {
    let Some(parent) = path.parent() else {
        return Err(MapError::NotAMap { path: path.to_owned() });
    };
    let folder = parent.join(name);
    let missing = |source| MapError::MissingFolder { path: folder.clone(), source };
    let canonical = paths::canonical(&folder).map_err(missing)?;
    if !canonical.is_dir() {
        return Err(missing(io::Error::from(io::ErrorKind::NotADirectory)));
    }
    if !canonical.starts_with(root) {
        return Err(MapError::OutsideProject { path: canonical });
    }
    Ok(canonical)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::test_dir::TempDir;

    const FULL_MAP: &str = r#"{
        "version": 1,
        "models": ["sponza.gltf", "sponza_curtains.gltf"],
        "light": { "illuminance": 100000, "direction": [0.3, -1.0, 0.2], "color": [1, 1, 1] },
        "start": { "position": [0, 1.7, 5], "look_at": [0, 1.7, 0] },
        "environment": { "path": "sky.hdr", "intensity": 2.5, "rotation_degrees": 90 }
    }"#;

    type ErrorCheck = fn(&MapError) -> bool;

    fn write_map(dir: &Path, stem: &str, contents: &[u8]) -> PathBuf {
        fs::create_dir_all(dir.join(stem)).expect("creating the map folder failed");
        let path = dir.join(format!("{stem}.map"));
        fs::write(&path, contents).expect("writing the map failed");
        path
    }

    #[test]
    fn read_map_reads_full_map() {
        let dir = TempDir::new();
        let path = write_map(&dir.0, "sponza", FULL_MAP.as_bytes());
        let project = dir.open_project();
        let folder = paths::canonical(&dir.0.join("sponza")).expect("canonicalizing failed");
        let expected = MapFile {
            name: "sponza".to_owned(),
            path: path::absolute(&path).expect("making the path absolute failed"),
            models: vec![folder.join("sponza.gltf"), folder.join("sponza_curtains.gltf")],
            environment: Some(MapEnvironment {
                path: folder.join("sky.hdr"),
                intensity: 2.5,
                rotation_degrees: 90.0,
            }),
            root: project.root().to_owned(),
            light: Some(MapLight {
                illuminance: 100_000.0,
                direction: [0.3, -1.0, 0.2],
                color: [1.0, 1.0, 1.0],
            }),
            start: Some(MapStart { position: [0.0, 1.7, 5.0], look_at: [0.0, 1.7, 0.0] }),
        };
        assert_eq!(read_map(&path, &project).expect("reading the map failed"), expected);
    }

    #[test]
    fn read_map_reads_minimal_map() {
        let dir = TempDir::new();
        let path = write_map(&dir.0, "empty", br#"{"version": 1, "models": []}"#);
        let map = read_map(&path, &dir.open_project()).expect("reading the map failed");
        assert_eq!(map.models, Vec::<PathBuf>::new());
        assert_eq!(map.light, None);
        assert_eq!(map.start, None);
        assert_eq!(map.environment, None);
    }

    #[test]
    fn read_map_defaults_environment_intensity_and_rotation() {
        let dir = TempDir::new();
        let path = write_map(
            &dir.0,
            "studio",
            br#"{"version": 1, "models": [], "environment": {"path": "env/studio.exr"}}"#,
        );
        let map = read_map(&path, &dir.open_project()).expect("reading the map failed");
        let folder = paths::canonical(&dir.0.join("studio")).expect("canonicalizing failed");
        assert_eq!(
            map.environment,
            Some(MapEnvironment {
                path: folder.join("env").join("studio.exr"),
                intensity: 1.0,
                rotation_degrees: 0.0,
            })
        );
    }

    #[test]
    fn read_map_rejects_bad_files() {
        let too_many: Vec<String> =
            (0..=MAX_MODELS).map(|index| format!("m{index}.gltf")).collect();
        let too_many = format!(r#"{{"version": 1, "models": {too_many:?}}}"#);
        let cases: [(&str, ErrorCheck); 13] = [
            ("not json", |error| matches!(error, MapError::Json { .. })),
            (r#"{"version": 1, "models": [], "extra": 1}"#, |error| {
                matches!(error, MapError::Json { .. })
            }),
            (
                r#"{"version": 1, "models": [], "light": {"illuminance": 1, "direction": [0, -1, 0], "color": [1, 1, 1], "extra": 1}}"#,
                |error| matches!(error, MapError::Json { .. }),
            ),
            (
                r#"{"version": 1, "models": [], "light": {"illuminance": 1, "direction": [0, -1, 0]}}"#,
                |error| matches!(error, MapError::Json { .. }),
            ),
            (r#"{"version": 2, "models": []}"#, |error| {
                matches!(error, MapError::UnsupportedVersion { version: 2, .. })
            }),
            (&too_many, |error| matches!(error, MapError::TooManyModels { count: 257, .. })),
            (r#"{"version": 1, "models": ["../x.gltf"]}"#, |error| {
                matches!(error, MapError::ModelPath { rule: PathRule::Parent, .. })
            }),
            (
                r#"{"version": 1, "models": [], "start": {"position": [1e40, 0, 0], "look_at": [0, 0, 0]}}"#,
                |error| matches!(error, MapError::BadStart { .. }),
            ),
            (
                r#"{"version": 1, "models": [], "start": {"position": [10001, 0, 0], "look_at": [0, 0, 0]}}"#,
                |error| matches!(error, MapError::BadStart { .. }),
            ),
            (
                r#"{"version": 1, "models": [], "start": {"position": [1, 2, 3], "look_at": [1, 2, 3]}}"#,
                |error| matches!(error, MapError::BadStart { .. }),
            ),
            (r#"{"version": 1, "models": [], "environment": {"path": "../sky.hdr"}}"#, |error| {
                matches!(error, MapError::EnvironmentPath { rule: PathRule::Parent, .. })
            }),
            (
                r#"{"version": 1, "models": [], "environment": {"path": "sky.hdr", "intensity": -1}}"#,
                |error| matches!(error, MapError::BadEnvironment { .. }),
            ),
            (
                r#"{"version": 1, "models": [], "environment": {"path": "sky.hdr", "rotation_degrees": 400}}"#,
                |error| matches!(error, MapError::BadEnvironment { .. }),
            ),
        ];
        let dir = TempDir::new();
        let project = dir.open_project();
        for (index, (contents, expected)) in cases.into_iter().enumerate() {
            let path = write_map(&dir.0, &format!("case{index}"), contents.as_bytes());
            let error = read_map(&path, &project).expect_err("a bad map was accepted");
            assert!(expected(&error), "case {index}: {error:?}");
        }
    }

    #[test]
    fn read_map_rejects_large_file() {
        let dir = TempDir::new();
        let contents = vec![b' '; (MAX_MAP_BYTES + 1) as usize];
        let path = write_map(&dir.0, "large", &contents);
        assert!(matches!(read_map(&path, &dir.open_project()), Err(MapError::TooLarge { .. })));
    }

    #[test]
    fn read_map_rejects_missing_folder() {
        let dir = TempDir::new();
        let path = dir.0.join("lonely.map");
        fs::write(&path, FULL_MAP).expect("writing the map failed");
        assert!(matches!(
            read_map(&path, &dir.open_project()),
            Err(MapError::MissingFolder { .. })
        ));
    }

    #[test]
    fn read_map_rejects_other_extensions() {
        let dir = TempDir::new();
        let path = write_map(&dir.0, "a", FULL_MAP.as_bytes());
        let json = dir.0.join("a.json");
        fs::rename(&path, &json).expect("renaming the map failed");
        assert!(matches!(read_map(&json, &dir.open_project()), Err(MapError::NotAMap { .. })));
    }

    #[test]
    fn read_map_rejects_map_outside_project() {
        let outside = TempDir::new();
        let path = write_map(&outside.0, "far", br#"{"version": 1, "models": []}"#);
        let inside = TempDir::new();
        assert!(matches!(
            read_map(&path, &inside.open_project()),
            Err(MapError::OutsideProject { .. })
        ));
    }
}
