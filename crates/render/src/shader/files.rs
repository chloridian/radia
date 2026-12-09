use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::Path,
    sync::Arc,
};

use crate::{memory::MIB, shader::ShaderError};

const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders");
const EXTENSION: &str = "slang";
const MAX_BYTES: u64 = MIB;

pub(crate) type Tree = BTreeMap<String, String>;

pub(crate) fn read_tree() -> Result<Arc<Tree>, ShaderError> {
    let mut tree = Tree::new();
    read_directory(Path::new(FOLDER), "", &mut tree)?;
    Ok(Arc::new(tree))
}

pub(crate) fn changed(old: &Tree, new: &Tree) -> Vec<String> {
    let removed = old.keys().filter(|name| !new.contains_key(*name));
    let modified =
        new.iter().filter(|(name, text)| old.get(*name) != Some(text)).map(|(name, _)| name);
    removed.chain(modified).cloned().collect()
}

fn read_directory(directory: &Path, prefix: &str, tree: &mut Tree) -> Result<(), ShaderError> {
    let unreadable = |error: io::Error| ShaderError::Unreadable {
        file: prefix.to_owned(),
        reason: error.kind().to_string(),
    };
    for entry in fs::read_dir(directory).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        let path = entry.path();
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.file_type().map_err(unreadable)?.is_dir() {
            read_directory(&path, &format!("{name}/"), tree)?;
        } else if path.extension().is_some_and(|extension| extension == EXTENSION) {
            let text = read_limited(&path, &name)?;
            tree.insert(name, text);
        }
    }
    Ok(())
}

fn read_limited(path: &Path, name: &str) -> Result<String, ShaderError> {
    let unreadable = |error: io::Error| ShaderError::Unreadable {
        file: name.to_owned(),
        reason: error.kind().to_string(),
    };
    let file = File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ShaderError::TooLarge { file: name.to_owned() });
    }
    String::from_utf8(bytes).map_err(|_| ShaderError::NotUtf8 { file: name.to_owned() })
}

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        path::PathBuf,
        process,
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::*;

    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path = env::temp_dir().join(format!("render-shader-files-{}-{id}", process::id()));
            fs::create_dir_all(&path).expect("creating temp dir failed");
            Self(path)
        }

        fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, bytes).expect("writing temp file failed");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if let Err(error) = fs::remove_dir_all(&self.0) {
                assert_eq!(error.kind(), io::ErrorKind::NotFound);
            }
        }
    }

    fn tree(entries: &[(&str, &str)]) -> Tree {
        entries.iter().map(|&(name, text)| (name.to_owned(), text.to_owned())).collect()
    }

    #[test]
    fn exact_limit_file_is_accepted() {
        let dir = TempDir::new();
        let data = vec![b'a'; MAX_BYTES as usize];
        let path = dir.write("exact.slang", &data);
        let text = read_limited(&path, "exact.slang").expect("1 MiB file was rejected");
        assert_eq!(text.len(), MAX_BYTES as usize);
    }

    #[test]
    fn invalid_files_return_typed_errors() {
        let dir = TempDir::new();
        let oversized = dir.write("big.slang", &vec![b'a'; MAX_BYTES as usize + 1]);
        let non_utf8 = dir.write("bad.slang", &[0xff, 0xfe]);
        let missing = dir.0.join("missing.slang");

        assert_eq!(
            read_limited(&oversized, "big.slang"),
            Err(ShaderError::TooLarge { file: "big.slang".to_owned() })
        );
        assert_eq!(
            read_limited(&non_utf8, "bad.slang"),
            Err(ShaderError::NotUtf8 { file: "bad.slang".to_owned() })
        );
        assert!(matches!(
            read_limited(&missing, "missing.slang"),
            Err(ShaderError::Unreadable { file, .. }) if file == "missing.slang"
        ));
    }

    #[test]
    fn tree_reads_nested_slang_files_only() {
        let dir = TempDir::new();
        dir.write("common.slang", b"module common;");
        dir.write("notes.txt", b"ignored");
        fs::create_dir_all(dir.0.join("passes")).expect("creating nested dir failed");
        dir.write("passes/opaque.slang", b"module opaque;");

        let mut found = Tree::new();
        read_directory(&dir.0, "", &mut found).expect("reading the tree failed");

        assert_eq!(
            found,
            tree(&[("common.slang", "module common;"), ("passes/opaque.slang", "module opaque;")])
        );
    }

    #[test]
    fn changed_lists_added_removed_and_modified_files() {
        let old = tree(&[("a.slang", "1"), ("b.slang", "1"), ("c.slang", "1")]);
        let new = tree(&[("a.slang", "1"), ("b.slang", "2"), ("d.slang", "1")]);

        let mut files = changed(&old, &new);
        files.sort();

        assert_eq!(files, ["b.slang", "c.slang", "d.slang"]);
    }
}
