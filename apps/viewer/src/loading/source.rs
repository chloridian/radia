use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::anyhow;
use assets::{Library, LibraryError};

const TEST_MAP_NAME: &str = "test";
const MAP_SUFFIX: &str = ".map";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapSource {
    Test,
    File(PathBuf),
}

pub fn default_library() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("lib").join("maps")
}

pub fn resolve(value: &str, library: &Path) -> anyhow::Result<MapSource> {
    if value == TEST_MAP_NAME {
        return Ok(MapSource::Test);
    }
    if value.ends_with(MAP_SUFFIX) || fs::metadata(value).is_ok_and(|metadata| metadata.is_file()) {
        return Ok(MapSource::File(PathBuf::from(value)));
    }
    let library = match Library::open(library) {
        Ok(library) => library,
        Err(LibraryError::Missing { .. }) => {
            return Err(anyhow!("map \"{value}\" isn't in the library"));
        }
        Err(error) => return Err(error.into()),
    };
    Ok(MapSource::File(library.find(value)?))
}
