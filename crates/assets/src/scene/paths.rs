use std::path::{Component, Path, PathBuf};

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
