use std::collections::{HashMap, HashSet};

use super::{
    GpuInstance, GpuMaterial, Material, MaterialId, MeshId, SceneChanges, SceneError, Texture,
    TextureFormat, TextureId, VertexAttributes,
};

const INDICES_PER_TRIANGLE: usize = 3;
const NORMAL_FIELD_BITS: u32 = 11;
const NORMAL_FIELD_MASK: u32 = (1 << NORMAL_FIELD_BITS) - 1;

#[derive(Clone, Default)]
pub(crate) struct SceneIndex {
    meshes: HashMap<MeshId, usize>,
    textures: HashMap<TextureId, (u32, TextureFormat)>,
    materials: HashMap<MaterialId, u32>,
    objects: usize,
}

impl SceneIndex {
    pub(crate) fn check(
        &self,
        changes: &SceneChanges,
        limits: &wgpu::Limits,
    ) -> Result<(), SceneError> {
        let max_textures = Texture::MAX_PER_SCENE;
        let total_textures = self
            .textures
            .len()
            .checked_add(changes.textures.len())
            .ok_or(SceneError::TooManyTextures { count: usize::MAX, max: max_textures })?;
        if total_textures > max_textures {
            return Err(SceneError::TooManyTextures { count: total_textures, max: max_textures });
        }

        let mut new_textures = HashMap::with_capacity(changes.textures.len());
        for (id, texture) in &changes.textures {
            if self.textures.contains_key(id) || new_textures.insert(*id, texture.format).is_some()
            {
                return Err(SceneError::DuplicateTexture { texture: id.0 });
            }
            texture
                .checked_bytes(limits.max_texture_dimension_2d)
                .ok_or(SceneError::Texture { texture: id.0 })?;
        }

        let mut new_meshes = HashSet::with_capacity(changes.meshes.len());
        for (id, mesh) in &changes.meshes {
            if self.meshes.contains_key(id) || !new_meshes.insert(*id) {
                return Err(SceneError::DuplicateMesh { mesh: id.0 });
            }
            if mesh.indices.is_empty() || mesh.indices.len() % INDICES_PER_TRIANGLE != 0 {
                return Err(SceneError::Triangles { mesh: id.0 });
            }
            if mesh.attributes.len() != mesh.positions.len() {
                return Err(SceneError::AttributeCount { mesh: id.0 });
            }
            if mesh.indices.iter().any(|&vertex| vertex as usize >= mesh.positions.len()) {
                return Err(SceneError::IndexOutOfRange { mesh: id.0 });
            }
            if !mesh.positions.iter().all(|position| position.iter().all(|value| value.is_finite()))
                || !mesh
                    .attributes
                    .iter()
                    .all(|attribute| attribute.uv.iter().all(|value| value.is_finite()))
            {
                return Err(SceneError::NonFinite { mesh: id.0 });
            }
            if !mesh.attributes.iter().all(|attribute| is_valid_frame(attribute.frame)) {
                return Err(SceneError::Frame { mesh: id.0 });
            }
            if u32::try_from(mesh.indices.len()).is_err() {
                return Err(SceneError::TooLarge { buffer: "index" });
            }
            buffer_size(
                mesh.positions.len(),
                size_of::<[f32; 3]>(),
                "position",
                limits.max_buffer_size,
            )?;
            buffer_size(
                mesh.attributes.len(),
                size_of::<VertexAttributes>(),
                "attribute",
                limits.max_buffer_size,
            )?;
            buffer_size(mesh.indices.len(), size_of::<u32>(), "index", limits.max_buffer_size)?;
        }

        let total_meshes = self
            .meshes
            .len()
            .checked_add(changes.meshes.len())
            .ok_or(SceneError::TooLarge { buffer: "mesh" })?;
        if u32::try_from(total_meshes).is_err() {
            return Err(SceneError::TooLarge { buffer: "mesh" });
        }

        let mut new_materials = HashSet::with_capacity(changes.materials.len());
        let mut added_materials = 0usize;
        for &(id, material) in &changes.materials {
            if !new_materials.insert(id) {
                return Err(SceneError::DuplicateMaterial { material: id.0 });
            }
            if !self.materials.contains_key(&id) {
                added_materials = added_materials
                    .checked_add(1)
                    .ok_or(SceneError::TooLarge { buffer: "material" })?;
            }
            if !material.is_valid() {
                return Err(SceneError::Material { material: id.0 });
            }
            if !material_textures_valid(&material, self, &new_textures) {
                return Err(SceneError::MaterialTexture { material: id.0 });
            }
        }

        let total_materials = self
            .materials
            .len()
            .checked_add(added_materials)
            .ok_or(SceneError::TooLarge { buffer: "material" })?;
        if u32::try_from(total_materials).is_err() {
            return Err(SceneError::TooLarge { buffer: "material" });
        }
        buffer_size(
            total_materials.max(1),
            size_of::<GpuMaterial>(),
            "material",
            limits.max_storage_buffer_binding_size,
        )?;

        for (index, object) in changes.objects.iter().enumerate() {
            let has_mesh =
                self.meshes.contains_key(&object.mesh) || new_meshes.contains(&object.mesh);
            let has_material = self.materials.contains_key(&object.material)
                || new_materials.contains(&object.material);
            if !has_mesh || !has_material {
                return Err(SceneError::MissingReference { object: index });
            }
            let determinant = object.transform.matrix3.determinant();
            if !object.transform.is_finite() || determinant == 0.0 || !determinant.is_finite() {
                return Err(SceneError::Transform { object: index });
            }
        }

        let total_objects = self
            .objects
            .checked_add(changes.objects.len())
            .ok_or(SceneError::TooLarge { buffer: "instance" })?;
        if u32::try_from(total_objects).is_err() {
            return Err(SceneError::TooLarge { buffer: "instance" });
        }
        buffer_size(
            total_objects.max(1),
            size_of::<GpuInstance>(),
            "instance",
            limits.max_storage_buffer_binding_size,
        )?;

        Ok(())
    }

