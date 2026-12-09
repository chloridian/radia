use std::mem;

use glam::Mat4;
use thiserror::Error;

use super::{
    Camera, CompiledMesh, CompiledModel, CompiledPrimitive, Instance, MAX_INDICES, MAX_VERTICES,
    TangentFrame, VertexAttributes,
};
use crate::le_bytes::LeBytes;

const ABSENT: u32 = u32::MAX;
const MAX_NAME_BYTES: usize = 4096;
const VERTEX_BYTES: usize = 24;
const INDEX_BYTES: usize = 4;
const MAX_RESERVED_BYTES: usize = MAX_VERTICES * VERTEX_BYTES + MAX_INDICES * INDEX_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum PayloadError {
    #[error("the model payload ends early")]
    Truncated,
    #[error("the model payload has bytes after its end")]
    TrailingBytes,
    #[error("the model has more items than the payload format allows")]
    TooLarge,
    #[error("a name in the model payload is missing, too long or not UTF-8")]
    BadName,
    #[error("the model payload has a value that isn't finite")]
    NotFinite,
    #[error("the model payload has an invalid tangent frame")]
    BadFrame,
    #[error("the model payload refers to a vertex, mesh or material that doesn't exist")]
    BadReference,
    #[error("the model payload has a flag that isn't 0 or 1")]
    BadFlag,
}

struct Writer(Vec<u8>);

impl Writer {
    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn floats(&mut self, values: &[f32]) {
        for value in values {
            self.0.extend_from_slice(&value.to_le_bytes());
        }
    }

    fn count(&mut self, count: usize) -> Result<(), PayloadError> {
        self.u32(u32::try_from(count).map_err(|_| PayloadError::TooLarge)?);
        Ok(())
    }

    fn name(&mut self, name: Option<&str>) -> Result<(), PayloadError> {
        let Some(name) = name else {
            self.u32(ABSENT);
            return Ok(());
        };
        if name.len() > MAX_NAME_BYTES {
            return Err(PayloadError::BadName);
        }
        self.count(name.len())?;
        self.0.extend_from_slice(name.as_bytes());
        Ok(())
    }

    fn mesh(&mut self, mesh: &CompiledMesh) -> Result<(), PayloadError> {
        self.name(mesh.name.as_deref())?;
        self.floats(&mesh.min);
        self.floats(&mesh.max);
        self.count(mesh.primitives.len())?;
        mesh.primitives.iter().try_for_each(|primitive| self.primitive(primitive))
    }

    fn primitive(&mut self, primitive: &CompiledPrimitive) -> Result<(), PayloadError> {
        if primitive.attributes.len() != primitive.positions.len() {
            return Err(PayloadError::BadReference);
        }
        let material = match primitive.material {
            None => ABSENT,
            Some(material) => u32::try_from(material)
                .ok()
                .filter(|&material| material != ABSENT)
                .ok_or(PayloadError::TooLarge)?,
        };
        self.u32(material);
        self.count(primitive.positions.len())?;
        self.count(primitive.indices.len())?;
        for position in &primitive.positions {
            self.floats(position);
        }
        for attributes in &primitive.attributes {
            self.u32(attributes.frame.bits());
            self.floats(&attributes.uv);
        }
        for &index in &primitive.indices {
            self.u32(index);
        }
        Ok(())
    }

    fn instance(&mut self, instance: &Instance) -> Result<(), PayloadError> {
        self.count(instance.mesh)?;
        self.count(instance.node)?;
        self.name(instance.name.as_deref())?;
        self.floats(&instance.world.to_cols_array());
        self.0.push(u8::from(instance.mirrored));
        Ok(())
    }

    fn camera(&mut self, camera: &Camera) -> Result<(), PayloadError> {
        self.count(camera.node)?;
        self.name(Some(&camera.name))?;
        self.floats(&camera.world.to_cols_array());
        self.floats(&[camera.yfov]);
        Ok(())
    }
}

struct Reader<'a> {
    bytes: LeBytes<'a>,
    vertices: usize,
    indices: usize,
}

