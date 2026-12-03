use std::{
    fs::File,
    io::{self, Read},
    path::Path,
};

use super::{BufferProblem, GltfError, Limit, document::Buffer};
use crate::paths::{self, ResolveError};

pub(super) fn load(path: &Path, buffers: &[Buffer]) -> Result<Vec<Vec<u8>>, GltfError> {
    let Some(folder) = path.parent() else {
        return Err(GltfError::OutsideFolder { path: path.to_owned() });
    };
    let mut loaded = Vec::with_capacity(buffers.len());
    for (index, buffer) in buffers.iter().enumerate() {
        loaded.push(load_one(path, folder, index, buffer)?);
    }
    Ok(loaded)
}

fn load_one(
    path: &Path,
    folder: &Path,
    index: usize,
    buffer: &Buffer,
) -> Result<Vec<u8>, GltfError> {
    let problem = |problem| GltfError::Buffer { path: path.to_owned(), index, problem };
    let Some(uri) = &buffer.uri else {
        return Err(problem(BufferProblem::MissingUri));
    };
    let Some(decoded) = super::percent_decode(uri) else {
        return Err(problem(BufferProblem::BadPercentEncoding));
    };
    let joined = folder.join(&decoded);
    let io_error = |source| GltfError::Io { path: joined.clone(), source };
    let resolved = match paths::resolve_inside(folder, &decoded) {
        Ok(resolved) => resolved,
        Err(ResolveError::Rule(rule)) => return Err(problem(BufferProblem::Uri(rule))),
        Err(ResolveError::Io(source)) => return Err(io_error(source)),
    };
    let Ok(length) = usize::try_from(buffer.byte_length) else {
        return Err(GltfError::Limit { path: path.to_owned(), limit: Limit::BufferBytes });
    };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| io_error(io::Error::from(io::ErrorKind::OutOfMemory)))?;
    let file = File::open(&resolved).map_err(io_error)?;
    file.take(buffer.byte_length).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() < length {
        return Err(problem(BufferProblem::Short));
    }
    Ok(bytes)
}
