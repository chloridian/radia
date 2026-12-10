use glam::Mat4;
use thiserror::Error;

use crate::{
    cache::ProductKey,
    le_bytes::LeBytes,
    material::AlphaMode,
    model::{CompiledMesh, PayloadError, read_mesh, write_mesh},
    texture::TextureKind,
};

pub const WORLD_COMPILER_VERSION: u32 = 4;
const MAX_COMPILED_NODES: usize = 4096;
const MAX_NODE_TEXTURES: usize = 4096;
const MAX_NODE_MATERIALS: usize = 65_536;
const MAX_NODE_OBJECTS: usize = 1_000_000;
const WORLD_NODE_REF_BYTES: usize = 32 + 12 + 12;
const NODE_TEXTURE_BYTES: usize = 32 + 1;
const NODE_MATERIAL_MIN_BYTES: usize = 16 + 4 + 4 + 4 + 4 + 1 + 1 + 1 + 1 + 1;
const NODE_OBJECT_BYTES: usize = 4 + 4 + 64 + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum CompiledWorldError {
    #[error("the compiled world payload ends early")]
    Truncated,
    #[error("the compiled world payload has bytes after its end")]
    TrailingBytes,
    #[error("the compiled world has more items than the payload format allows")]
    TooLarge,
    #[error("a string in the compiled world payload is too long or not UTF-8")]
    BadString,
    #[error("the compiled world payload has a value that isn't finite")]
    NotFinite,
    #[error("the compiled world payload has an unknown enum tag")]
    BadTag,
    #[error("the compiled world payload refers to an item that doesn't exist")]
    BadReference,
    #[error("the compiled world payload has a flag that isn't 0 or 1")]
    BadFlag,
    #[error("the compiled world payload has an invalid tangent frame")]
    BadFrame,
    #[error("the compiled world payload has inverted bounds")]
    BadBounds,
}