impl Reader<'_> {
    fn u32(&mut self) -> Result<u32, PayloadError> {
        self.bytes.u32().ok_or(PayloadError::Truncated)
    }

    fn count(&mut self) -> Result<usize, PayloadError> {
        usize::try_from(self.u32()?).map_err(|_| PayloadError::TooLarge)
    }

    fn floats<const N: usize>(&mut self) -> Result<[f32; N], PayloadError> {
        let mut values = [0.0; N];
        for value in &mut values {
            *value = self.bytes.f32().ok_or(PayloadError::Truncated)?;
            if !value.is_finite() {
                return Err(PayloadError::NotFinite);
            }
        }
        Ok(values)
    }

    fn name(&mut self) -> Result<Option<String>, PayloadError> {
        let length = self.u32()?;
        if length == ABSENT {
            return Ok(None);
        }
        let length = usize::try_from(length)
            .ok()
            .filter(|&length| length <= MAX_NAME_BYTES)
            .ok_or(PayloadError::BadName)?;
        if length > self.bytes.len() {
            return Err(PayloadError::Truncated);
        }
        let mut name = Vec::with_capacity(length);
        for _ in 0..length {
            name.push(self.bytes.u8().ok_or(PayloadError::Truncated)?);
        }
        String::from_utf8(name).map(Some).map_err(|_| PayloadError::BadName)
    }

    fn mesh(&mut self, material_count: usize) -> Result<CompiledMesh, PayloadError> {
        let name = self.name()?;
        let min = self.floats()?;
        let max = self.floats()?;
        let primitive_count = self.count()?;
        let mut primitives = Vec::new();
        for _ in 0..primitive_count {
            primitives.push(self.primitive(material_count)?);
        }
        Ok(CompiledMesh { name, primitives, min, max })
    }

    fn primitive(&mut self, material_count: usize) -> Result<CompiledPrimitive, PayloadError> {
        let material = match self.u32()? {
            ABSENT => None,
            material => Some(
                usize::try_from(material)
                    .ok()
                    .filter(|&material| material < material_count)
                    .ok_or(PayloadError::BadReference)?,
            ),
        };
        let vertex_count = self.count()?;
        let index_count = self.count()?;
        let needed = vertex_count
            .checked_mul(VERTEX_BYTES)
            .zip(index_count.checked_mul(INDEX_BYTES))
            .and_then(|(vertices, indices)| vertices.checked_add(indices))
            .ok_or(PayloadError::Truncated)?;
        if needed > self.bytes.len() {
            return Err(PayloadError::Truncated);
        }
        self.vertices = self
            .vertices
            .checked_add(vertex_count)
            .filter(|&total| total <= MAX_VERTICES)
            .ok_or(PayloadError::TooLarge)?;
        self.indices = self
            .indices
            .checked_add(index_count)
            .filter(|&total| total <= MAX_INDICES)
            .ok_or(PayloadError::TooLarge)?;
        let mut positions = Vec::with_capacity(vertex_count);
        for _ in 0..vertex_count {
            positions.push(self.floats()?);
        }
        let mut attributes = Vec::with_capacity(vertex_count);
        for _ in 0..vertex_count {
            let frame = TangentFrame::from_bits(self.u32()?).ok_or(PayloadError::BadFrame)?;
            attributes.push(VertexAttributes { frame, uv: self.floats()? });
        }
        let mut indices = Vec::with_capacity(index_count);
        for _ in 0..index_count {
            let index = self.u32()?;
            if !usize::try_from(index).is_ok_and(|index| index < vertex_count) {
                return Err(PayloadError::BadReference);
            }
            indices.push(index);
        }
        Ok(CompiledPrimitive { positions, attributes, indices, material })
    }

    fn instance(&mut self, mesh_count: usize) -> Result<Instance, PayloadError> {
        let mesh = self.count()?;
        if mesh >= mesh_count {
            return Err(PayloadError::BadReference);
        }
        let node = self.count()?;
        let name = self.name()?;
        let world = Mat4::from_cols_array(&self.floats()?);
        let mirrored = match self.bytes.u8().ok_or(PayloadError::Truncated)? {
            0 => false,
            1 => true,
            _ => return Err(PayloadError::BadFlag),
        };
        Ok(Instance { mesh, node, name, world, mirrored })
    }

    fn camera(&mut self) -> Result<Camera, PayloadError> {
        let node = self.count()?;
        let name = self.name()?.ok_or(PayloadError::BadName)?;
        let world = Mat4::from_cols_array(&self.floats()?);
        let [yfov] = self.floats()?;
        Ok(Camera { node, name, world, yfov })
    }
}

