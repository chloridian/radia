mod accessors;
mod buffers;
mod document;
mod error;
mod nodes;
mod read;
#[cfg(test)]
mod read_tests;

use std::path::PathBuf;

pub use error::{
    AccessorProblem, Attribute, BufferProblem, CameraProblem, GltfError, Limit, NodeProblem,
    PrimitiveProblem, SceneProblem,
};
use glam::Mat4;
pub use read::read_gltf;

const MAX_JSON_BYTES: u64 = 64 << 20;
const MAX_ACCESSORS: usize = 1_000_000;
const MAX_DEPTH: usize = 64;
const MAX_BUFFER_BYTES: u64 = 2 << 30;
const MAX_VERTICES: usize = 16 << 20;
const MAX_INDICES: usize = 48 << 20;
const MAX_DISTANCE: f32 = 10_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub path: PathBuf,
    pub meshes: Vec<Mesh>,
    pub instances: Vec<Instance>,
    pub cameras: Vec<Camera>,
    pub material_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Mesh {
    pub name: Option<String>,
    pub primitives: Vec<Primitive>,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Primitive {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 4]>,
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Instance {
    pub mesh: usize,
    pub node: usize,
    pub name: Option<String>,
    pub world: Mat4,
    pub mirrored: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Camera {
    pub node: usize,
    pub name: String,
    pub world: Mat4,
    pub yfov: f32,
}
