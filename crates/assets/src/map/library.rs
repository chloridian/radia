use std::{
    collections::BinaryHeap,
    fs, io,
    path::{self, Path, PathBuf},
};

use thiserror::Error;

use super::{MAP_EXTENSION, map_name};

const MAX_LISTED_MAPS: usize = 1024;

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("map library {} doesn't exist", path.display())]
    Missing { path: PathBuf },
    #[error("couldn't read map library {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("\"{name}\" isn't a valid map name")]
    BadName { name: String },
    #[error("map \"{name}\" isn't in the library")]
    NotFound { name: String },
}

#[derive(Clone, Debug)]
pub struct Library {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LibraryMap {
    pub name: String,
    pub path: PathBuf,
}

impl Library {
    pub fn open(root: &Path) -> Result<Library, LibraryError> {
        let io_error = |source| LibraryError::Io { path: root.to_owned(), source };
        let absolute = path::absolute(root).map_err(io_error)?;
        match fs::metadata(&absolute) {
            Ok(metadata) if metadata.is_dir() => Ok(Library { root: absolute }),
            Ok(_) => Err(LibraryError::Missing { path: root.to_owned() }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(LibraryError::Missing { path: root.to_owned() })
            }
            Err(source) => Err(io_error(source)),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self) -> Result<Vec<LibraryMap>, LibraryError> {
        self.list_limited(MAX_LISTED_MAPS)
    }

    pub fn find(&self, name: &str) -> Result<PathBuf, LibraryError> {
        if !is_valid_name(name) {
            return Err(LibraryError::BadName { name: name.to_owned() });
        }
        let path = self.root.join(format!("{name}.{MAP_EXTENSION}"));
        if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            Ok(path)
        } else {
            Err(LibraryError::NotFound { name: name.to_owned() })
        }
    }

    fn list_limited(&self, limit: usize) -> Result<Vec<LibraryMap>, LibraryError> {
        let io_error = |source| LibraryError::Io { path: self.root.clone(), source };
        let mut maps = BinaryHeap::new();
        for entry in fs::read_dir(&self.root).map_err(io_error)? {
            let path = entry.map_err(io_error)?.path();
            let Some(name) = map_name(&path) else {
                continue;
            };
            if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
                maps.push(LibraryMap { name: name.to_owned(), path });
                if maps.len() > limit {
                    maps.pop();
                }
            }
        }
        Ok(maps.into_sorted_vec())
    }
}

fn is_valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', ':', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TempDir;

    fn touch(path: &Path) {
        fs::write(path, "{}").expect("writing the file failed");
    }

    fn library_with(dir: &TempDir, names: &[&str]) -> Library {
        for name in names {
            touch(&dir.0.join(format!("{name}.map")));
        }
        Library::open(&dir.0).expect("opening the library failed")
    }

    fn map(library: &Library, name: &str) -> LibraryMap {
        LibraryMap { name: name.to_owned(), path: library.root().join(format!("{name}.map")) }
    }

    #[test]
    fn library_lists_top_level_maps_sorted() {
        let dir = TempDir::new();
        touch(&dir.0.join("notes.txt"));
        fs::create_dir(dir.0.join("c.map")).expect("creating a folder failed");
        fs::create_dir(dir.0.join("sub")).expect("creating a folder failed");
        touch(&dir.0.join("sub").join("d.map"));
        let library = library_with(&dir, &["b", "a"]);
        let listed = library.list().expect("listing failed");
        assert_eq!(listed, [map(&library, "a"), map(&library, "b")]);
    }

    #[test]
    fn library_list_stops_at_limit() {
        let dir = TempDir::new();
        let library = library_with(&dir, &["c", "a", "b"]);
        let listed = library.list_limited(2).expect("listing failed");
        assert_eq!(listed, [map(&library, "a"), map(&library, "b")]);
    }

    #[test]
    fn library_find_returns_map_path() {
        let dir = TempDir::new();
        let library = library_with(&dir, &["a"]);
        assert_eq!(library.find("a").expect("finding failed"), map(&library, "a").path);
    }

    #[test]
    fn library_find_rejects_bad_names() {
        let dir = TempDir::new();
        let library = library_with(&dir, &[]);
        for name in ["", ".", "..", "a/b", "a\\b", "c:x"] {
            assert!(
                matches!(library.find(name), Err(LibraryError::BadName { .. })),
                "{name:?} was accepted"
            );
        }
    }

    #[test]
    fn library_find_reports_missing_map() {
        let dir = TempDir::new();
        let library = library_with(&dir, &[]);
        assert!(matches!(library.find("nope"), Err(LibraryError::NotFound { .. })));
    }

    #[test]
    fn library_open_reports_missing_root() {
        let dir = TempDir::new();
        let missing = dir.0.join("missing");
        assert!(matches!(Library::open(&missing), Err(LibraryError::Missing { .. })));
    }
}
