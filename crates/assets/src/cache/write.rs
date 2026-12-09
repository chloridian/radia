use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use super::{CacheError, TEMP_MARKER, io_error};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(crate) fn write_atomic(path: &Path, parts: &[&[u8]]) -> Result<(), CacheError> {
    let temp = temp_path(path);
    write_synced(&temp, parts).and_then(|()| fs::rename(&temp, path)).map_err(|error| {
        drop(fs::remove_file(&temp));
        io_error(path)(error)
    })
}

fn temp_path(path: &Path) -> PathBuf {
    let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let mut name = OsString::from(path.as_os_str());
    name.push(format!("{TEMP_MARKER}{}-{id}", process::id()));
    PathBuf::from(name)
}

fn write_synced(path: &Path, parts: &[&[u8]]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    for part in parts {
        file.write_all(part)?;
    }
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::tests::TempDir;

    fn names(dir: &Path) -> Vec<OsString> {
        fs::read_dir(dir)
            .expect("listing the temp dir failed")
            .map(|entry| entry.expect("reading a dir entry failed").file_name())
            .collect()
    }

    #[test]
    fn write_atomic_leaves_no_temporary_file() {
        let dir = TempDir::new();
        let path = dir.0.join("product.tex_c");
        write_atomic(&path, &[b"head", b"body"]).expect("writing failed");
        assert_eq!(names(&dir.0), [OsString::from("product.tex_c")]);
        assert_eq!(fs::read(&path).expect("reading failed"), b"headbody");
    }

    #[test]
    fn write_atomic_replaces_existing_file() {
        let dir = TempDir::new();
        let path = dir.0.join("product.tex_c");
        write_atomic(&path, &[b"first"]).expect("first write failed");
        write_atomic(&path, &[b"second"]).expect("second write failed");
        assert_eq!(fs::read(&path).expect("reading failed"), b"second");
    }
}
