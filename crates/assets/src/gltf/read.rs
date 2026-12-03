use std::{
    fs::{self, File},
    io::Read,
    path::Path,
};

use super::{
    GltfError, Limit, MAX_ACCESSORS, MAX_BUFFER_BYTES, MAX_JSON_BYTES, accessors, buffers,
    document::{self, Document},
    materials, nodes,
};
use crate::model::Model;

const GLB_MAGIC: &[u8] = b"glTF";

pub fn read_gltf(path: &Path, folder: &Path) -> Result<Model, GltfError> {
    let path =
        fs::canonicalize(path).map_err(|source| GltfError::Io { path: path.to_owned(), source })?;
    if !path.starts_with(folder) {
        return Err(GltfError::OutsideFolder { path });
    }
    let bytes = read_limited(&path)?;
    if bytes.starts_with(GLB_MAGIC) {
        return Err(GltfError::Glb { path });
    }
    let document = document::parse(&path, &bytes)?;
    check_counts(&path, &document)?;
    let materials = materials::read_materials(&path, &document)?;
    let Some(parent) = path.parent() else {
        return Err(GltfError::OutsideFolder { path });
    };
    let images = materials::read_images(parent, &document.images);
    let checked = accessors::check_primitives(&path, &document)?;
    let buffers = buffers::load(&path, &document.buffers)?;
    let meshes = accessors::decode_meshes(&path, &document, checked, &buffers)?;
    let placed = nodes::place(&path, &document, &meshes)?;
    Ok(Model {
        meshes,
        instances: placed.instances,
        cameras: placed.cameras,
        materials,
        images,
        path,
    })
}

fn read_limited(path: &Path) -> Result<Vec<u8>, GltfError> {
    let io_error = |source| GltfError::Io { path: path.to_owned(), source };
    let file = File::open(path).map_err(io_error)?;
    let mut bytes = Vec::new();
    file.take(MAX_JSON_BYTES + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 > MAX_JSON_BYTES {
        return Err(GltfError::TooLarge { path: path.to_owned() });
    }
    Ok(bytes)
}

fn check_counts(path: &Path, document: &Document) -> Result<(), GltfError> {
    let limit = |limit| GltfError::Limit { path: path.to_owned(), limit };
    if document.accessors.len() > MAX_ACCESSORS {
        return Err(limit(Limit::Accessors));
    }
    let mut total = 0_u64;
    for buffer in &document.buffers {
        total = total
            .checked_add(buffer.byte_length)
            .filter(|&total| total <= MAX_BUFFER_BYTES)
            .ok_or_else(|| limit(Limit::BufferBytes))?;
    }
    Ok(())
}