impl CompiledModel {
    pub fn to_bytes(&self) -> Result<Vec<u8>, PayloadError> {
        let mut writer = Writer(Vec::with_capacity(self.reserved_bytes()));
        writer.count(self.material_count)?;
        writer.count(self.meshes.len())?;
        self.meshes.iter().try_for_each(|mesh| writer.mesh(mesh))?;
        writer.count(self.instances.len())?;
        self.instances.iter().try_for_each(|instance| writer.instance(instance))?;
        writer.count(self.cameras.len())?;
        self.cameras.iter().try_for_each(|camera| writer.camera(camera))?;
        Ok(writer.0)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PayloadError> {
        let mut reader = Reader { bytes: LeBytes(bytes), vertices: 0, indices: 0 };
        let material_count = reader.count()?;
        let mesh_count = reader.count()?;
        let mut meshes = Vec::new();
        for _ in 0..mesh_count {
            meshes.push(reader.mesh(material_count)?);
        }
        let instance_count = reader.count()?;
        let mut instances = Vec::new();
        for _ in 0..instance_count {
            instances.push(reader.instance(meshes.len())?);
        }
        let camera_count = reader.count()?;
        let mut cameras = Vec::new();
        for _ in 0..camera_count {
            cameras.push(reader.camera()?);
        }
        if !reader.bytes.rest().is_empty() {
            return Err(PayloadError::TrailingBytes);
        }
        Ok(Self { meshes, instances, cameras, material_count })
    }

    fn reserved_bytes(&self) -> usize {
        self.meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
            .fold(0usize, |total, primitive| {
                total
                    .saturating_add(primitive.positions.len().saturating_mul(VERTEX_BYTES))
                    .saturating_add(primitive.indices.len().saturating_mul(INDEX_BYTES))
            })
            .min(MAX_RESERVED_BYTES)
    }
}

pub(crate) fn write_mesh(out: &mut Vec<u8>, mesh: &CompiledMesh) -> Result<(), PayloadError> {
    let mut writer = Writer(mem::take(out));
    let result = writer.mesh(mesh);
    *out = writer.0;
    result
}

pub(crate) fn read_mesh(
    bytes: &mut LeBytes<'_>,
    vertices: &mut usize,
    indices: &mut usize,
    material_count: usize,
) -> Result<CompiledMesh, PayloadError> {
    let mut reader = Reader { bytes: LeBytes(bytes.0), vertices: *vertices, indices: *indices };
    let mesh = reader.mesh(material_count)?;
    bytes.0 = reader.bytes.0;
    *vertices = reader.vertices;
    *indices = reader.indices;
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec3};

    use super::*;

    type Patch = fn(&mut Vec<u8>);

    const MESH_NAME: &str = "hull";
    const INSTANCE_NAME: &str = "door";
    const CAMERA_NAME: &str = "overview";
    const MATERIAL_AT: usize = 4 + 4 + 4 + MESH_NAME.len() + 24 + 4;
    const VERTEX_COUNT_AT: usize = MATERIAL_AT + 4;
    const POSITIONS_AT: usize = MATERIAL_AT + 12;
    const FRAMES_AT: usize = POSITIONS_AT + 3 * 12;
    const INDICES_AT: usize = FRAMES_AT + 3 * 12;
    const MESH_NAME_AT: usize = 8;
    const CAMERA_BYTES: usize = 4 + 4 + CAMERA_NAME.len() + 64 + 4;
    const INSTANCE_BYTES: usize = 4 + 4 + 4 + INSTANCE_NAME.len() + 64 + 1;

    fn sample_frame() -> TangentFrame {
        TangentFrame::encode([0.0, 0.0, 1.0], [1.0, 0.0, 0.0, -1.0]).expect("unit normal encodes")
    }

    fn primitive(count: usize, indices: Vec<u32>, material: Option<usize>) -> CompiledPrimitive {
        let frame = sample_frame();
        CompiledPrimitive {
            positions: (0..count).map(|index| [index as f32, 1.0, -2.5]).collect(),
            attributes: (0..count)
                .map(|index| VertexAttributes { frame, uv: [0.25 * index as f32, 0.5] })
                .collect(),
            indices,
            material,
        }
    }

