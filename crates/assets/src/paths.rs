use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use thiserror::Error;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum PathRule {
    #[error("the path is empty")]
    Empty,
    #[error("the path must be relative")]
    Absolute,
    #[error("the path can't contain ..")]
    Parent,
    #[error("the path can't be a URL")]
    Url,
    #[error("the path leads outside its folder")]
    Outside,
}

#[derive(Debug, Error)]
pub(crate) enum ResolveError {
    #[error(transparent)]
    Rule(PathRule),
    #[error(transparent)]
    Io(io::Error),
}

pub(crate) fn check_relative(relative: &str) -> Result<PathBuf, PathRule> {
    if relative.contains(':') {
        return Err(PathRule::Url);
    }
    if relative.is_empty() {
        return Err(PathRule::Empty);
    }
    if cfg!(not(windows)) && relative.starts_with('\\') {
        return Err(PathRule::Absolute);
    }
    let mut checked = PathBuf::new();
    for component in Path::new(relative).components() {
        match component {
            Component::Prefix(_) | Component::RootDir => return Err(PathRule::Absolute),
            Component::ParentDir => return Err(PathRule::Parent),
            Component::CurDir => {}
            Component::Normal(part) => checked.push(part),
        }
    }
    if checked.as_os_str().is_empty() {
        return Err(PathRule::Empty);
    }
    Ok(checked)
}

pub(crate) fn resolve_inside(folder: &Path, relative: &str) -> Result<PathBuf, ResolveError> {
    let relative = check_relative(relative).map_err(ResolveError::Rule)?;
    let resolved = fs::canonicalize(folder.join(relative)).map_err(ResolveError::Io)?;
    if !resolved.starts_with(folder) {
        return Err(ResolveError::Rule(PathRule::Outside));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::test_dir::TempDir;

    #[test]
    fn check_relative_accepts_paths_inside() {
        let cases: [(&str, &[&str]); 4] = [
            ("a.gltf", &["a.gltf"]),
            ("./a.gltf", &["a.gltf"]),
            ("sub/a.gltf", &["sub", "a.gltf"]),
            ("sub/./a.gltf", &["sub", "a.gltf"]),
        ];
        for (input, parts) in cases {
            let expected: PathBuf = parts.iter().collect();
            assert_eq!(check_relative(input), Ok(expected), "{input}");
        }
    }

    #[test]
    fn check_relative_rejects_paths_outside() {
        let cases = [
            ("", PathRule::Empty),
            (".", PathRule::Empty),
            ("/a", PathRule::Absolute),
            ("\\a", PathRule::Absolute),
            ("C:\\a", PathRule::Url),
            ("C:a", PathRule::Url),
            ("data:abc", PathRule::Url),
            ("http://x/a", PathRule::Url),
            ("../a", PathRule::Parent),
            ("sub/../../a", PathRule::Parent),
            ("sub/..", PathRule::Parent),
        ];
        for (input, rule) in cases {
            assert_eq!(check_relative(input), Err(rule), "{input}");
        }
    }

    #[test]
    fn resolve_inside_accepts_file_inside() {
        let dir = TempDir::new();
        let folder = fs::canonicalize(&dir.0).expect("canonicalizing failed");
        fs::create_dir_all(folder.join("sub")).expect("creating the subfolder failed");
        fs::write(folder.join("sub").join("a.bin"), b"a").expect("writing the file failed");
        let resolved = resolve_inside(&folder, "sub/a.bin").expect("resolving failed");
        assert_eq!(resolved, folder.join("sub").join("a.bin"));
    }

    #[test]
    fn resolve_inside_rejects_missing_file() {
        let dir = TempDir::new();
        let folder = fs::canonicalize(&dir.0).expect("canonicalizing failed");
        assert!(matches!(resolve_inside(&folder, "missing.bin"), Err(ResolveError::Io(_))));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_inside_rejects_link_outside() {
        let dir = TempDir::new();
        let root = fs::canonicalize(&dir.0).expect("canonicalizing failed");
        let folder = root.join("inside");
        fs::create_dir_all(&folder).expect("creating the folder failed");
        fs::write(root.join("outside.bin"), b"a").expect("writing the file failed");
        symlink(root.join("outside.bin"), folder.join("link.bin")).expect("linking failed");
        assert!(matches!(
            resolve_inside(&folder, "link.bin"),
            Err(ResolveError::Rule(PathRule::Outside))
        ));
    }
}