    pub(crate) fn commit(&mut self, changes: &SceneChanges) -> Committed {
        for (id, _) in &changes.meshes {
            let position = self.meshes.len();
            self.meshes.insert(*id, position);
        }
        for (id, texture) in &changes.textures {
            let slot = u32::try_from(self.textures.len()).unwrap_or(u32::MAX).saturating_add(1);
            self.textures.insert(*id, (slot, texture.format));
        }
        let mut materials = Vec::with_capacity(changes.materials.len());
        for &(id, material) in &changes.materials {
            let position = match self.materials.get(&id) {
                Some(&position) => position,
                None => {
                    let position = u32::try_from(self.materials.len()).unwrap_or(u32::MAX);
                    self.materials.insert(id, position);
                    position
                }
            };
            materials.push((position, material));
        }
        let mut objects = Vec::with_capacity(changes.objects.len());
        for object in &changes.objects {
            let mesh = self.meshes.get(&object.mesh).copied().unwrap_or(0);
            let material = self.materials.get(&object.material).copied().unwrap_or(0);
            objects.push((mesh, material));
        }
        self.objects = self.objects.saturating_add(changes.objects.len());
        Committed { materials, objects }
    }

    pub(crate) fn texture_slot(&self, texture: Option<TextureId>) -> u32 {
        texture.and_then(|id| self.textures.get(&id).map(|&(slot, _)| slot)).unwrap_or(0)
    }

    fn texture_format(
        &self,
        new_textures: &HashMap<TextureId, TextureFormat>,
        id: TextureId,
    ) -> Option<TextureFormat> {
        self.textures.get(&id).map(|&(_, format)| format).or_else(|| new_textures.get(&id).copied())
    }
}

pub(crate) struct Committed {
    pub(crate) materials: Vec<(u32, Material)>,
    pub(crate) objects: Vec<(usize, u32)>,
}

fn material_textures_valid(
    material: &Material,
    index: &SceneIndex,
    new_textures: &HashMap<TextureId, TextureFormat>,
) -> bool {
    texture_matches(index, new_textures, material.base_color_texture, TextureFormat::Bc7Srgb)
        && texture_matches(index, new_textures, material.normal_texture, TextureFormat::Bc5)
        && texture_matches(
            index,
            new_textures,
            material.roughness_metallic_texture,
            TextureFormat::Bc5,
        )
        && texture_matches(index, new_textures, material.occlusion_texture, TextureFormat::Bc4)
}

fn texture_matches(
    index: &SceneIndex,
    new_textures: &HashMap<TextureId, TextureFormat>,
    texture: Option<TextureId>,
    format: TextureFormat,
) -> bool {
    texture.is_none_or(|id| index.texture_format(new_textures, id) == Some(format))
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
