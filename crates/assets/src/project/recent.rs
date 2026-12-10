use std::{
    fs, io,
    path::{Path, PathBuf},
};

use tracing::warn;

use super::read_bounded;
use crate::cache::{self, CacheError};

const MAX_RECENT_PROJECTS: usize = 10;
const MAX_RECENT_BYTES: u64 = 64 << 10;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecentProjects {
    roots: Vec<PathBuf>,
}

impl RecentProjects {
    pub fn load(path: &Path) -> Self {
        let bytes = match read_bounded(path, MAX_RECENT_BYTES) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Self::default(),
            Err(error) => {
                warn!(path = %path.display(), %error, "couldn't read recent projects");
                return Self::default();
            }
        };
        let parsed: Vec<PathBuf> = match serde_json::from_slice(&bytes) {
            Ok(parsed) => parsed,
            Err(error) => {
                warn!(path = %path.display(), %error, "couldn't parse recent projects");
                return Self::default();
            }
        };
        if parsed.iter().any(|root| root.as_os_str().is_empty()) {
            warn!(path = %path.display(), "recent projects file contained an empty path");
            return Self::default();
        }
        let mut recent = Self::default();
        for root in parsed.into_iter().rev() {
            recent.record(root);
        }
        recent
    }

    pub fn record(&mut self, root: PathBuf) {
        self.roots.retain(|existing| *existing != root);
        self.roots.insert(0, root);
        self.roots.truncate(MAX_RECENT_PROJECTS);
    }

    pub fn save(&self, path: &Path) -> Result<(), CacheError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)
                .map_err(|source| CacheError::Io { path: parent.to_owned(), source })?;
        }
        let bytes = serde_json::to_vec(&self.roots)
            .map_err(|error| CacheError::Io { path: path.to_owned(), source: error.into() })?;
        cache::write_atomic(path, &[&bytes])
    }

    pub fn most_recent(&self) -> Option<&Path> {
        self.roots.first().map(PathBuf::as_path)
    }

    #[must_use]
    pub fn entries(&self) -> &[PathBuf] {
        &self.roots
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::test_dir::TempDir;

    #[test]
    fn recording_moves_project_to_front_and_caps_the_list() {
        let mut recent = RecentProjects::default();
        for index in 0..12 {
            recent.record(PathBuf::from(format!("/projects/p{index}")));
        }
        assert_eq!(recent.roots.len(), MAX_RECENT_PROJECTS);
        assert_eq!(recent.most_recent(), Some(Path::new("/projects/p11")));
        assert_eq!(recent.roots[MAX_RECENT_PROJECTS - 1], Path::new("/projects/p2"));

        recent.record(PathBuf::from("/projects/p5"));
        assert_eq!(recent.roots.len(), MAX_RECENT_PROJECTS);
        assert_eq!(recent.most_recent(), Some(Path::new("/projects/p5")));
        assert_eq!(
            recent.roots.iter().filter(|root| *root == Path::new("/projects/p5")).count(),
            1
        );
    }

    #[test]
    fn recent_projects_round_trip_through_disk() {
        let dir = TempDir::new();
        let path = dir.0.join("nested").join("recent_projects.json");
        let mut recent = RecentProjects::default();
        recent.record(PathBuf::from("/projects/first"));
        recent.record(PathBuf::from("/projects/second"));
        recent.save(&path).expect("saving recent projects failed");

        let names: Vec<OsString> = fs::read_dir(dir.0.join("nested"))
            .expect("reading nested dir failed")
            .map(|entry| entry.expect("reading dir entry failed").file_name())
            .collect();
        assert_eq!(names, [OsString::from("recent_projects.json")]);
        assert_eq!(RecentProjects::load(&path), recent);
    }

    #[test]
    fn corrupt_or_missing_recent_projects_start_empty() {
        let dir = TempDir::new();
        assert_eq!(RecentProjects::load(&dir.0.join("missing.json")).most_recent(), None);

        let oversized = " ".repeat(MAX_RECENT_BYTES as usize + 1);
        let cases = [("invalid", "not json"), ("oversized", &oversized), ("empty", r#"[""]"#)];
        for (name, contents) in cases {
            let path = dir.0.join(format!("{name}.json"));
            fs::write(&path, contents).expect("writing the file failed");
            assert_eq!(RecentProjects::load(&path).most_recent(), None, "{name}");
        }
    }
}
