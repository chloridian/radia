use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use super::source::{MapSource, resolve};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("radia-viewer-source-{}-{id}", process::id()));
        fs::create_dir_all(&path).expect("creating temp dir failed");
        Self(path)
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
fn resolve_maps_values_to_sources() {
    let dir = TempDir::new();
    let library = dir.0.join("library");
    fs::create_dir_all(&library).expect("creating library failed");
    let lib_map = library.join("sponza.map");
    fs::write(&lib_map, "{}").expect("writing library map failed");
    let canonical_lib_map = fs::canonicalize(&lib_map).expect("canonicalizing library map failed");

    let bare_file = dir.0.join("custom");
    fs::write(&bare_file, "{}").expect("writing bare file failed");
    let bare_file_str = bare_file.to_str().expect("UTF-8 temp path").to_owned();

    let missing_map = dir.0.join("missing.map");
    let missing_map_str = missing_map.to_str().expect("UTF-8 temp path").to_owned();

    let missing_library = dir.0.join("no-library");

    let cases: [(&str, &Path, Result<MapSource, &str>); 6] = [
        ("test", &library, Ok(MapSource::Test)),
        (&missing_map_str, &library, Ok(MapSource::File(missing_map))),
        (&bare_file_str, &library, Ok(MapSource::File(bare_file))),
        ("sponza", &library, Ok(MapSource::File(canonical_lib_map))),
        ("unknown", &library, Err("map \"unknown\" isn't in the library")),
        ("sponza", &missing_library, Err("map \"sponza\" isn't in the library")),
    ];

    for (value, lib, expected) in cases {
        let actual = resolve(value, lib);
        match (actual, expected) {
            (Ok(got), Ok(want)) => assert_eq!(got, want, "value={value:?}"),
            (Err(got), Err(want)) => assert_eq!(got.to_string(), want, "value={value:?}"),
            (got, want) => panic!("value={value:?}: got {got:?}, want {want:?}"),
        }
    }
}
