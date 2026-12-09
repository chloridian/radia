use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::cache::{self, CacheError};

pub const MAX_RECENT_MAPS: usize = 10;
const MAX_RECENT_BYTES: u64 = 64 << 10;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentMap {
    pub name: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecentMaps {
    entries: Vec<RecentMap>,
}

impl RecentMaps {
    pub fn load(path: &Path) -> Self {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                warn!(path = %path.display(), %error, "couldn't read recent maps");
                return Self::default();
            }
        };
        let mut bytes = Vec::new();
        if let Err(error) = file.take(MAX_RECENT_BYTES + 1).read_to_end(&mut bytes) {
            warn!(path = %path.display(), %error, "couldn't read recent maps");
            return Self::default();
        }
        if bytes.len() as u64 > MAX_RECENT_BYTES {
            warn!(path = %path.display(), "recent maps file is too large");
            return Self::default();
        }
        let parsed: Vec<RecentMap> = match serde_json::from_slice(&bytes) {
            Ok(parsed) => parsed,
            Err(error) => {
                warn!(path = %path.display(), %error, "couldn't parse recent maps");
                return Self::default();
            }
        };
        if parsed.iter().any(|entry| entry.name.is_empty() || entry.path.as_os_str().is_empty()) {
            warn!(path = %path.display(), "recent maps file contained an empty entry");
            return Self::default();
        }
        let mut seen = HashSet::with_capacity(parsed.len().min(MAX_RECENT_MAPS));
        let mut entries = Vec::with_capacity(parsed.len().min(MAX_RECENT_MAPS));
        for entry in parsed {
            if seen.insert(entry.path.clone()) {
                entries.push(entry);
                if entries.len() == MAX_RECENT_MAPS {
                    break;
                }
            }
        }
        Self { entries }
    }

    pub fn entries(&self) -> &[RecentMap] {
        &self.entries
    }

    pub fn record(&mut self, name: String, path: PathBuf) {
        self.entries.retain(|entry| entry.path != path);
        self.entries.insert(0, RecentMap { name, path });
        self.entries.truncate(MAX_RECENT_MAPS);
    }

    pub fn save(&self, path: &Path) -> Result<(), CacheError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|source| CacheError::Io { path: parent.to_owned(), source })?;
        }
        let bytes = serde_json::to_vec(&self.entries)
            .map_err(|error| CacheError::Io { path: path.to_owned(), source: error.into() })?;
        cache::write_atomic(path, &[&bytes])
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::test_dir::TempDir;

    #[test]
    fn recent_maps_deduplicates_and_caps_at_limit() {
        let mut recent = RecentMaps::default();
        for index in 0..12 {
            recent.record(format!("map{index}"), PathBuf::from(format!("/maps/map{index}.map")));
        }
        assert_eq!(recent.entries().len(), MAX_RECENT_MAPS);
        assert_eq!(recent.entries()[0].name, "map11");
        assert_eq!(recent.entries()[MAX_RECENT_MAPS - 1].name, "map2");

        recent.record("map5-renamed".to_owned(), PathBuf::from("/maps/map5.map"));
        assert_eq!(recent.entries().len(), MAX_RECENT_MAPS);
        assert_eq!(recent.entries()[0].name, "map5-renamed");
        assert_eq!(recent.entries()[0].path, PathBuf::from("/maps/map5.map"));
        assert_eq!(
            recent
                .entries()
                .iter()
                .filter(|entry| entry.path == Path::new("/maps/map5.map"))
                .count(),
            1
        );
    }

    #[test]
    fn recent_maps_round_trips_through_disk() {
        let dir = TempDir::new();
        let path = dir.0.join("nested").join("recent_maps.json");
        let mut recent = RecentMaps::default();
        recent.record("first".to_owned(), PathBuf::from("/maps/first.map"));
        recent.record("second".to_owned(), PathBuf::from("/maps/second.map"));
        recent.save(&path).expect("saving recent maps failed");

        let names: Vec<OsString> = fs::read_dir(dir.0.join("nested"))
            .expect("reading nested dir failed")
            .map(|entry| entry.expect("reading dir entry failed").file_name())
            .collect();
        assert_eq!(names, [OsString::from("recent_maps.json")]);

        let loaded = RecentMaps::load(&path);
        assert_eq!(loaded, recent);
    }

    #[test]
    fn recent_maps_corrupt_or_missing_starts_empty() {
        let dir = TempDir::new();
        assert!(RecentMaps::load(&dir.0.join("missing.json")).entries().is_empty());

        let invalid = dir.0.join("invalid.json");
        fs::write(&invalid, "not json").expect("writing invalid json failed");
        assert!(RecentMaps::load(&invalid).entries().is_empty());

        let oversized = dir.0.join("oversized.json");
        fs::write(&oversized, vec![b' '; (MAX_RECENT_BYTES + 1) as usize])
            .expect("writing oversized file failed");
        assert!(RecentMaps::load(&oversized).entries().is_empty());

        let empty_name = dir.0.join("empty_name.json");
        fs::write(&empty_name, r#"[{"name":"","path":"/maps/a.map"}]"#)
            .expect("writing empty name file failed");
        assert!(RecentMaps::load(&empty_name).entries().is_empty());

        let empty_path = dir.0.join("empty_path.json");
        fs::write(&empty_path, r#"[{"name":"a","path":""}]"#)
            .expect("writing empty path file failed");
        assert!(RecentMaps::load(&empty_path).entries().is_empty());
    }
}
