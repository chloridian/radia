use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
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

pub(crate) fn canonical(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path).map(without_verbatim_prefix)
}

#[cfg(windows)]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    const VERBATIM: &str = r"\\?\";
    const MAX_PATH: usize = 260;
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let Some(text) = path.to_str() else {
        return path;
    };
    let Some(rest) = text.strip_prefix(VERBATIM) else {
        return path;
    };
    let is_drive =
        matches!(rest.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic());
    let is_plain = rest.len() < MAX_PATH
        && !rest.contains('/')
        && rest.split('\\').skip(1).filter(|part| !part.is_empty()).all(|part| {
            let stem = part.split('.').next().unwrap_or(part);
            part != "."
                && part != ".."
                && !part.ends_with(['.', ' '])
                && !RESERVED.iter().any(|name| stem.eq_ignore_ascii_case(name))
        });
    if is_drive && is_plain { PathBuf::from(rest) } else { path }
}

#[cfg(not(windows))]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

pub(crate) fn resolve_inside(folder: &Path, relative: &str) -> Result<PathBuf, ResolveError> {
    let relative = check_relative(relative).map_err(ResolveError::Rule)?;
    let resolved = canonical(&folder.join(relative)).map_err(ResolveError::Io)?;
    if !resolved.starts_with(folder) {
        return Err(ResolveError::Rule(PathRule::Outside));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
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

    #[cfg(windows)]
    #[test]
    fn verbatim_prefix_is_dropped_only_from_plain_drive_paths() {
        let long = format!(r"\\?\C:\{}", "a".repeat(300));
        let cases = [
            (r"\\?\C:\Game\scenes\sponza.scn", r"C:\Game\scenes\sponza.scn"),
            (r"\\?\C:\", r"C:\"),
            (r"C:\Game", r"C:\Game"),
            (r"\\?\UNC\server\share\a", r"\\?\UNC\server\share\a"),
            (r"\\?\C:\scenes\con.scn", r"\\?\C:\scenes\con.scn"),
            (r"\\?\C:\scenes\trailing.", r"\\?\C:\scenes\trailing."),
            (long.as_str(), long.as_str()),
        ];
        for (input, expected) in cases {
            assert_eq!(
                without_verbatim_prefix(PathBuf::from(input)),
                PathBuf::from(expected),
                "{input}"
            );
        }
    }

    #[test]
    fn resolve_inside_accepts_file_inside() {
        let dir = TempDir::new();
        let folder = canonical(&dir.0).expect("canonicalizing failed");
        fs::create_dir_all(folder.join("sub")).expect("creating the subfolder failed");
        fs::write(folder.join("sub").join("a.bin"), b"a").expect("writing the file failed");
        let resolved = resolve_inside(&folder, "sub/a.bin").expect("resolving failed");
        assert_eq!(resolved, folder.join("sub").join("a.bin"));
    }

    #[test]
    fn resolve_inside_rejects_missing_file() {
        let dir = TempDir::new();
        let folder = canonical(&dir.0).expect("canonicalizing failed");
        assert_matches!(resolve_inside(&folder, "missing.bin"), Err(ResolveError::Io(_)));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_inside_rejects_link_outside() {
        let dir = TempDir::new();
        let root = canonical(&dir.0).expect("canonicalizing failed");
        let folder = root.join("inside");
        fs::create_dir_all(&folder).expect("creating the folder failed");
        fs::write(root.join("outside.bin"), b"a").expect("writing the file failed");
        symlink(root.join("outside.bin"), folder.join("link.bin")).expect("linking failed");
        assert_matches!(
            resolve_inside(&folder, "link.bin"),
            Err(ResolveError::Rule(PathRule::Outside))
        );
    }
}
