use glam::Mat4;
use thiserror::Error;

use super::{MapLight, MapStart};
use crate::{
    cache::ProductKey,
    le_bytes::LeBytes,
    material::AlphaMode,
    model::{CompiledMesh, PayloadError, read_mesh, write_mesh},
    texture::TextureKind,
};

pub const MAP_COMPILER_VERSION: u32 = 3;
const MAX_COMPILED_VIEWS: usize = 64;
const MAX_COMPILED_FAILURES: usize = 256;
const MAX_COMPILED_NODES: usize = 4096;
const MAX_NODE_TEXTURES: usize = 4096;
const MAX_NODE_MATERIALS: usize = 65_536;
const MAX_NODE_OBJECTS: usize = 1_000_000;
const MAX_STRING_BYTES: usize = 4096;
const WORLD_NODE_REF_BYTES: usize = 32 + 12 + 12;
const NODE_TEXTURE_BYTES: usize = 32 + 1;
const NODE_MATERIAL_MIN_BYTES: usize = 16 + 4 + 4 + 4 + 4 + 1 + 1 + 1 + 1 + 1;
const NODE_OBJECT_BYTES: usize = 4 + 4 + 64 + 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum CompiledMapError {
    #[error("the compiled map payload ends early")]
    Truncated,
    #[error("the compiled map payload has bytes after its end")]
    TrailingBytes,
    #[error("the compiled map has more items than the payload format allows")]
    TooLarge,
    #[error("a string in the compiled map payload is too long or not UTF-8")]
    BadString,
    #[error("the compiled map payload has a value that isn't finite")]
    NotFinite,
    #[error("the compiled map payload has an unknown enum tag")]
    BadTag,
    #[error("the compiled map payload refers to an item that doesn't exist")]
    BadReference,
    #[error("the compiled map payload has a flag that isn't 0 or 1")]
    BadFlag,
    #[error("the compiled map payload has an invalid tangent frame")]
    BadFrame,
    #[error("the compiled map payload has inverted bounds")]
    BadBounds,
}

