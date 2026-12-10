mod recent;

use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

pub use recent::RecentProjects;
use serde::Deserialize;
use serde_saphyr::{Error as YamlError, MergeKeyPolicy};
use thiserror::Error;

use crate::paths::{self, PathRule, check_relative};

const PROJECT_EXTENSION: &str = "proj";
const MAX_MANIFEST_BYTES: u64 = 64 << 10;
const MAX_TITLE_BYTES: usize = 128;
const MAX_MANIFEST_DEPTH: usize = 4;

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("{} doesn't exist", path.display())]
    Missing { path: PathBuf },
    #[error("couldn't read {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{} isn't a folder or a .proj file", path.display())]
    NotAProject { path: PathBuf },
    #[error("folder {} has no .proj file", folder.display())]
    NoManifest { folder: PathBuf },
    #[error("folder {} has more than one .proj file", folder.display())]
    SeveralManifests { folder: PathBuf },
    #[error("project {} is larger than 64 KiB", path.display())]
    TooLarge { path: PathBuf },
    #[error("project {} isn't valid{}", path.display(), at(*line, *column))]
    Malformed { path: PathBuf, line: u64, column: u64 },
    #[error("project {} has an unknown field{}", path.display(), at(*line, *column))]
    UnknownField { path: PathBuf, line: u64, column: u64 },
    #[error("project {} is missing the field {field}", path.display())]
    MissingField { path: PathBuf, field: &'static str },
    #[error("project {} has a title of {bytes} bytes, and the limit is 128", path.display())]
    TitleTooLong { path: PathBuf, bytes: usize },
    #[error("project {} has a startup scene that is invalid: {rule}", path.display())]
    StartupPath { path: PathBuf, rule: PathRule },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    root: PathBuf,
    title: String,
    startup: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
struct Manifest {
    title: String,
    startup_scene: String,
}

impl Project {
    pub fn open(path: &Path) -> Result<Self, ProjectError> {
        let io_error = |source| ProjectError::Io { path: path.to_owned(), source };
        let resolved = match paths::canonical(path) {
            Ok(resolved) => resolved,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(ProjectError::Missing { path: path.to_owned() });
            }
            Err(error) => return Err(io_error(error)),
        };
        let root = if fs::metadata(&resolved).map_err(io_error)?.is_dir() {
            resolved
        } else if is_manifest_name(&resolved) {
            match resolved.parent() {
                Some(parent) => parent.to_owned(),
                None => return Err(ProjectError::NotAProject { path: resolved }),
            }
        } else {
            return Err(ProjectError::NotAProject { path: resolved });
        };
        let manifest_path = find_manifest(&root)?;
        let bytes = read_bounded(&manifest_path, MAX_MANIFEST_BYTES).map_err(|source| {
            if source.kind() == io::ErrorKind::FileTooLarge {
                ProjectError::TooLarge { path: manifest_path.clone() }
            } else {
                ProjectError::Io { path: manifest_path.clone(), source }
            }
        })?;
        let manifest = parse_manifest(&manifest_path, &bytes)?;
        if manifest.title.len() > MAX_TITLE_BYTES {
            return Err(ProjectError::TitleTooLong {
                path: manifest_path,
                bytes: manifest.title.len(),
            });
        }
        match check_relative(&manifest.startup_scene) {
            Ok(startup) => Ok(Self { root, title: manifest.title, startup }),
            Err(rule) => Err(ProjectError::StartupPath { path: manifest_path, rule }),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn startup(&self) -> &Path {
        &self.startup
    }
}

fn at(line: u64, column: u64) -> String {
    if line == 0 { String::new() } else { format!(" at line {line}, column {column}") }
}

fn is_manifest_name(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case(PROJECT_EXTENSION))
}

fn find_manifest(folder: &Path) -> Result<PathBuf, ProjectError> {
    let io_error = |source| ProjectError::Io { path: folder.to_owned(), source };
    let mut found = None;
    for entry in fs::read_dir(folder).map_err(io_error)? {
        let path = entry.map_err(io_error)?.path();
        if is_manifest_name(&path) && fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            if found.is_some() {
                return Err(ProjectError::SeveralManifests { folder: folder.to_owned() });
            }
            found = Some(path);
        }
    }
    found.ok_or_else(|| ProjectError::NoManifest { folder: folder.to_owned() })
}

fn parse_manifest(path: &Path, bytes: &[u8]) -> Result<Manifest, ProjectError> {
    let options = serde_saphyr::options! {
        budget: serde_saphyr::budget! {
            max_aliases: 0,
            max_anchors: 0,
            max_documents: 1,
            max_merge_keys: 0,
            max_depth: MAX_MANIFEST_DEPTH,
        },
        merge_keys: MergeKeyPolicy::Error,
    };
    serde_saphyr::from_slice_with_options(bytes, options).map_err(|error| {
        let (line, column) = error.location().map_or((0, 0), |at| (at.line(), at.column()));
        let path = path.to_owned();
        match error.without_snippet() {
            YamlError::SerdeUnknownField { .. } => {
                ProjectError::UnknownField { path, line, column }
            }
            YamlError::SerdeMissingField { field, .. } => {
                ProjectError::MissingField { path, field }
            }
            _ => ProjectError::Malformed { path, line, column },
        }
    })
}

