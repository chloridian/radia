use std::{
    fs, io,
    path::{Path, PathBuf},
};

use thiserror::Error;
use tracing::warn;

use super::read::scene_name;
use crate::project::Project;

const MAX_LISTED_SCENES: usize = 1024;
const MAX_LIST_DEPTH: usize = 16;

#[derive(Debug, Error)]
pub enum ProjectSceneError {
    #[error("couldn't read project folder {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("scene \"{name}\" isn't in the project")]
    NotFound { name: String },
    #[error(
        "scene name \"{name}\" is used by both {} and {}; open one by its path",
        first.display(),
        second.display()
    )]
    Ambiguous { name: String, first: PathBuf, second: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ProjectScene {
    pub name: String,
    pub path: PathBuf,
}

pub fn list_scenes(project: &Project) -> Result<Vec<ProjectScene>, ProjectSceneError> {
    list_limited(project, MAX_LISTED_SCENES, MAX_LIST_DEPTH)
}

pub fn find_scene(project: &Project, name: &str) -> Result<PathBuf, ProjectSceneError> {
    let mut matches = list_scenes(project)?.into_iter().filter(|scene| scene.name == name);
    let Some(first) = matches.next() else {
        return Err(ProjectSceneError::NotFound { name: name.to_owned() });
    };
    match matches.next() {
        Some(second) => Err(ProjectSceneError::Ambiguous {
            name: name.to_owned(),
            first: first.path,
            second: second.path,
        }),
        None => Ok(first.path),
    }
}

fn list_limited(
    project: &Project,
    limit: usize,
    max_depth: usize,
) -> Result<Vec<ProjectScene>, ProjectSceneError> {
    let mut scenes = Vec::new();
    collect(project.root(), 0, limit, max_depth, &mut scenes)?;
    scenes.sort();
    Ok(scenes)
}

fn collect(
    folder: &Path,
    depth: usize,
    limit: usize,
    max_depth: usize,
    scenes: &mut Vec<ProjectScene>,
) -> Result<(), ProjectSceneError> {
    let io_error = |source| ProjectSceneError::Io { path: folder.to_owned(), source };
    let mut entries = Vec::new();
    for entry in fs::read_dir(folder).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let file_type = entry.file_type().map_err(io_error)?;
        entries.push((entry.path(), file_type));
    }
    entries.sort_by(|(left, _), (right, _)| left.file_name().cmp(&right.file_name()));
    for (path, file_type) in entries {
        if scenes.len() >= limit {
            return Ok(());
        }
        if file_type.is_dir() {
            if depth < max_depth
                && let Err(error) = collect(&path, depth + 1, limit, max_depth, scenes)
            {
                warn!(%error, "couldn't list the scenes in a folder");
            }
        } else if file_type.is_file()
            && let Some(name) = scene_name(&path)
        {
            scenes.push(ProjectScene { name: name.to_owned(), path });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::*;
    use crate::test_dir::TempDir;

    fn touch(dir: &TempDir, relative: &str) -> PathBuf {
        let path = dir.0.join(relative);
        fs::create_dir_all(path.parent().expect("the file has a folder"))
            .expect("creating the folder failed");
        fs::write(&path, "").expect("writing the file failed");
        path
    }

    fn scene(name: &str, path: PathBuf) -> ProjectScene {
        ProjectScene { name: name.to_owned(), path }
    }

    #[test]
    fn list_scenes_finds_scenes_in_nested_folders_sorted_by_name() {
        let dir = TempDir::new();
        let b = touch(&dir, "scenes/b.scn");
        let a = touch(&dir, "a.scn");
        let c = touch(&dir, "deep/er/c.scn");
        touch(&dir, "notes.txt");
        touch(&dir, "old.txt");
        fs::create_dir(dir.0.join("folder.scn")).expect("creating a folder failed");
        let project = dir.open_project();
        assert_eq!(
            list_scenes(&project).expect("listing failed"),
            [scene("a", a), scene("b", b), scene("c", c)]
        );
    }

    #[test]
    fn list_scenes_stops_at_the_limit_in_a_stable_order() {
        let dir = TempDir::new();
        let first = touch(&dir, "a/one.scn");
        let second = touch(&dir, "a/two.scn");
        touch(&dir, "b/three.scn");
        let project = dir.open_project();
        let listed = list_limited(&project, 2, MAX_LIST_DEPTH).expect("listing failed");
        assert_eq!(listed, [scene("one", first), scene("two", second)]);
    }

    #[test]
    fn list_scenes_skips_folders_past_the_depth_limit() {
        let dir = TempDir::new();
        let shallow = touch(&dir, "a/shallow.scn");
        touch(&dir, "a/b/deep.scn");
        let project = dir.open_project();
        let listed = list_limited(&project, MAX_LISTED_SCENES, 1).expect("listing failed");
        assert_eq!(listed, [scene("shallow", shallow)]);
    }

    #[test]
    fn find_scene_returns_the_path_of_a_unique_name() {
        let dir = TempDir::new();
        let path = touch(&dir, "scenes/hall.scn");
        let project = dir.open_project();
        assert_eq!(find_scene(&project, "hall").expect("finding failed"), path);
    }

    #[test]
    fn find_scene_reports_missing_and_ambiguous_names() {
        let dir = TempDir::new();
        touch(&dir, "a/hall.scn");
        touch(&dir, "b/hall.scn");
        let project = dir.open_project();
        assert_matches!(find_scene(&project, "hall"), Err(ProjectSceneError::Ambiguous { .. }));
        assert_matches!(find_scene(&project, "nope"), Err(ProjectSceneError::NotFound { .. }));
        assert_matches!(find_scene(&project, "../hall"), Err(ProjectSceneError::NotFound { .. }));
    }
}
