use std::{collections::BinaryHeap, fs, io, path::PathBuf};

use thiserror::Error;

use super::{MAP_EXTENSION, map_name};
use crate::project::Project;

const MAX_LISTED_MAPS: usize = 1024;

#[derive(Debug, Error)]
pub enum ProjectMapError {
    #[error("couldn't read project folder {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("\"{name}\" isn't a valid map name")]
    BadName { name: String },
    #[error("map \"{name}\" isn't in the project")]
    NotFound { name: String },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProjectMap {
    pub name: String,
    pub path: PathBuf,
}

pub fn list_maps(project: &Project) -> Result<Vec<ProjectMap>, ProjectMapError> {
    list_limited(project, MAX_LISTED_MAPS)
}

pub fn find_map(project: &Project, name: &str) -> Result<PathBuf, ProjectMapError> {
    if !is_valid_name(name) {
        return Err(ProjectMapError::BadName { name: name.to_owned() });
    }
    let path = project.root().join(format!("{name}.{MAP_EXTENSION}"));
    if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        Ok(path)
    } else {
        Err(ProjectMapError::NotFound { name: name.to_owned() })
    }
}

fn list_limited(project: &Project, limit: usize) -> Result<Vec<ProjectMap>, ProjectMapError> {
    let io_error = |source| ProjectMapError::Io { path: project.root().to_owned(), source };
    let mut maps = BinaryHeap::new();
    for entry in fs::read_dir(project.root()).map_err(io_error)? {
        let path = entry.map_err(io_error)?.path();
        let Some(name) = map_name(&path) else {
            continue;
        };
        if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            maps.push(ProjectMap { name: name.to_owned(), path });
            if maps.len() > limit {
                maps.pop();
            }
        }
    }
    Ok(maps.into_sorted_vec())
}

fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':', '\0'])
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::test_dir::TempDir;

    fn touch(path: &Path) {
        fs::write(path, "{}").expect("writing the file failed");
    }

    fn project_with(dir: &TempDir, names: &[&str]) -> Project {
        for name in names {
            touch(&dir.0.join(format!("{name}.map")));
        }
        dir.open_project()
    }

    fn map(project: &Project, name: &str) -> ProjectMap {
        ProjectMap { name: name.to_owned(), path: project.root().join(format!("{name}.map")) }
    }

    #[test]
    fn list_maps_returns_top_level_maps_sorted() {
        let dir = TempDir::new();
        touch(&dir.0.join("notes.txt"));
        fs::create_dir(dir.0.join("c.map")).expect("creating a folder failed");
        fs::create_dir(dir.0.join("sub")).expect("creating a folder failed");
        touch(&dir.0.join("sub").join("d.map"));
        let project = project_with(&dir, &["b", "a"]);
        let listed = list_maps(&project).expect("listing failed");
        assert_eq!(listed, [map(&project, "a"), map(&project, "b")]);
    }

    #[test]
    fn list_maps_stops_at_limit() {
        let dir = TempDir::new();
        let project = project_with(&dir, &["c", "a", "b"]);
        let listed = list_limited(&project, 2).expect("listing failed");
        assert_eq!(listed, [map(&project, "a"), map(&project, "b")]);
    }

    #[test]
    fn find_map_returns_map_path() {
        let dir = TempDir::new();
        let project = project_with(&dir, &["a"]);
        assert_eq!(find_map(&project, "a").expect("finding failed"), map(&project, "a").path);
    }

    #[test]
    fn find_map_rejects_bad_names() {
        let dir = TempDir::new();
        let project = project_with(&dir, &[]);
        for name in ["", ".", "..", "a/b", "a\\b", "c:x"] {
            assert!(
                matches!(find_map(&project, name), Err(ProjectMapError::BadName { .. })),
                "{name:?} was accepted"
            );
        }
    }

    #[test]
    fn find_map_reports_missing_map() {
        let dir = TempDir::new();
        let project = project_with(&dir, &[]);
        assert!(matches!(find_map(&project, "nope"), Err(ProjectMapError::NotFound { .. })));
    }
}
