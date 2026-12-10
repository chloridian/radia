use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use super::{BufferProblem, GltfError, Limit, document::Buffer};
use crate::paths::{self, ResolveError};

pub(super) fn resolve(path: &Path, buffers: &[Buffer]) -> Result<Vec<PathBuf>, GltfError> {
    let Some(folder) = path.parent() else {
        return Err(GltfError::OutsideProject { path: path.to_owned() });
    };
    let mut resolved = Vec::with_capacity(buffers.len());
    for (index, buffer) in buffers.iter().enumerate() {
        resolved.push(resolve_one(path, folder, index, buffer)?);
    }
    Ok(resolved)
}

pub(super) fn read(
    path: &Path,
    buffers: &[Buffer],
    resolved: &[PathBuf],
) -> Result<Vec<Vec<u8>>, GltfError> {
    let mut loaded = Vec::with_capacity(buffers.len());
    for (index, (buffer, resolved)) in buffers.iter().zip(resolved).enumerate() {
        loaded.push(read_one(path, index, buffer, resolved)?);
    }
    Ok(loaded)
}

fn resolve_one(
    path: &Path,
    folder: &Path,
    index: usize,
    buffer: &Buffer,
) -> Result<PathBuf, GltfError> {
    let problem = |problem| GltfError::Buffer { path: path.to_owned(), index, problem };
    let Some(uri) = &buffer.uri else {
        return Err(problem(BufferProblem::MissingUri));
    };
    let Some(decoded) = super::percent_decode(uri) else {
        return Err(problem(BufferProblem::BadPercentEncoding));
    };
    let joined = folder.join(&decoded);
    match paths::resolve_inside(folder, &decoded) {
        Ok(resolved) => Ok(resolved),
        Err(ResolveError::Rule(rule)) => Err(problem(BufferProblem::Uri(rule))),
        Err(ResolveError::Io(source)) => Err(GltfError::Io { path: joined, source }),
    }
}

fn read_one(
    path: &Path,
    index: usize,
    buffer: &Buffer,
    resolved: &Path,
) -> Result<Vec<u8>, GltfError> {
    let Ok(length) = usize::try_from(buffer.byte_length) else {
        return Err(GltfError::Limit { path: path.to_owned(), limit: Limit::BufferBytes });
    };
    let io_error = |source| GltfError::Io { path: resolved.to_owned(), source };
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(length)
        .map_err(|_| io_error(io::Error::from(io::ErrorKind::OutOfMemory)))?;
    let file = File::open(resolved).map_err(io_error)?;
    file.take(buffer.byte_length).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() < length {
        return Err(GltfError::Buffer {
            path: path.to_owned(),
            index,
            problem: BufferProblem::Short,
        });
    }
    Ok(bytes)
}