fn read_bounded(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::from(io::ErrorKind::FileTooLarge));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, contents).expect("writing the file failed");
        path
    }

    #[test]
    fn open_reads_project_from_folder_and_from_manifest() {
        let dir = TempDir::new();
        let manifest = write(&dir.0, "game.proj", "Title: Game\nStartupScene: scenes/main.map\n");
        let root = paths::canonical(&dir.0).expect("canonicalizing failed");
        let expected = Project {
            root,
            title: "Game".to_owned(),
            startup: PathBuf::from("scenes").join("main.map"),
        };
        assert_eq!(Project::open(&dir.0).expect("opening the folder failed"), expected);
        assert_eq!(Project::open(&manifest).expect("opening the manifest failed"), expected);
    }

    #[test]
    fn open_rejects_missing_path() {
        let dir = TempDir::new();
        let error = Project::open(&dir.0.join("nope")).expect_err("a missing path was opened");
        assert!(matches!(error, ProjectError::Missing { .. }), "{error:?}");
    }

    #[test]
    fn open_rejects_file_that_is_not_a_manifest() {
        let dir = TempDir::new();
        let file = write(&dir.0, "notes.txt", "");
        let error = Project::open(&file).expect_err("a text file was opened");
        assert!(matches!(error, ProjectError::NotAProject { .. }), "{error:?}");
    }

    #[test]
    fn open_rejects_folder_without_manifest() {
        let dir = TempDir::new();
        write(&dir.0, "a.map", "");
        let error = Project::open(&dir.0).expect_err("a folder without a manifest was opened");
        assert!(matches!(error, ProjectError::NoManifest { .. }), "{error:?}");
    }

    #[test]
    fn open_rejects_folder_with_two_manifests() {
        let dir = TempDir::new();
        let contents = "Title: Game\nStartupScene: a.map\n";
        write(&dir.0, "a.proj", contents);
        let second = write(&dir.0, "b.proj", contents);
        for path in [&dir.0, &second] {
            let error = Project::open(path).expect_err("a folder with two manifests was opened");
            assert!(matches!(error, ProjectError::SeveralManifests { .. }), "{error:?}");
        }
    }

    #[test]
    fn open_rejects_bad_manifests() {
        let long_title =
            format!("Title: {}\nStartupScene: a.map\n", "t".repeat(MAX_TITLE_BYTES + 1));
        let oversized = " ".repeat(MAX_MANIFEST_BYTES as usize + 1);
        type Check = fn(&ProjectError) -> bool;
        let cases: [(&str, &str, Check); 12] = [
            (
                "Title: [Game\nStartupScene: a.map\n",
                "malformed",
                |error| matches!(error, ProjectError::Malformed { line, .. } if *line > 0),
            ),
            ("Title: Game\n", "missing field", |error| {
                matches!(error, ProjectError::MissingField { field: "StartupScene", .. })
            }),
            ("Title: Game\nStartupScene: a.map\n<<: {}\n", "merge key", |error| {
                matches!(error, ProjectError::Malformed { .. } | ProjectError::UnknownField { .. })
            }),
            ("Title: Game\nStartupScene: a.map\nExtra: 1\n", "unknown field", |error| {
                matches!(error, ProjectError::UnknownField { line: 3, .. })
            }),
            ("Title: &a Game\nStartupScene: a.map\n", "anchor", |error| {
                matches!(error, ProjectError::Malformed { .. })
            }),
            ("Title: Game\nStartupScene: a.map\n---\nTitle: Two\n", "documents", |error| {
                matches!(error, ProjectError::Malformed { .. })
            }),
            (&long_title, "long title", |error| {
                matches!(error, ProjectError::TitleTooLong { bytes: 129, .. })
            }),
            (&oversized, "oversized", |error| matches!(error, ProjectError::TooLarge { .. })),
            ("Title: Game\nStartupScene: ../a.map\n", "parent", |error| {
                matches!(error, ProjectError::StartupPath { rule: PathRule::Parent, .. })
            }),
            ("Title: Game\nStartupScene: /a.map\n", "absolute", |error| {
                matches!(error, ProjectError::StartupPath { rule: PathRule::Absolute, .. })
            }),
            ("Title: Game\nStartupScene: C:\\a.map\n", "drive", |error| {
                matches!(error, ProjectError::StartupPath { rule: PathRule::Url, .. })
            }),
            ("Title: Game\nStartupScene: ''\n", "empty", |error| {
                matches!(error, ProjectError::StartupPath { rule: PathRule::Empty, .. })
            }),
        ];
        for (contents, name, expected) in cases {
            let dir = TempDir::new();
            write(&dir.0, "game.proj", contents);
            let error = Project::open(&dir.0).expect_err("a bad manifest was opened");
            assert!(expected(&error), "{name}: {error:?}");
        }
    }
}
