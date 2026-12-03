mod gpu;

use bytemuck::{Pod, Zeroable};
use glam::{Affine3A, Vec3};
pub(crate) use gpu::GpuScene;
use gpu::{GpuInstance, GpuMaterial};
use thiserror::Error;

use crate::memory::MemoryError;

const INDICES_PER_TRIANGLE: usize = 3;
const NORMAL_FIELD_BITS: u32 = 11;
const NORMAL_FIELD_MASK: u32 = (1 << NORMAL_FIELD_BITS) - 1;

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
}

impl Material {
    pub const MIN_ROUGHNESS: f32 = 0.045;

    fn is_valid(&self) -> bool {
        let unit = 0.0..=1.0;
        self.base_color.to_array().iter().all(|channel| unit.contains(channel))
            && unit.contains(&self.metallic)
            && (Self::MIN_ROUGHNESS..=1.0).contains(&self.roughness)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneObject {
    pub transform: Affine3A,
    pub mesh: u32,
    pub material: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SceneData {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub objects: Vec<SceneObject>,
    pub ground: Option<u32>,
}

impl SceneData {
    pub(crate) fn check(&self, limits: &wgpu::Limits) -> Result<SceneSizes, SceneError> {
        if self.objects.is_empty() || self.materials.is_empty() {
            return Err(SceneError::Empty);
        }
        let mut vertex_count = 0usize;
        let mut index_count = 0usize;
        for (index, mesh) in self.meshes.iter().enumerate() {
            if mesh.indices.is_empty() || mesh.indices.len() % INDICES_PER_TRIANGLE != 0 {
                return Err(SceneError::Triangles { mesh: index });
            }
            if mesh.attributes.len() != mesh.positions.len() {
                return Err(SceneError::AttributeCount { mesh: index });
            }
            if mesh.indices.iter().any(|&vertex| vertex as usize >= mesh.positions.len()) {
                return Err(SceneError::IndexOutOfRange { mesh: index });
            }
            if !mesh.positions.iter().all(|position| position.iter().all(|value| value.is_finite()))
                || !mesh
                    .attributes
                    .iter()
                    .all(|attribute| attribute.uv.iter().all(|value| value.is_finite()))
            {
                return Err(SceneError::NonFinite { mesh: index });
            }
            if !mesh.attributes.iter().all(|attribute| is_valid_frame(attribute.frame)) {
                return Err(SceneError::Frame { mesh: index });
            }
            vertex_count = vertex_count.saturating_add(mesh.positions.len());
            index_count = index_count.saturating_add(mesh.indices.len());
        }
        if let Some(material) = self.materials.iter().position(|material| !material.is_valid()) {
            return Err(SceneError::Material { material });
        }
        for (index, object) in self.objects.iter().enumerate() {
            if object.mesh as usize >= self.meshes.len()
                || object.material as usize >= self.materials.len()
            {
                return Err(SceneError::MissingReference { object: index });
            }
            let determinant = object.transform.matrix3.determinant();
            if !object.transform.is_finite() || determinant == 0.0 || !determinant.is_finite() {
                return Err(SceneError::Transform { object: index });
            }
        }
        if self.ground.is_some_and(|ground| ground as usize >= self.objects.len()) {
            return Err(SceneError::MissingGround);
        }
        if i32::try_from(vertex_count).is_err() {
            return Err(SceneError::TooLarge { buffer: "position" });
        }
        if u32::try_from(index_count).is_err() {
            return Err(SceneError::TooLarge { buffer: "index" });
        }
        let sizes = SceneSizes {
            positions: buffer_size(
                vertex_count,
                size_of::<[f32; 3]>(),
                "position",
                limits.max_buffer_size,
            )?,
            attributes: buffer_size(
                vertex_count,
                size_of::<VertexAttributes>(),
                "attribute",
                limits.max_buffer_size,
            )?,
            indices: buffer_size(index_count, size_of::<u32>(), "index", limits.max_buffer_size)?,
            instances: buffer_size(
                self.objects.len(),
                size_of::<GpuInstance>(),
                "instance",
                limits.max_storage_buffer_binding_size,
            )?,
            materials: buffer_size(
                self.materials.len(),
                size_of::<GpuMaterial>(),
                "material",
                limits.max_storage_buffer_binding_size,
            )?,
        };
        Ok(sizes)
    }
}

#[derive(Debug, Error)]
pub enum SceneError {
    #[error("the scene has no objects")]
    Empty,
    #[error("mesh {mesh} has no triangles or an incomplete triangle")]
    Triangles { mesh: usize },
    #[error("mesh {mesh} has a different number of positions and attributes")]
    AttributeCount { mesh: usize },
    #[error("mesh {mesh} uses a vertex it doesn't have")]
    IndexOutOfRange { mesh: usize },
    #[error("mesh {mesh} has a position or UV that isn't finite")]
    NonFinite { mesh: usize },
    #[error("mesh {mesh} has an invalid tangent frame")]
    Frame { mesh: usize },
    #[error("material {material} has a value out of range")]
    Material { material: usize },
    #[error("object {object} uses a mesh or material that doesn't exist")]
    MissingReference { object: usize },
    #[error("object {object} has a transform that isn't finite or has zero scale")]
    Transform { object: usize },
    #[error("the ground object doesn't exist")]
    MissingGround,
    #[error("the scene's {buffer} buffer is larger than this GPU allows")]
    TooLarge { buffer: &'static str },
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("uploading the scene failed: {0}")]
    Gpu(String),
    #[error("the GPU device was lost while uploading the scene")]
    DeviceLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SceneSizes {
    pub(crate) positions: u64,
    pub(crate) attributes: u64,
    pub(crate) indices: u64,
    instances: u64,
    materials: u64,
}

impl SceneSizes {
    pub(crate) fn total(&self) -> u64 {
        self.positions + self.attributes + self.indices + self.instances + self.materials
    }
}

fn is_valid_frame(bits: u32) -> bool {
    bits & NORMAL_FIELD_MASK != NORMAL_FIELD_MASK
        && (bits >> NORMAL_FIELD_BITS) & NORMAL_FIELD_MASK != NORMAL_FIELD_MASK
}

fn buffer_size(
    count: usize,
    stride: usize,
    buffer: &'static str,
    limit: u64,
) -> Result<u64, SceneError> {
    count
        .checked_mul(stride)
        .and_then(|bytes| u64::try_from(bytes).ok())
        .filter(|&bytes| bytes <= limit)
        .ok_or(SceneError::TooLarge { buffer })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Case = (fn(&mut SceneData), fn(&SceneError) -> bool);

    fn triangle() -> Mesh {
        let attribute = VertexAttributes { frame: 0x001ffbff, uv: [0.0, 0.0] };
        Mesh {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            attributes: vec![attribute; 3],
            indices: vec![0, 1, 2],
        }
    }

    fn valid() -> SceneData {
        SceneData {
            meshes: vec![triangle()],
            materials: vec![Material {
                base_color: Vec3::splat(0.5),
                metallic: 0.0,
                roughness: 0.5,
            }],
            objects: vec![SceneObject { transform: Affine3A::IDENTITY, mesh: 0, material: 0 }],
            ground: Some(0),
        }
    }

    #[test]
    fn invalid_scenes_are_rejected() {
        let cases: [Case; 10] = [
            (
                |scene| scene.meshes[0].indices.push(0),
                |error| matches!(error, SceneError::Triangles { .. }),
            ),
            (
                |scene| {
                    scene.meshes[0]
                        .attributes
                        .push(VertexAttributes { frame: 0x001ffbff, uv: [0.0, 0.0] });
                },
                |error| matches!(error, SceneError::AttributeCount { .. }),
            ),
            (
                |scene| scene.meshes[0].indices[2] = 3,
                |error| matches!(error, SceneError::IndexOutOfRange { .. }),
            ),
            (
                |scene| scene.meshes[0].positions[0] = [f32::NAN, 0.0, 0.0],
                |error| matches!(error, SceneError::NonFinite { .. }),
            ),
            (
                |scene| scene.meshes[0].attributes[0].uv[1] = f32::INFINITY,
                |error| matches!(error, SceneError::NonFinite { .. }),
            ),
            (
                |scene| scene.meshes[0].attributes[0].frame = 2047,
                |error| matches!(error, SceneError::Frame { .. }),
            ),
            (
                |scene| scene.materials[0].roughness = 0.0,
                |error| matches!(error, SceneError::Material { .. }),
            ),
            (
                |scene| scene.objects[0].mesh = 1,
                |error| matches!(error, SceneError::MissingReference { .. }),
            ),
            (
                |scene| scene.objects[0].transform = Affine3A::from_scale(Vec3::new(1.0, 0.0, 1.0)),
                |error| matches!(error, SceneError::Transform { .. }),
            ),
            (|scene| scene.ground = Some(1), |error| matches!(error, SceneError::MissingGround)),
        ];
        let limits = wgpu::Limits::default();
        assert!(valid().check(&limits).is_ok());
        for (index, (change, expected)) in cases.into_iter().enumerate() {
            let mut scene = valid();
            change(&mut scene);
            let error = scene.check(&limits).expect_err("an invalid scene was accepted");
            assert!(expected(&error), "case {index} returned {error:?}");
        }
    }
}
