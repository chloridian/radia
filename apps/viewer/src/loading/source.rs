use std::path::PathBuf;

pub fn default_library() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lib").join("maps")
}
