mod compile;
mod frame;
mod payload;

use std::path::PathBuf;

pub use compile::{CompileError, compile_model};
pub use frame::TangentFrame;
use glam::Mat4;
pub use payload::PayloadError;
pub(crate) use payload::{read_mesh, write_mesh};

use crate::material::{Image, Material};

pub(crate) const MAX_VERTICES: usize = 16 << 20;
pub(crate) const MAX_INDICES: usize = 48 << 20;
pub const MODEL_IMPORTER_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub path: PathBuf,
    pub meshes: Vec<Mesh>,
    pub instances: Vec<Instance>,
    pub cameras: Vec<Camera>,
    pub materials: Vec<Material>,
    pub images: Vec<Image>,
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

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledModel {
    pub meshes: Vec<CompiledMesh>,
    pub instances: Vec<Instance>,
    pub cameras: Vec<Camera>,
    pub material_count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledMesh {
    pub name: Option<String>,
    pub primitives: Vec<CompiledPrimitive>,
    pub min: [f32; 3],
    pub max: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledPrimitive {
    pub positions: Vec<[f32; 3]>,
    pub attributes: Vec<VertexAttributes>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VertexAttributes {
    pub frame: TangentFrame,
    pub uv: [f32; 2],
}