impl From<PayloadError> for CompiledMapError {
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

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledView {
    pub name: String,
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub fov_degrees: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledMap {
    pub world: ProductKey,
    pub light: Option<MapLight>,
    pub ev100: Option<f32>,
    pub start: Option<MapStart>,
    pub views: Vec<CompiledView>,
    pub failures: Vec<String>,
}

impl CompiledMap {
    pub fn to_bytes(&self) -> Result<Vec<u8>, CompiledMapError> {
        let mut writer = Writer(Vec::new());
        writer.key(self.world);
        writer.option(self.light, |writer, light| {
            writer.floats(&[light.illuminance])?;
            writer.floats(&light.direction)?;
            writer.floats(&light.color)
        })?;
        writer.option(self.ev100, |writer, ev100| writer.floats(&[ev100]))?;
        writer.option(self.start, |writer, start| {
            writer.floats(&start.position)?;
            writer.floats(&start.look_at)
        })?;
        writer.count(self.views.len(), MAX_COMPILED_VIEWS)?;
        for view in &self.views {
            writer.string(&view.name)?;
            writer.floats(&view.position)?;
            writer.floats(&view.forward)?;
            writer.option(view.fov_degrees, |writer, fov| writer.floats(&[fov]))?;
        }
        writer.count(self.failures.len(), MAX_COMPILED_FAILURES)?;
        for failure in &self.failures {
            writer.string(failure)?;
        }
        Ok(writer.0)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CompiledMapError> {
        let mut reader = Reader { bytes: LeBytes(bytes) };
        let world = reader.key()?;
        let light = reader.option(|reader| {
            let [illuminance] = reader.floats()?;
            let direction = reader.floats()?;
            let color = reader.floats()?;
            Ok(MapLight { illuminance, direction, color })
        })?;
        let ev100 = reader.option(|reader| {
            let [value] = reader.floats()?;
            Ok(value)
        })?;
        let start = reader.option(|reader| {
            let position = reader.floats()?;
            let look_at = reader.floats()?;
            Ok(MapStart { position, look_at })
        })?;
        let view_count = reader.count(MAX_COMPILED_VIEWS)?;
        let mut views = Vec::new();
        for _ in 0..view_count {
            let name = reader.string()?;
            let position = reader.floats()?;
            let forward = reader.floats()?;
            let fov_degrees = reader.option(|reader| {
                let [value] = reader.floats()?;
                Ok(value)
            })?;
            views.push(CompiledView { name, position, forward, fov_degrees });
        }
        let failure_count = reader.count(MAX_COMPILED_FAILURES)?;
        let mut failures = Vec::new();
        for _ in 0..failure_count {
            failures.push(reader.string()?);
        }
        reader.finish()?;
        Ok(Self { world, light, ev100, start, views, failures })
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
    pub fn to_bytes(&self) -> Result<Vec<u8>, CompiledMapError> {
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

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CompiledMapError> {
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
    pub fn to_bytes(&self) -> Result<Vec<u8>, CompiledMapError> {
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
        writer.u32(u32::try_from(self.meshes.len()).map_err(|_| CompiledMapError::TooLarge)?);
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

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CompiledMapError> {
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
        let mesh_count = usize::try_from(reader.u32()?).map_err(|_| CompiledMapError::TooLarge)?;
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

    fn count(&mut self, count: usize, max: usize) -> Result<(), CompiledMapError> {
        if count > max {
            return Err(CompiledMapError::TooLarge);
        }
        self.u32(u32::try_from(count).map_err(|_| CompiledMapError::TooLarge)?);
        Ok(())
    }

    fn floats(&mut self, values: &[f32]) -> Result<(), CompiledMapError> {
        for &value in values {
            if !value.is_finite() {
                return Err(CompiledMapError::NotFinite);
            }
            self.0.extend_from_slice(&value.to_le_bytes());
        }
        Ok(())
    }

    fn string(&mut self, text: &str) -> Result<(), CompiledMapError> {
        if text.len() > MAX_STRING_BYTES {
            return Err(CompiledMapError::BadString);
        }
        self.u32(u32::try_from(text.len()).map_err(|_| CompiledMapError::BadString)?);
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }

    fn option<T>(
        &mut self,
        value: Option<T>,
        write: impl FnOnce(&mut Self, T) -> Result<(), CompiledMapError>,
    ) -> Result<(), CompiledMapError> {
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

    fn alpha_mode(&mut self, mode: AlphaMode) -> Result<(), CompiledMapError> {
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
    ) -> Result<(), CompiledMapError> {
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
    fn u8(&mut self) -> Result<u8, CompiledMapError> {
        self.bytes.u8().ok_or(CompiledMapError::Truncated)
    }

    fn u32(&mut self) -> Result<u32, CompiledMapError> {
        self.bytes.u32().ok_or(CompiledMapError::Truncated)
    }

    fn key(&mut self) -> Result<ProductKey, CompiledMapError> {
        self.bytes.array().map(ProductKey::from_bytes).ok_or(CompiledMapError::Truncated)
    }

    fn flag(&mut self) -> Result<bool, CompiledMapError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CompiledMapError::BadFlag),
        }
    }

    fn count(&mut self, max: usize) -> Result<usize, CompiledMapError> {
        usize::try_from(self.u32()?)
            .ok()
            .filter(|&count| count <= max)
            .ok_or(CompiledMapError::TooLarge)
    }

    fn check_remaining(&self, count: usize, item_bytes: usize) -> Result<(), CompiledMapError> {
        let needed = count.checked_mul(item_bytes).ok_or(CompiledMapError::Truncated)?;
        if needed > self.bytes.len() {
            return Err(CompiledMapError::Truncated);
        }
        Ok(())
    }

    fn floats<const N: usize>(&mut self) -> Result<[f32; N], CompiledMapError> {
        let mut values = [0.0; N];
        for value in &mut values {
            *value = self.bytes.f32().ok_or(CompiledMapError::Truncated)?;
            if !value.is_finite() {
                return Err(CompiledMapError::NotFinite);
            }
        }
        Ok(values)
    }

    fn string(&mut self) -> Result<String, CompiledMapError> {
        let length = usize::try_from(self.u32()?)
            .ok()
            .filter(|&length| length <= MAX_STRING_BYTES)
            .ok_or(CompiledMapError::BadString)?;
        if length > self.bytes.len() {
            return Err(CompiledMapError::Truncated);
        }
        let mut text = Vec::with_capacity(length);
        for _ in 0..length {
            text.push(self.u8()?);
        }
        String::from_utf8(text).map_err(|_| CompiledMapError::BadString)
    }

    fn option<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, CompiledMapError>,
    ) -> Result<Option<T>, CompiledMapError> {
        if self.flag()? { read(self).map(Some) } else { Ok(None) }
    }

    fn alpha_mode(&mut self) -> Result<AlphaMode, CompiledMapError> {
        match self.u8()? {
            0 => Ok(AlphaMode::Opaque),
            1 => {
                let [cutoff] = self.floats()?;
                Ok(AlphaMode::Mask { cutoff })
            }
            2 => Ok(AlphaMode::Blend),
            _ => Err(CompiledMapError::BadTag),
        }
    }

    fn texture_ref(&mut self, texture_count: usize) -> Result<Option<u32>, CompiledMapError> {
        self.option(|reader| {
            let index = reader.u32()?;
            check_ref(index, texture_count)?;
            Ok(index)
        })
    }

    fn finish(self) -> Result<(), CompiledMapError> {
        if !self.bytes.rest().is_empty() {
            return Err(CompiledMapError::TrailingBytes);
        }
        Ok(())
    }
}

fn check_bounds(min: [f32; 3], max: [f32; 3]) -> Result<(), CompiledMapError> {
    if min.iter().zip(max).any(|(&low, high)| low > high) {
        return Err(CompiledMapError::BadBounds);
    }
    Ok(())
}

fn check_ref(index: u32, len: usize) -> Result<(), CompiledMapError> {
    if !usize::try_from(index).is_ok_and(|index| index < len) {
        return Err(CompiledMapError::BadReference);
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

fn texture_kind_from_tag(tag: u8) -> Result<TextureKind, CompiledMapError> {
    match tag {
        0 => Ok(TextureKind::BaseColor),
        1 => Ok(TextureKind::Normal),
        2 => Ok(TextureKind::RoughnessMetallic),
        3 => Ok(TextureKind::Occlusion),
        _ => Err(CompiledMapError::BadTag),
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
    fn compiled_map_round_trips_and_rejects_truncations() {
        let map = CompiledMap {
            world: sample_key(7),
            light: Some(MapLight {
                illuminance: 100_000.0,
                direction: [0.3, -1.0, 0.2],
                color: [1.0, 0.95, 0.9],
            }),
            ev100: Some(14.0),
            start: Some(MapStart { position: [0.0, 1.7, 5.0], look_at: [0.0, 1.7, 0.0] }),
            views: vec![
                CompiledView {
                    name: "courtyard".to_owned(),
                    position: [1.0, 2.0, 3.0],
                    forward: [0.0, 0.0, -1.0],
                    fov_degrees: Some(60.0),
                },
                CompiledView {
                    name: "balcony".to_owned(),
                    position: [4.0, 5.0, 6.0],
                    forward: [1.0, 0.0, 0.0],
                    fov_degrees: None,
                },
            ],
            failures: vec!["missing.gltf: not found".to_owned()],
        };
        let bytes = map.to_bytes().expect("compiled map encodes");
        assert_eq!(CompiledMap::from_bytes(&bytes), Ok(map));
        for len in 0..bytes.len() {
            assert_eq!(
                CompiledMap::from_bytes(&bytes[..len]),
                Err(CompiledMapError::Truncated),
                "len {len}"
            );
        }
        let mut with_trailing = bytes;
        with_trailing.push(0);
        assert_eq!(CompiledMap::from_bytes(&with_trailing), Err(CompiledMapError::TrailingBytes));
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
                Err(CompiledMapError::Truncated),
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
        assert_eq!(inverted.to_bytes(), Err(CompiledMapError::BadBounds));
        let mut patched = bytes;
        let min_x_offset = 4 + 32;
        patched[min_x_offset..min_x_offset + 4].copy_from_slice(&20.0f32.to_le_bytes());
        assert_eq!(CompiledWorld::from_bytes(&patched), Err(CompiledMapError::BadBounds));
    }

    #[test]
    fn compiled_world_node_round_trips_and_validates_references() {
        let node = sample_node();
        let bytes = node.to_bytes().expect("compiled world node encodes");
        assert_eq!(CompiledWorldNode::from_bytes(&bytes), Ok(node.clone()));
        for len in 0..bytes.len() {
            assert_eq!(
                CompiledWorldNode::from_bytes(&bytes[..len]),
                Err(CompiledMapError::Truncated),
                "len {len}"
            );
        }

        let mut bad_tex_ref = node.clone();
        bad_tex_ref.materials[0].base_color_texture = Some(4);
        assert_eq!(bad_tex_ref.to_bytes(), Err(CompiledMapError::BadReference));

        let mut bad_mesh_ref = node.clone();
        bad_mesh_ref.objects[0].mesh = 1;
        assert_eq!(bad_mesh_ref.to_bytes(), Err(CompiledMapError::BadReference));

        let mut bad_mat_ref = node.clone();
        bad_mat_ref.objects[0].material = 2;
        assert_eq!(bad_mat_ref.to_bytes(), Err(CompiledMapError::BadReference));

        let mut bad_transform = node;
        bad_transform.objects[0].transform = Mat4::from_cols_array(&[f32::NAN; 16]);
        assert_eq!(bad_transform.to_bytes(), Err(CompiledMapError::NotFinite));

        let mut bad_tex_tag = bytes.clone();
        let first_texture_kind = 4 + 32;
        bad_tex_tag[first_texture_kind] = 9;
        assert_eq!(CompiledWorldNode::from_bytes(&bad_tex_tag), Err(CompiledMapError::BadTag));

        let mut bad_decode_mesh_ref = bytes.clone();
        let object_start = bad_decode_mesh_ref.len() - NODE_OBJECT_BYTES;
        bad_decode_mesh_ref[object_start..object_start + 4].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(
            CompiledWorldNode::from_bytes(&bad_decode_mesh_ref),
            Err(CompiledMapError::BadReference)
        );

        let mut bad_decode_mat_ref = bytes.clone();
        let object_mat = bad_decode_mat_ref.len() - NODE_OBJECT_BYTES + 4;
        bad_decode_mat_ref[object_mat..object_mat + 4].copy_from_slice(&5u32.to_le_bytes());
        assert_eq!(
            CompiledWorldNode::from_bytes(&bad_decode_mat_ref),
            Err(CompiledMapError::BadReference)
        );

        let mut bad_decode_transform = bytes;
        let object_transform = bad_decode_transform.len() - NODE_OBJECT_BYTES + 8;
        bad_decode_transform[object_transform..object_transform + 4]
            .copy_from_slice(&f32::INFINITY.to_le_bytes());
        assert_eq!(
            CompiledWorldNode::from_bytes(&bad_decode_transform),
            Err(CompiledMapError::NotFinite)
        );
    }
}
