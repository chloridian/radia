mod geometry;
mod gpu;
mod index;
#[cfg(test)]
mod index_tests;
mod table;
mod texture;
mod uploads;

use bytemuck::{Pod, Zeroable};
use geometry::{
    ATTRIBUTE_STRIDE, GeometryGrowthPlan, GeometryGrowthReservations, GeometryPool, INDEX_STRIDE,
    MeshSpan, POSITION_STRIDE, StagedGeometryGrowth, compute_bounds,
};
use glam::{Affine3A, Vec3};
pub(crate) use gpu::{GpuInstance, GpuMaterial, GpuScene};
pub(crate) use index::SceneIndex;
pub(crate) use table::TextureDefaults;
use texture::BLOCK_SIDE;
pub use texture::{Texture, TextureFormat, TextureLevel};
use thiserror::Error;
use uploads::{LevelShape, Part, PlannedWrite, UploadQueue, UploadShape};

use crate::memory::MemoryError;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TextureId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MaterialId(pub u32);

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct VertexAttributes {
    pub frame: u32,
    pub uv: [f32; 2],
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub attributes: Vec<VertexAttributes>,
    pub indices: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    pub base_color: Vec3,
    pub metallic: f32,
    pub roughness: f32,
    pub normal_scale: f32,
    pub occlusion_strength: f32,
    pub base_color_texture: Option<TextureId>,
    pub normal_texture: Option<TextureId>,
    pub roughness_metallic_texture: Option<TextureId>,
    pub occlusion_texture: Option<TextureId>,
}

impl Material {
    pub const MIN_ROUGHNESS: f32 = 0.045;

    pub(crate) fn is_valid(&self) -> bool {
        let unit = 0.0..=1.0;
        self.base_color.to_array().iter().all(|channel| unit.contains(channel))
            && unit.contains(&self.metallic)
            && (Self::MIN_ROUGHNESS..=1.0).contains(&self.roughness)
            && self.normal_scale.is_finite()
            && unit.contains(&self.occlusion_strength)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mobility {
    #[default]
    Static,
    Dynamic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneObject {
    pub transform: Affine3A,
    pub mesh: MeshId,
    pub material: MaterialId,
    pub ground: bool,
    pub mobility: Mobility,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneChanges {
    pub meshes: Vec<(MeshId, Mesh)>,
    pub textures: Vec<(TextureId, Texture)>,
    pub materials: Vec<(MaterialId, Material)>,
    pub objects: Vec<SceneObject>,
}

impl SceneChanges {
    #[must_use]
    pub fn upload_bytes(&self) -> u64 {
        let mut total = 0u64;
        for (_, mesh) in &self.meshes {
            let positions = bytemuck::cast_slice::<_, u8>(&mesh.positions).len() as u64;
            let attributes = bytemuck::cast_slice::<_, u8>(&mesh.attributes).len() as u64;
            let indices = bytemuck::cast_slice::<_, u8>(&mesh.indices).len() as u64;
            total =
                total.saturating_add(positions).saturating_add(attributes).saturating_add(indices);
        }
        for (_, texture) in &self.textures {
            for level in &texture.levels {
                total = total.saturating_add(level.blocks.len() as u64);
            }
        }
        total
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SceneUpdate {
    Replace(SceneChanges),
    Add(SceneChanges),
}

#[derive(Debug, Error)]
pub enum SceneError {
    #[error("the scene has {count} textures, but at most {max} fit")]
    TooManyTextures { count: usize, max: usize },
    #[error("the scene has {count} objects, but at most {max} fit")]
    TooManyObjects { count: usize, max: usize },
    #[error("mesh {mesh} is already in the scene or appears twice")]
    DuplicateMesh { mesh: u32 },
    #[error("texture {texture} is already in the scene or appears twice")]
    DuplicateTexture { texture: u32 },
    #[error("material {material} appears twice in one update")]
    DuplicateMaterial { material: u32 },
    #[error("texture {texture} has an invalid size or mip chain")]
    Texture { texture: u32 },
    #[error("mesh {mesh} has no triangles or an incomplete triangle")]
    Triangles { mesh: u32 },
    #[error("mesh {mesh} has a different number of positions and attributes")]
    AttributeCount { mesh: u32 },
    #[error("mesh {mesh} uses a vertex it doesn't have")]
    IndexOutOfRange { mesh: u32 },
    #[error("mesh {mesh} has a position or UV that isn't finite")]
    NonFinite { mesh: u32 },
    #[error("mesh {mesh} has an invalid tangent frame")]
    Frame { mesh: u32 },
    #[error("material {material} has a value out of range")]
    Material { material: u32 },
    #[error("material {material} uses a texture that doesn't exist or has the wrong format")]
    MaterialTexture { material: u32 },
    #[error("object {object} uses a mesh or material that doesn't exist")]
    MissingReference { object: usize },
    #[error("object {object} has a transform that isn't finite or has zero scale")]
    Transform { object: usize },
    #[error("the scene's {buffer} buffer is larger than this GPU allows")]
    TooLarge { buffer: &'static str },
    #[error("{pending} bytes are still waiting to upload, so {bytes} more don't fit in {limit}")]
    UploadsFull { pending: u64, bytes: u64, limit: u64 },
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("uploading the scene failed: {0}")]
    Gpu(String),
    #[error("the GPU device was lost while uploading the scene")]
    DeviceLost,
}
