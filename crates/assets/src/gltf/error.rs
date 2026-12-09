use std::{io, path::PathBuf};

use thiserror::Error;

use crate::paths::PathRule;

#[derive(Debug, Error)]
pub enum GltfError {
    #[error("couldn't read {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{} is outside its scene folder", path.display())]
    OutsideFolder { path: PathBuf },
    #[error("{} is larger than 64 MiB", path.display())]
    TooLarge { path: PathBuf },
    #[error("{} is a GLB file, and only .gltf with separate buffers is supported", path.display())]
    Glb { path: PathBuf },
    #[error("{} isn't valid glTF JSON: {message}", path.display())]
    Json { path: PathBuf, message: String },
    #[error("{} has glTF version {version}, and only 2.0 is supported", path.display())]
    UnsupportedVersion { path: PathBuf, version: String },
    #[error("{} requires the extension {name}, which isn't supported", path.display())]
    RequiredExtension { path: PathBuf, name: String },
    #[error("{} is over a limit: {limit}", path.display())]
    Limit { path: PathBuf, limit: Limit },
    #[error("{} buffer {index}: {problem}", path.display())]
    Buffer { path: PathBuf, index: usize, problem: BufferProblem },
    #[error("{} accessor {index}: {problem}", path.display())]
    Accessor { path: PathBuf, index: usize, problem: AccessorProblem },
    #[error("{} mesh {mesh} primitive {primitive}: {problem}", path.display())]
    Primitive { path: PathBuf, mesh: usize, primitive: usize, problem: PrimitiveProblem },
    #[error("{} node {index}: {problem}", path.display())]
    Node { path: PathBuf, index: usize, problem: NodeProblem },
    #[error("{} scene: {problem}", path.display())]
    Scene { path: PathBuf, problem: SceneProblem },
    #[error("{} camera {index}: {problem}", path.display())]
    Camera { path: PathBuf, index: usize, problem: CameraProblem },
    #[error("{} material {index}: {problem}", path.display())]
    Material { path: PathBuf, index: usize, problem: MaterialProblem },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum Limit {
    #[error("more than 1,000,000 accessors")]
    Accessors,
    #[error("nodes nested deeper than 64")]
    Depth,
    #[error("buffers larger than 2 GiB in total")]
    BufferBytes,
    #[error("more than 16 Mi vertices in total")]
    Vertices,
    #[error("more than 48 Mi indices in total")]
    Indices,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum BufferProblem {
    #[error("no uri")]
    MissingUri,
    #[error("bad uri: {0}")]
    Uri(PathRule),
    #[error("bad percent encoding in the uri")]
    BadPercentEncoding,
    #[error("the file is shorter than byteLength")]
    Short,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum AccessorProblem {
    #[error("no such accessor")]
    OutOfRange,
    #[error("no buffer view")]
    NoBufferView,
    #[error("sparse accessors aren't supported")]
    Sparse,
    #[error("normalized accessors aren't supported here")]
    Normalized,
    #[error("wrong component type or type")]
    WrongType,
    #[error("count is 0")]
    Empty,
    #[error("bad buffer view")]
    BadView,
    #[error("the buffer view is outside its buffer")]
    ViewOutsideBuffer,
    #[error("bad byte stride")]
    BadStride,
    #[error("misaligned data")]
    Misaligned,
    #[error("the data is outside its buffer view")]
    OutsideView,
    #[error("a value isn't finite")]
    NotFinite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum PrimitiveProblem {
    #[error("mode isn't triangles")]
    NotTriangles,
    #[error("missing attribute {0}")]
    MissingAttribute(Attribute),
    #[error("attribute counts differ")]
    CountMismatch,
    #[error("no indices")]
    NoIndices,
    #[error("index count is 0 or not a multiple of 3")]
    IndexCount,
    #[error("an index is out of range")]
    IndexOutOfRange,
    #[error("an index is the primitive restart value")]
    RestartIndex,
    #[error("a tangent sign isn't 1 or -1")]
    TangentSign,
    #[error("no such material")]
    BadMaterial,
    #[error("the index buffer view has a byte stride")]
    StridedIndices,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum Attribute {
    #[error("POSITION")]
    Position,
    #[error("NORMAL")]
    Normal,
    #[error("TANGENT")]
    Tangent,
    #[error("TEXCOORD_0")]
    TexCoord0,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum NodeProblem {
    #[error("no such node")]
    OutOfRange,
    #[error("the node has two parents")]
    TwoParents,
    #[error("matrix and translation, rotation or scale together")]
    MatrixAndTrs,
    #[error("a transform value isn't finite")]
    NotFinite,
    #[error("the matrix's last row isn't 0 0 0 1")]
    BadMatrix,
    #[error("the transform has shear")]
    Shear,
    #[error("the transform has zero scale")]
    ZeroScale,
    #[error("the mesh reaches farther than 10 km from the origin")]
    TooFar,
    #[error("no such mesh")]
    BadMesh,
    #[error("no such camera")]
    BadCamera,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum SceneProblem {
    #[error("no such scene")]
    OutOfRange,
    #[error("a root node has a parent")]
    RootHasParent,
    #[error("a root node is listed twice")]
    DuplicateRoot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum CameraProblem {
    #[error("yfov isn't between 0 and pi")]
    BadFov,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum MaterialProblem {
    #[error("no such texture or image")]
    BadTexture,
    #[error("textures must use TEXCOORD_0")]
    TexCoord,
    #[error("a factor isn't finite or is out of range")]
    Factor,
    #[error("alphaMode isn't OPAQUE, MASK or BLEND")]
    AlphaMode,
}