impl From<PayloadError> for CompiledWorldError {
    fn from(error: PayloadError) -> Self {
        match error {
            PayloadError::Truncated => Self::Truncated,
            PayloadError::TrailingBytes => Self::TrailingBytes,
            PayloadError::TooLarge => Self::TooLarge,
            PayloadError::BadName => Self::BadString,
            PayloadError::NotFinite => Self::NotFinite,
            PayloadError::BadFrame => Self::BadFrame,
            PayloadError::BadReference => Self::BadReference,
            PayloadError::BadFlag => Self::BadFlag,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorldNodeRef {
    pub key: ProductKey,
    pub bounds_min: [f32; 3],
    pub bounds_max: [f32; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledWorld {
    pub nodes: Vec<WorldNodeRef>,
}

impl CompiledWorld {
    pub fn to_bytes(&self) -> Result<Vec<u8>, CompiledWorldError> {
        let mut writer = Writer(Vec::new());
        writer.count(self.nodes.len(), MAX_COMPILED_NODES)?;
        for node in &self.nodes {
            check_bounds(node.bounds_min, node.bounds_max)?;
            writer.key(node.key);
            writer.floats(&node.bounds_min)?;
            writer.floats(&node.bounds_max)?;
        }
        Ok(writer.0)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CompiledWorldError> {
        let mut reader = Reader { bytes: LeBytes(bytes) };
        let node_count = reader.count(MAX_COMPILED_NODES)?;
        reader.check_remaining(node_count, WORLD_NODE_REF_BYTES)?;
        let mut nodes = Vec::with_capacity(node_count);
        for _ in 0..node_count {
            let key = reader.key()?;
            let bounds_min = reader.floats()?;
            let bounds_max = reader.floats()?;
            check_bounds(bounds_min, bounds_max)?;
            nodes.push(WorldNodeRef { key, bounds_min, bounds_max });
        }
        reader.finish()?;
        Ok(Self { nodes })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeTexture {
    pub key: ProductKey,
    pub kind: TextureKind,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeMaterial {
    pub base_color: [f32; 4],
    pub metallic: f32,
    pub roughness: f32,
    pub normal_scale: f32,
    pub occlusion_strength: f32,
    pub alpha_mode: AlphaMode,
    pub base_color_texture: Option<u32>,
    pub normal_texture: Option<u32>,
    pub roughness_metallic_texture: Option<u32>,
    pub occlusion_texture: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NodeObject {
    pub mesh: u32,
    pub material: u32,
    pub transform: Mat4,
    pub mirrored: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledWorldNode {
    pub meshes: Vec<CompiledMesh>,
    pub textures: Vec<NodeTexture>,
    pub materials: Vec<NodeMaterial>,
    pub objects: Vec<NodeObject>,
}

impl CompiledWorldNode {
    pub fn to_bytes(&self) -> Result<Vec<u8>, CompiledWorldError> {
        let mut writer = Writer(Vec::new());
        writer.count(self.textures.len(), MAX_NODE_TEXTURES)?;
        for texture in &self.textures {
            writer.key(texture.key);
            writer.u8(texture_kind_tag(texture.kind));
        }
        writer.count(self.materials.len(), MAX_NODE_MATERIALS)?;
        for material in &self.materials {
            writer.floats(&material.base_color)?;
            writer.floats(&[
                material.metallic,
                material.roughness,
                material.normal_scale,
                material.occlusion_strength,
            ])?;
            writer.alpha_mode(material.alpha_mode)?;
            writer.texture_ref(material.base_color_texture, self.textures.len())?;
            writer.texture_ref(material.normal_texture, self.textures.len())?;
            writer.texture_ref(material.roughness_metallic_texture, self.textures.len())?;
            writer.texture_ref(material.occlusion_texture, self.textures.len())?;
        }
        writer.u32(u32::try_from(self.meshes.len()).map_err(|_| CompiledWorldError::TooLarge)?);
        for mesh in &self.meshes {
            write_mesh(&mut writer.0, mesh)?;
        }
        writer.count(self.objects.len(), MAX_NODE_OBJECTS)?;
        for object in &self.objects {
            check_ref(object.mesh, self.meshes.len())?;
            check_ref(object.material, self.materials.len())?;
            writer.u32(object.mesh);
            writer.u32(object.material);
            writer.floats(&object.transform.to_cols_array())?;
            writer.u8(u8::from(object.mirrored));
        }
        Ok(writer.0)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CompiledWorldError> {
        let mut reader = Reader { bytes: LeBytes(bytes) };
        let texture_count = reader.count(MAX_NODE_TEXTURES)?;
        reader.check_remaining(texture_count, NODE_TEXTURE_BYTES)?;
        let mut textures = Vec::with_capacity(texture_count);
        for _ in 0..texture_count {
            let key = reader.key()?;
            let kind = texture_kind_from_tag(reader.u8()?)?;
            textures.push(NodeTexture { key, kind });
        }
        let material_count = reader.count(MAX_NODE_MATERIALS)?;
        reader.check_remaining(material_count, NODE_MATERIAL_MIN_BYTES)?;
        let mut materials = Vec::with_capacity(material_count);
        for _ in 0..material_count {
            let base_color = reader.floats()?;
            let [metallic, roughness, normal_scale, occlusion_strength] = reader.floats()?;
            let alpha_mode = reader.alpha_mode()?;
            let base_color_texture = reader.texture_ref(textures.len())?;
            let normal_texture = reader.texture_ref(textures.len())?;
            let roughness_metallic_texture = reader.texture_ref(textures.len())?;
            let occlusion_texture = reader.texture_ref(textures.len())?;
            materials.push(NodeMaterial {
                base_color,
                metallic,
                roughness,
                normal_scale,
                occlusion_strength,
                alpha_mode,
                base_color_texture,
                normal_texture,
                roughness_metallic_texture,
                occlusion_texture,
            });
        }
        let mesh_count =
            usize::try_from(reader.u32()?).map_err(|_| CompiledWorldError::TooLarge)?;
        let mut meshes = Vec::new();
        let mut vertices = 0;
        let mut indices = 0;
        for _ in 0..mesh_count {
            meshes.push(read_mesh(
                &mut reader.bytes,
                &mut vertices,
                &mut indices,
                materials.len(),
            )?);
        }
        let object_count = reader.count(MAX_NODE_OBJECTS)?;
        reader.check_remaining(object_count, NODE_OBJECT_BYTES)?;
        let mut objects = Vec::with_capacity(object_count);
        for _ in 0..object_count {
            let mesh = reader.u32()?;
            let material = reader.u32()?;
            check_ref(mesh, meshes.len())?;
            check_ref(material, materials.len())?;
            let transform = Mat4::from_cols_array(&reader.floats()?);
            let mirrored = reader.flag()?;
            objects.push(NodeObject { mesh, material, transform, mirrored });
        }
        reader.finish()?;
        Ok(Self { meshes, textures, materials, objects })
    }
}

struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn key(&mut self, key: ProductKey) {
        self.0.extend_from_slice(key.as_bytes());
    }

    fn count(&mut self, count: usize, max: usize) -> Result<(), CompiledWorldError> {
        if count > max {
            return Err(CompiledWorldError::TooLarge);
        }
        self.u32(u32::try_from(count).map_err(|_| CompiledWorldError::TooLarge)?);
        Ok(())
    }

    fn floats(&mut self, values: &[f32]) -> Result<(), CompiledWorldError> {
        for &value in values {
            if !value.is_finite() {
                return Err(CompiledWorldError::NotFinite);
            }
            self.0.extend_from_slice(&value.to_le_bytes());
        }
        Ok(())
    }

    fn option<T>(
        &mut self,
        value: Option<T>,
        write: impl FnOnce(&mut Self, T) -> Result<(), CompiledWorldError>,
    ) -> Result<(), CompiledWorldError> {
        match value {
            None => {
                self.u8(0);
                Ok(())
            }
            Some(value) => {
                self.u8(1);
                write(self, value)
            }
        }
    }

    fn alpha_mode(&mut self, mode: AlphaMode) -> Result<(), CompiledWorldError> {
        match mode {
            AlphaMode::Opaque => {
                self.u8(0);
                Ok(())
            }
            AlphaMode::Mask { cutoff } => {
                self.u8(1);
                self.floats(&[cutoff])
            }
            AlphaMode::Blend => {
                self.u8(2);
                Ok(())
            }
        }
    }

    fn texture_ref(
        &mut self,
        index: Option<u32>,
        texture_count: usize,
    ) -> Result<(), CompiledWorldError> {
        self.option(index, |writer, index| {
            check_ref(index, texture_count)?;
            writer.u32(index);
            Ok(())
        })
    }
}

struct Reader<'a> {
    bytes: LeBytes<'a>,
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8, CompiledWorldError> {
        self.bytes.u8().ok_or(CompiledWorldError::Truncated)
    }

    fn u32(&mut self) -> Result<u32, CompiledWorldError> {
        self.bytes.u32().ok_or(CompiledWorldError::Truncated)
    }

    fn key(&mut self) -> Result<ProductKey, CompiledWorldError> {
        self.bytes.array().map(ProductKey::from_bytes).ok_or(CompiledWorldError::Truncated)
    }

    fn flag(&mut self) -> Result<bool, CompiledWorldError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CompiledWorldError::BadFlag),
        }
    }

    fn count(&mut self, max: usize) -> Result<usize, CompiledWorldError> {
        usize::try_from(self.u32()?)
            .ok()
            .filter(|&count| count <= max)
            .ok_or(CompiledWorldError::TooLarge)
    }

    fn check_remaining(&self, count: usize, item_bytes: usize) -> Result<(), CompiledWorldError> {
        let needed = count.checked_mul(item_bytes).ok_or(CompiledWorldError::Truncated)?;
        if needed > self.bytes.len() {
            return Err(CompiledWorldError::Truncated);
        }
        Ok(())
    }

    fn floats<const N: usize>(&mut self) -> Result<[f32; N], CompiledWorldError> {
        let mut values = [0.0; N];
        for value in &mut values {
            *value = self.bytes.f32().ok_or(CompiledWorldError::Truncated)?;
            if !value.is_finite() {
                return Err(CompiledWorldError::NotFinite);
            }
        }
        Ok(values)
    }

    fn option<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, CompiledWorldError>,
    ) -> Result<Option<T>, CompiledWorldError> {
        if self.flag()? { read(self).map(Some) } else { Ok(None) }
    }

    fn alpha_mode(&mut self) -> Result<AlphaMode, CompiledWorldError> {
        match self.u8()? {
            0 => Ok(AlphaMode::Opaque),
            1 => {
                let [cutoff] = self.floats()?;
                Ok(AlphaMode::Mask { cutoff })
            }
            2 => Ok(AlphaMode::Blend),
            _ => Err(CompiledWorldError::BadTag),
        }
    }

    fn texture_ref(&mut self, texture_count: usize) -> Result<Option<u32>, CompiledWorldError> {
        self.option(|reader| {
            let index = reader.u32()?;
            check_ref(index, texture_count)?;
            Ok(index)
        })
    }

    fn finish(self) -> Result<(), CompiledWorldError> {
        if !self.bytes.rest().is_empty() {
            return Err(CompiledWorldError::TrailingBytes);
        }
        Ok(())
    }
}

fn check_bounds(min: [f32; 3], max: [f32; 3]) -> Result<(), CompiledWorldError> {
    if min.iter().zip(max).any(|(&low, high)| low > high) {
        return Err(CompiledWorldError::BadBounds);
    }
    Ok(())
}

fn check_ref(index: u32, len: usize) -> Result<(), CompiledWorldError> {
    if !usize::try_from(index).is_ok_and(|index| index < len) {
        return Err(CompiledWorldError::BadReference);
    }
    Ok(())
}

fn texture_kind_tag(kind: TextureKind) -> u8 {
    match kind {
        TextureKind::BaseColor => 0,
        TextureKind::Normal => 1,
        TextureKind::RoughnessMetallic => 2,
        TextureKind::Occlusion => 3,
    }
}

fn texture_kind_from_tag(tag: u8) -> Result<TextureKind, CompiledWorldError> {
    match tag {
        0 => Ok(TextureKind::BaseColor),
        1 => Ok(TextureKind::Normal),
        2 => Ok(TextureKind::RoughnessMetallic),
        3 => Ok(TextureKind::Occlusion),
        _ => Err(CompiledWorldError::BadTag),
    }
}

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec3};

    use super::*;
    use crate::model::{CompiledPrimitive, TangentFrame, VertexAttributes};

    fn sample_key(seed: u8) -> ProductKey {
        ProductKey::from_bytes([seed; 32])
    }

    fn sample_mesh() -> CompiledMesh {
        let frame =
            TangentFrame::encode([0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]).expect("unit frame");
        CompiledMesh {
            name: Some("wall".to_owned()),
            primitives: vec![CompiledPrimitive {
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                attributes: vec![
                    VertexAttributes { frame, uv: [0.0, 0.0] },
                    VertexAttributes { frame, uv: [1.0, 0.0] },
                    VertexAttributes { frame, uv: [0.0, 1.0] },
                ],
                indices: vec![0, 1, 2],
                material: Some(0),
            }],
            min: [0.0, 0.0, 0.0],
            max: [1.0, 1.0, 0.0],
        }
    }

    fn sample_node() -> CompiledWorldNode {
        CompiledWorldNode {
            meshes: vec![sample_mesh()],
            textures: vec![
                NodeTexture { key: sample_key(1), kind: TextureKind::BaseColor },
                NodeTexture { key: sample_key(2), kind: TextureKind::Normal },
                NodeTexture { key: sample_key(3), kind: TextureKind::RoughnessMetallic },
                NodeTexture { key: sample_key(4), kind: TextureKind::Occlusion },
            ],
            materials: vec![
                NodeMaterial {
                    base_color: [1.0, 0.9, 0.8, 1.0],
                    metallic: 0.25,
                    roughness: 0.6,
                    normal_scale: 0.75,
                    occlusion_strength: 0.85,
                    alpha_mode: AlphaMode::Mask { cutoff: 0.5 },
                    base_color_texture: Some(0),
                    normal_texture: Some(1),
                    roughness_metallic_texture: Some(2),
                    occlusion_texture: Some(3),
                },
                NodeMaterial {
                    base_color: [0.5, 0.5, 0.5, 0.75],
                    metallic: 0.0,
                    roughness: 0.9,
                    normal_scale: 1.0,
                    occlusion_strength: 1.0,
                    alpha_mode: AlphaMode::Blend,
                    base_color_texture: None,
                    normal_texture: None,
                    roughness_metallic_texture: None,
                    occlusion_texture: None,
                },
            ],
            objects: vec![NodeObject {
                mesh: 0,
                material: 0,
                transform: Mat4::from_scale_rotation_translation(
                    Vec3::new(-1.0, 1.0, 1.0),
                    Quat::from_rotation_y(0.5),
                    Vec3::new(2.0, 3.0, 4.0),
                ),
                mirrored: true,
            }],
        }
    }

    #[test]
    fn compiled_world_round_trips_and_rejects_bad_bounds() {
        let world = CompiledWorld {
            nodes: vec![
                WorldNodeRef {
                    key: sample_key(1),
                    bounds_min: [-10.0, 0.0, -5.0],
                    bounds_max: [10.0, 8.0, 5.0],
                },
                WorldNodeRef {
                    key: sample_key(2),
                    bounds_min: [0.0, 0.0, 0.0],
                    bounds_max: [0.0, 0.0, 0.0],
                },
            ],
        };
        let bytes = world.to_bytes().expect("compiled world encodes");
        assert_eq!(CompiledWorld::from_bytes(&bytes), Ok(world));
        for len in 0..bytes.len() {
            assert_eq!(
                CompiledWorld::from_bytes(&bytes[..len]),
                Err(CompiledWorldError::Truncated),
                "len {len}"
            );
        }
        let inverted = CompiledWorld {
            nodes: vec![WorldNodeRef {
                key: sample_key(1),
                bounds_min: [2.0, 0.0, 0.0],
                bounds_max: [1.0, 0.0, 0.0],
            }],
        };
        assert_eq!(inverted.to_bytes(), Err(CompiledWorldError::BadBounds));
        let mut patched = bytes;
        let min_x_offset = 4 + 32;
        patched[min_x_offset..min_x_offset + 4].copy_from_slice(&20.0f32.to_le_bytes());
        assert_eq!(CompiledWorld::from_bytes(&patched), Err(CompiledWorldError::BadBounds));
    }

    #[test]
    fn compiled_world_node_round_trips_and_validates_references() {
        let node = sample_node();
        let bytes = node.to_bytes().expect("compiled world node encodes");
        assert_eq!(CompiledWorldNode::from_bytes(&bytes), Ok(node.clone()));
        for len in 0..bytes.len() {
            assert_eq!(
                CompiledWorldNode::from_bytes(&bytes[..len]),
                Err(CompiledWorldError::Truncated),
                "len {len}"
            );
        }

        let mut bad_tex_ref = node.clone();
        bad_tex_ref.materials[0].base_color_texture = Some(4);
        assert_eq!(bad_tex_ref.to_bytes(), Err(CompiledWorldError::BadReference));

        let mut bad_mesh_ref = node.clone();
        bad_mesh_ref.objects[0].mesh = 1;
        assert_eq!(bad_mesh_ref.to_bytes(), Err(CompiledWorldError::BadReference));

        let mut bad_mat_ref = node.clone();
        bad_mat_ref.objects[0].material = 2;
        assert_eq!(bad_mat_ref.to_bytes(), Err(CompiledWorldError::BadReference));

        let mut bad_transform = node;
        bad_transform.objects[0].transform = Mat4::from_cols_array(&[f32::NAN; 16]);
        assert_eq!(bad_transform.to_bytes(), Err(CompiledWorldError::NotFinite));

        let mut bad_tex_tag = bytes.clone();
        let first_texture_kind = 4 + 32;
        bad_tex_tag[first_texture_kind] = 9;
        assert_eq!(CompiledWorldNode::from_bytes(&bad_tex_tag), Err(CompiledWorldError::BadTag));

        let mut bad_decode_mesh_ref = bytes.clone();
        let object_start = bad_decode_mesh_ref.len() - NODE_OBJECT_BYTES;
        bad_decode_mesh_ref[object_start..object_start + 4].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(
            CompiledWorldNode::from_bytes(&bad_decode_mesh_ref),
            Err(CompiledWorldError::BadReference)
        );

        let mut bad_decode_mat_ref = bytes.clone();
        let object_mat = bad_decode_mat_ref.len() - NODE_OBJECT_BYTES + 4;
        bad_decode_mat_ref[object_mat..object_mat + 4].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(
            CompiledWorldNode::from_bytes(&bad_decode_mat_ref),
            Err(CompiledWorldError::BadReference)
        );

        let mut bad_decode_transform = bytes;
        let object_transform = bad_decode_transform.len() - NODE_OBJECT_BYTES + 8;
        bad_decode_transform[object_transform..object_transform + 4]
            .copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert_eq!(
            CompiledWorldNode::from_bytes(&bad_decode_transform),
            Err(CompiledWorldError::NotFinite)
        );
    }
}
