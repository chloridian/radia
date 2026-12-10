use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};
use serde_saphyr::SerializeError;
use thiserror::Error;
use tracing::{debug, warn};

use super::{AssetId, ImportSettings};
use crate::yaml::{self, YamlError, YamlLimits};

const META_SUFFIX: &str = ".meta";
const MAX_META_BYTES: u64 = 16 << 10;
const MAX_META_DEPTH: usize = 4;
const TEMP_MARKER: &str = ".tmp-";

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub(super) enum MetaError {
    #[error("couldn't read {}: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{} is damaged: {source}", path.display())]
    Damaged { path: PathBuf, source: YamlError },
    #[error("couldn't write {}: {source}", path.display())]
    Write { path: PathBuf, source: io::Error },
    #[error("couldn't format {}: {source}", path.display())]
    Format { path: PathBuf, source: SerializeError },
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub(super) struct MetaFile {
    pub(super) id: AssetId,
    #[serde(default)]
    pub(super) import: ImportSettings,
}

pub(super) fn meta_path(asset: &Path) -> PathBuf {
    let mut name = OsString::from(asset.as_os_str());
    name.push(META_SUFFIX);
    PathBuf::from(name)
}

pub(super) fn read(meta: &Path) -> Result<Option<MetaFile>, MetaError> {
    match yaml::read_yaml(meta, YamlLimits::small(MAX_META_BYTES, MAX_META_DEPTH)) {
        Ok(file) => Ok(Some(file)),
        Err(YamlError::Io(source)) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(YamlError::Io(source)) => Err(MetaError::Read { path: meta.to_owned(), source }),
        Err(source) => Err(MetaError::Damaged { path: meta.to_owned(), source }),
    }
}

pub(super) fn create(meta: &Path) -> Result<MetaFile, MetaError> {
    let file = MetaFile { id: AssetId::generate(), import: ImportSettings::default() };
    let text = serde_saphyr::to_string(&file)
        .map_err(|source| MetaError::Format { path: meta.to_owned(), source })?;
    let temp = temp_path(meta);
    let linked = write_temp(&temp, text.as_bytes()).and_then(|()| fs::hard_link(&temp, meta));
    if let Err(error) = fs::remove_file(&temp)
        && error.kind() != io::ErrorKind::NotFound
    {
        warn!(path = %temp.display(), %error, "couldn't remove a temporary .meta file");
    }
    match linked {
        Ok(()) => {
            debug!(path = %meta.display(), id = %file.id, "created a .meta file");
            Ok(file)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            debug!(path = %meta.display(), "another process created the .meta file first");
            read(meta)?.ok_or_else(|| MetaError::Read {
                path: meta.to_owned(),
                source: io::Error::from(io::ErrorKind::NotFound),
            })
        }
        Err(source) => Err(MetaError::Write { path: meta.to_owned(), source }),
    }
}

fn temp_path(meta: &Path) -> PathBuf {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let mut name = OsString::from(meta.as_os_str());
    name.push(format!("{TEMP_MARKER}{}-{id}", process::id()));
    PathBuf::from(name)
}

fn write_temp(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;
    use crate::test_dir::TempDir;

    const KNOWN_ID: &str = "2a7c9e41-8b3d-4f6a-a1c5-d4e7f9b0c2a8";

    fn names(dir: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .expect("listing the temp dir failed")
            .map(|entry| entry.expect("reading a dir entry failed").file_name())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn meta_path_appends_suffix_to_the_full_name() {
        assert_eq!(meta_path(Path::new("a/b.gltf")), Path::new("a/b.gltf.meta"));
    }

    #[test]
    fn create_writes_a_readable_file_and_leaves_no_temporary() {
        let dir = TempDir::new();
        let meta = dir.0.join("a.gltf.meta");
        let created = create(&meta).expect("creating failed");
        assert_eq!(read(&meta).expect("reading failed"), Some(created));
        assert_eq!(names(&dir.0), [OsString::from("a.gltf.meta")]);
    }

    #[test]
    fn create_writes_the_id_and_empty_import_settings() {
        let dir = TempDir::new();
        let meta = dir.0.join("a.gltf.meta");
        let created = create(&meta).expect("creating failed");
        let expected = format!(
            "Id: {}
Import: {{}}
",
            created.id
        );
        assert_eq!(fs::read_to_string(&meta).expect("reading failed"), expected);
    }

    #[test]
    fn create_keeps_the_file_that_won_the_race() {
        let dir = TempDir::new();
        let meta = dir.0.join("a.gltf.meta");
        let text = format!("Id: {KNOWN_ID}\n");
        fs::write(&meta, &text).expect("writing the winner failed");
        let file = create(&meta).expect("creating failed");
        assert_eq!(file.id.to_string(), KNOWN_ID);
        assert_eq!(fs::read_to_string(&meta).expect("reading failed"), text);
        assert_eq!(names(&dir.0), [OsString::from("a.gltf.meta")]);
    }

    #[test]
    fn read_returns_none_for_a_missing_file() {
        let dir = TempDir::new();
        assert_eq!(read(&dir.0.join("a.gltf.meta")).expect("reading failed"), None);
    }

    #[test]
    fn read_accepts_an_id_without_import_settings() {
        let dir = TempDir::new();
        let meta = dir.0.join("a.gltf.meta");
        fs::write(&meta, format!("Id: {KNOWN_ID}\n")).expect("writing failed");
        let file = read(&meta).expect("reading failed").expect("the file was missing");
        assert_eq!(file.id.to_string(), KNOWN_ID);
        assert_eq!(file.import, ImportSettings::default());
    }

    #[test]
    fn read_rejects_damaged_files() {
        let oversized = " ".repeat(MAX_META_BYTES as usize + 1);
        let cases: [(&str, &str); 7] = [
            ("not a meta file", "malformed"),
            ("Id: [", "broken yaml"),
            ("Import: {}\n", "missing id"),
            ("Id: not-a-uuid\n", "bad id"),
            (&format!("Id: {KNOWN_ID}\nExtra: 1\n"), "unknown field"),
            (&format!("Id: {KNOWN_ID}\nImport:\n  Extra: 1\n"), "unknown import field"),
            (&oversized, "oversized"),
        ];
        for (contents, name) in cases {
            let dir = TempDir::new();
            let meta = dir.0.join("a.gltf.meta");
            fs::write(&meta, contents).expect("writing failed");
            let error = read(&meta).expect_err("a damaged file was accepted");
            assert_matches!(error, MetaError::Damaged { .. }, "{name}: {error:?}");
            assert!(error.to_string().contains("a.gltf.meta"), "{name}: {error}");
        }
    }
}
