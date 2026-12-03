mod gpu;

use bytemuck::{Pod, Zeroable};
use glam::{Affine3A, Vec2, Vec3};
pub(crate) use gpu::GpuScene;
use gpu::{GpuInstance, GpuMaterial};
use thiserror::Error;

use crate::memory::MemoryError;

const INDICES_PER_TRIANGLE: usize = 3;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct Vertex {
    position: [f32; 3],
    normal: [i16; 2],
}

impl Vertex {
    pub fn new(position: Vec3, normal: Vec3) -> Self {
        Self { position: position.to_array(), normal: encode_octahedral(normal) }
    }

    fn is_finite(&self) -> bool {
        self.position.iter().all(|value| value.is_finite())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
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
            if mesh.indices.iter().any(|&vertex| vertex as usize >= mesh.vertices.len()) {
                return Err(SceneError::IndexOutOfRange { mesh: index });
            }
            if !mesh.vertices.iter().all(Vertex::is_finite) {
                return Err(SceneError::NonFinite { mesh: index });
            }
            vertex_count = vertex_count.saturating_add(mesh.vertices.len());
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
            return Err(SceneError::TooLarge { buffer: "vertex" });
        }
        if u32::try_from(index_count).is_err() {
            return Err(SceneError::TooLarge { buffer: "index" });
        }
        let sizes = SceneSizes {
            vertices: buffer_size(
                vertex_count,
                size_of::<Vertex>(),
                "vertex",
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
    #[error("mesh {mesh} uses a vertex it doesn't have")]
    IndexOutOfRange { mesh: usize },
    #[error("mesh {mesh} has a position that isn't finite")]
    NonFinite { mesh: usize },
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
    pub(crate) vertices: u64,
    pub(crate) indices: u64,
    instances: u64,
    materials: u64,
}

impl SceneSizes {
    pub(crate) fn total(&self) -> u64 {
        self.vertices + self.indices + self.instances + self.materials
    }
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

fn encode_octahedral(normal: Vec3) -> [i16; 2] {
    let normal = normal.try_normalize().unwrap_or(Vec3::Z);
    let projected =
        Vec2::new(normal.x, normal.y) / (normal.x.abs() + normal.y.abs() + normal.z.abs());
    let folded = if normal.z < 0.0 {
        (Vec2::ONE - Vec2::new(projected.y.abs(), projected.x.abs()))
            * Vec2::new(projected.x.signum(), projected.y.signum())
    } else {
        projected
    };
    let quantize = |value: f32| (value.clamp(-1.0, 1.0) * f32::from(i16::MAX)).round() as i16;
    [quantize(folded.x), quantize(folded.y)]
}

#[cfg(test)]
mod tests {
    use super::*;

    type Case = (fn(&mut SceneData), fn(&SceneError) -> bool);

    fn triangle() -> Mesh {
        Mesh {
            vertices: vec![
                Vertex::new(Vec3::ZERO, Vec3::Z),
                Vertex::new(Vec3::X, Vec3::Z),
                Vertex::new(Vec3::Y, Vec3::Z),
            ],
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
        let cases: [Case; 7] = [
            (
                |scene| scene.meshes[0].indices.push(0),
                |error| matches!(error, SceneError::Triangles { .. }),
            ),
            (
                |scene| scene.meshes[0].indices[2] = 3,
                |error| matches!(error, SceneError::IndexOutOfRange { .. }),
            ),
            (
                |scene| scene.meshes[0].vertices[0] = Vertex::new(Vec3::NAN, Vec3::Z),
                |error| matches!(error, SceneError::NonFinite { .. }),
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