    fn sample() -> CompiledModel {
        CompiledModel {
            meshes: vec![
                CompiledMesh {
                    name: Some(MESH_NAME.to_owned()),
                    primitives: vec![
                        primitive(3, vec![0, 1, 2], Some(1)),
                        primitive(4, vec![0, 1, 2, 2, 3, 0], None),
                    ],
                    min: [-1.0, -2.0, -3.0],
                    max: [1.0, 2.0, 3.0],
                },
                CompiledMesh {
                    name: None,
                    primitives: vec![primitive(3, vec![2, 1, 0], Some(0))],
                    min: [0.0; 3],
                    max: [4.0; 3],
                },
            ],
            instances: vec![Instance {
                mesh: 1,
                node: 3,
                name: Some(INSTANCE_NAME.to_owned()),
                world: Mat4::from_scale_rotation_translation(
                    Vec3::new(-1.0, 2.0, 1.0),
                    Quat::from_rotation_y(0.5),
                    Vec3::new(4.0, 5.0, 6.0),
                ),
                mirrored: true,
            }],
            cameras: vec![Camera {
                node: 4,
                name: CAMERA_NAME.to_owned(),
                world: Mat4::from_translation(Vec3::new(0.0, 1.5, 8.0)),
                yfov: 0.8,
            }],
            material_count: 2,
        }
    }

    fn sample_bytes() -> Vec<u8> {
        sample().to_bytes().expect("sample fits the payload format")
    }

    fn patch(bytes: &mut [u8], at: usize, old: u32, new: u32) {
        let field = &mut bytes[at..at + 4];
        assert_eq!(u32::from_le_bytes(field.try_into().expect("4 bytes")), old, "offset {at}");
        field.copy_from_slice(&new.to_le_bytes());
    }

    fn instance_at(bytes: &[u8]) -> usize {
        bytes.len() - CAMERA_BYTES - 4 - INSTANCE_BYTES
    }

    #[test]
    fn payload_round_trips() {
        let bare = CompiledModel {
            meshes: vec![CompiledMesh {
                name: None,
                primitives: vec![primitive(3, vec![0, 1, 2], None)],
                min: [0.0; 3],
                max: [1.0; 3],
            }],
            instances: Vec::new(),
            cameras: Vec::new(),
            material_count: 0,
        };
        for model in [sample(), bare] {
            let bytes = model.to_bytes().expect("model fits the payload format");
            assert_eq!(CompiledModel::from_bytes(&bytes), Ok(model));
        }
    }

    #[test]
    fn payload_rejects_every_truncation() {
        let bytes = sample_bytes();
        for length in 0..bytes.len() {
            assert!(CompiledModel::from_bytes(&bytes[..length]).is_err(), "length {length}");
        }
    }

    #[test]
    fn payload_rejects_corrupt_fields() {
        let cases: [(Patch, &[PayloadError]); 9] = [
            (|bytes| patch(bytes, INDICES_AT + 8, 2, 3), &[PayloadError::BadReference]),
            (
                |bytes| {
                    let at = instance_at(bytes);
                    patch(bytes, at, 1, 2);
                },
                &[PayloadError::BadReference],
            ),
            (|bytes| patch(bytes, MATERIAL_AT, 1, 7), &[PayloadError::BadReference]),
            (
                |bytes| patch(bytes, POSITIONS_AT, 0.0f32.to_bits(), f32::NAN.to_bits()),
                &[PayloadError::NotFinite],
            ),
            (
                |bytes| {
                    let at = instance_at(bytes) + INSTANCE_BYTES - 1;
                    assert_eq!(bytes[at], 1);
                    bytes[at] = 2;
                },
                &[PayloadError::BadFlag],
            ),
            (
                |bytes| {
                    let old = sample_frame().bits();
                    patch(bytes, FRAMES_AT, old, old | 0x7ff);
                },
                &[PayloadError::BadFrame],
            ),
            (|bytes| bytes.push(0), &[PayloadError::TrailingBytes]),
            (
                |bytes| patch(bytes, MESH_NAME_AT, MESH_NAME.len() as u32, 5_000),
                &[PayloadError::BadName],
            ),
            (
                |bytes| patch(bytes, VERTEX_COUNT_AT, 3, u32::MAX - 1),
                &[PayloadError::Truncated, PayloadError::TooLarge],
            ),
        ];
        for (index, (apply, expected)) in cases.into_iter().enumerate() {
            let mut bytes = sample_bytes();
            apply(&mut bytes);
            let error = CompiledModel::from_bytes(&bytes).expect_err("corrupt payload is rejected");
            assert!(expected.contains(&error), "case {index}: {error:?}");
        }
    }
}
