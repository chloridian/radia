mod accessors;
mod buffers;
mod document;
mod error;
mod nodes;
mod read;
#[cfg(test)]
mod read_tests;

pub use error::{
    AccessorProblem, Attribute, BufferProblem, CameraProblem, GltfError, Limit, NodeProblem,
    PrimitiveProblem, SceneProblem,
};
pub use read::read_gltf;

const MAX_JSON_BYTES: u64 = 64 << 20;
const MAX_ACCESSORS: usize = 1_000_000;
const MAX_DEPTH: usize = 64;
const MAX_BUFFER_BYTES: u64 = 2 << 30;
const MAX_DISTANCE: f32 = 10_000.0;
