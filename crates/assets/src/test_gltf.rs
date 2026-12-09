use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::paths;

pub(crate) const POSITIONS: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
pub(crate) const NORMALS: [[f32; 3]; 3] = [[0.0, 0.0, 1.0]; 3];
pub(crate) const TANGENTS: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 1.0]; 3];
pub(crate) const UVS: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
const INDICES: [u16; 3] = [0, 1, 2];
pub(crate) const TANGENT_OFFSET: usize = 72;
pub(crate) const INDEX_OFFSET: usize = 144;
const BIN_LENGTH: usize = 152;
pub(crate) const PARENT_TRANSLATION: [f32; 3] = [1.0, 2.0, 3.0];
pub(crate) const CHILD_ROTATION: [f32; 4] = [0.0, 0.707_106_77, 0.0, 0.707_106_77];
pub(crate) const CHILD_SCALE: [f32; 3] = [2.0, 2.0, 2.0];
pub(crate) const CAMERA_TRANSLATION: [f32; 3] = [0.0, 1.0, 5.0];
pub(crate) const CAMERA_ROTATION: [f32; 4] = [-0.258_819_04, 0.0, 0.0, 0.965_925_8];
pub(crate) const CAMERA_SCALE: [f32; 3] = [3.0, 3.0, 3.0];
pub(crate) const YFOV: f32 = 0.8;

pub(crate) fn base_document() -> Value {
    json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0, 2] }],
        "nodes": [
            { "name": "parent", "translation": PARENT_TRANSLATION, "children": [1] },
            { "name": "child", "rotation": CHILD_ROTATION, "scale": CHILD_SCALE, "mesh": 0 },
            {
                "name": "eye",
                "translation": CAMERA_TRANSLATION,
                "rotation": CAMERA_ROTATION,
                "scale": CAMERA_SCALE,
                "camera": 0
            }
        ],
        "meshes": [{
            "name": "triangle",
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1, "TANGENT": 2, "TEXCOORD_0": 3 },
                "indices": 4,
                "material": 0
            }]
        }],
        "materials": [{}],
        "cameras": [{ "type": "perspective", "perspective": { "yfov": YFOV, "znear": 0.1 } }],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC4" },
            { "bufferView": 3, "componentType": 5126, "count": 3, "type": "VEC2" },
            { "bufferView": 4, "componentType": 5123, "count": 3, "type": "SCALAR" }
        ],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
            { "buffer": 0, "byteOffset": 36, "byteLength": 36 },
            { "buffer": 0, "byteOffset": TANGENT_OFFSET, "byteLength": 48 },
            { "buffer": 0, "byteOffset": 120, "byteLength": 24 },
            { "buffer": 0, "byteOffset": INDEX_OFFSET, "byteLength": 6 }
        ],
        "buffers": [{ "uri": "model.bin", "byteLength": BIN_LENGTH }]
    })
}

pub(crate) fn base_bin() -> Vec<u8> {
    let floats = POSITIONS
        .iter()
        .flatten()
        .chain(NORMALS.iter().flatten())
        .chain(TANGENTS.iter().flatten())
        .chain(UVS.iter().flatten());
    let mut bin: Vec<u8> = floats.flat_map(|value| value.to_le_bytes()).collect();
    bin.extend(INDICES.iter().flat_map(|index| index.to_le_bytes()));
    bin.resize(BIN_LENGTH, 0);
    bin
}

pub(crate) fn write_model(dir: &Path, json: &Value, bin: &[u8]) -> PathBuf {
    fs::create_dir_all(dir).expect("creating the model folder failed");
    fs::write(dir.join("model.bin"), bin).expect("writing the buffer failed");
    let path = dir.join("model.gltf");
    fs::write(&path, serde_json::to_vec(json).expect("encoding the glTF failed"))
        .expect("writing the glTF failed");
    path
}

pub(crate) fn canonical(dir: &Path) -> PathBuf {
    paths::canonical(dir).expect("canonicalizing failed")
}
