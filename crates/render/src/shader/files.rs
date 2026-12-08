use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use crate::{memory::MIB, shader::ShaderError};

const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/shaders");
const MAX_BYTES: u64 = MIB;

pub(crate) fn read(name: &'static str) -> Result<String, ShaderError> {
    read_limited(&Path::new(FOLDER).join(name), name)
}

fn read_limited(path: &Path, name: &'static str) -> Result<String, ShaderError> {
    let unreadable =
        |error: io::Error| ShaderError::Unreadable { file: name, reason: error.kind().to_string() };
    let file = File::open(path).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).map_err(unreadable)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(ShaderError::TooLarge { file: name });
    }
    String::from_utf8(bytes).map_err(|_| ShaderError::NotUtf8 { file: name })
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

    #[test]
    fn exact_limit_file_is_accepted() {
        let dir = TempDir::new();
        let data = vec![b'a'; MAX_BYTES as usize];
        let path = dir.write("exact.wgsl", &data);
        let text = read_limited(&path, "exact.wgsl").expect("1 MiB file was rejected");
        assert_eq!(text.len(), MAX_BYTES as usize);
    }

    #[test]
    fn invalid_files_return_typed_errors() {
        let dir = TempDir::new();
        let oversized = dir.write("big.wgsl", &vec![b'a'; MAX_BYTES as usize + 1]);
        let non_utf8 = dir.write("bad.wgsl", &[0xff, 0xfe]);
        let missing = dir.0.join("missing.wgsl");

        assert_eq!(
            read_limited(&oversized, "big.wgsl"),
            Err(ShaderError::TooLarge { file: "big.wgsl" })
        );
        assert_eq!(
            read_limited(&non_utf8, "bad.wgsl"),
            Err(ShaderError::NotUtf8 { file: "bad.wgsl" })
        );
        assert!(matches!(
            read_limited(&missing, "missing.wgsl"),
            Err(ShaderError::Unreadable { file: "missing.wgsl", .. })
        ));
    }
}
