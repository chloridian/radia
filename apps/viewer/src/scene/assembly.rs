use std::collections::{HashMap, HashSet};

use assets::{
    AlphaMode, BlockFormat, CompiledLevel, CompiledModel, CompiledPrimitive, CompiledTexture,
    CompiledWorldNode, Material as AssetMaterial, MaterialTextures, ModelImport, NodeMaterial,
    NodeTexture, ProductKey, TextureJob,
};
use glam::{Mat4, Vec3};
use render::{
    Material, MaterialId, Mesh, MeshId, Mobility, SceneChanges, SceneObject, Texture,
    TextureFormat, TextureId, TextureLevel, VertexAttributes,
};
use thiserror::Error;
use world::{MaterialKey, MeshKey, Model, Transform, TransformError, World};

#[derive(Debug, Default)]
pub struct SceneAssembly {
    next_mesh: u32,
    next_material: u32,
    next_texture: u32,
    textures: HashMap<TextureKey, TextureState>,
    materials: Vec<MaterialEntry>,
    default_material: Option<MaterialId>,
}

impl SceneAssembly {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_model(
        &mut self,
        world: &mut World,
        parts: ModelParts<'_>,
    ) -> Result<ModelChanges, AssemblyError> {
        let mut next_mesh = self.next_mesh;
        let mut next_material = self.next_material;
        let mut next_texture = self.next_texture;
        let mut new_textures = HashMap::new();
        let mut texture_jobs = Vec::new();
        let mut material_slots = Vec::with_capacity(parts.materials.len());
        let mut new_materials = Vec::with_capacity(parts.materials.len());

        for (index, material) in parts.materials.iter().enumerate() {
            if matches!(material.alpha_mode, AlphaMode::Blend) {
                material_slots.push(MaterialSlot::Blend);
                continue;
            }
            let id = next_material_id(&mut next_material)?;
            let slot_textures = parts.material_textures.get(index);
            let base_color = resolve_job(parts.textures, slot_textures.and_then(|t| t.base_color));
            let normal = resolve_job(parts.textures, slot_textures.and_then(|t| t.normal));
            let roughness_metallic =
                resolve_job(parts.textures, slot_textures.and_then(|t| t.roughness_metallic));
            let occlusion = resolve_job(parts.textures, slot_textures.and_then(|t| t.occlusion));

            for job in [&base_color, &normal, &roughness_metallic, &occlusion].into_iter().flatten()
            {
                if register_texture_key(
                    &self.textures,
                    &mut new_textures,
                    &mut next_texture,
                    &TextureKey::Job(job.clone()),
                )? {
                    texture_jobs.push(job.clone());
                }
            }

            let entry = MaterialEntry {
                factors: material_factors(material),
                base_color: base_color.map(TextureKey::Job),
                normal: normal.map(TextureKey::Job),
                roughness_metallic: roughness_metallic.map(TextureKey::Job),
                occlusion: occlusion.map(TextureKey::Job),
            };
            new_materials.push((id, entry));
            material_slots.push(MaterialSlot::Assigned(id));
        }

        let mut default_material = self.default_material;
        let mut created_default_material = None;
        let mut meshes = Vec::new();
        let mut mesh_primitives = Vec::with_capacity(parts.model.meshes.len());

        for mesh in &parts.model.meshes {
            let mut primitives = Vec::with_capacity(mesh.primitives.len());
            for primitive in &mesh.primitives {
                let reference = match primitive.material {
                    None => {
                        let material = match default_material {
                            Some(id) => id,
                            None => {
                                let id = next_material_id(&mut next_material)?;
                                default_material = Some(id);
                                created_default_material = Some(id);
                                id
                            }
                        };
                        let mesh_id = next_mesh_id(&mut next_mesh)?;
                        meshes.push((mesh_id, convert_mesh(primitive)));
                        PrimitiveRef::Draw { mesh: mesh_id, material }
                    }
                    Some(material_index) => match material_slots.get(material_index) {
                        Some(&MaterialSlot::Assigned(material)) => {
                            let mesh_id = next_mesh_id(&mut next_mesh)?;
                            meshes.push((mesh_id, convert_mesh(primitive)));
                            PrimitiveRef::Draw { mesh: mesh_id, material }
                        }
                        Some(&MaterialSlot::Blend) => {
                            PrimitiveRef::Blend { material: material_index }
                        }
                        None => PrimitiveRef::Skipped,
                    },
                };
                primitives.push(reference);
            }
            mesh_primitives.push(primitives);
        }

        self.next_mesh = next_mesh;
        self.next_material = next_material;
        self.next_texture = next_texture;
        self.textures.extend(new_textures);
        self.default_material = default_material;

        let mut materials = Vec::with_capacity(
            new_materials.len() + usize::from(created_default_material.is_some()),
        );
        for (id, entry) in new_materials {
            let resolved = self.resolve(&entry);
            self.materials.push(entry);
            materials.push((id, resolved));
        }
        if let Some(id) = created_default_material {
            let entry = default_material_entry();
            let resolved = self.resolve(&entry);
            self.materials.push(entry);
            materials.push((id, resolved));
        }

        let mut objects = Vec::new();
        let mut skipped = Vec::new();
        let mut reported_blend = HashSet::new();

        for (instance_index, instance) in parts.model.instances.iter().enumerate() {
            let Some(primitives) = mesh_primitives.get(instance.mesh) else {
                continue;
            };
            let transform = match instance_transform(instance.world) {
                Ok(transform) => transform,
                Err(error) => {
                    skipped.push(SkippedObject::Transform { instance: instance_index, error });
                    continue;
                }
            };
            let matrix = transform.matrix();
            for primitive in primitives {
                match *primitive {
                    PrimitiveRef::Draw { mesh, material } => {
                        world.spawn(
                            transform,
                            Model {
                                mesh: MeshKey::new(mesh.0),
                                material: MaterialKey::new(material.0),
                            },
                        );
                        objects.push(SceneObject {
                            transform: matrix,
                            mesh,
                            material,
                            ground: false,
                            mobility: Mobility::Static,
                        });
                    }
                    PrimitiveRef::Blend { material } => {
                        if reported_blend.insert(material) {
                            skipped.push(SkippedObject::Blend { material });
                        }
                    }
                    PrimitiveRef::Skipped => {}
                }
            }
        }

        Ok(ModelChanges {
            changes: SceneChanges { meshes, textures: Vec::new(), materials, objects },
            texture_jobs,
            skipped,
        })
    }

    pub fn add_world_node(
        &mut self,
        world: &mut World,
        node: &CompiledWorldNode,
    ) -> Result<(SceneChanges, Vec<ProductKey>), AssemblyError> {
        let mut next_mesh = self.next_mesh;
        let mut next_material = self.next_material;
        let mut next_texture = self.next_texture;
        let mut new_textures = HashMap::new();
        let mut texture_keys = Vec::new();
        let mut material_slots = Vec::with_capacity(node.materials.len());
        let mut new_materials = Vec::with_capacity(node.materials.len());

        for material in &node.materials {
            if matches!(material.alpha_mode, AlphaMode::Blend) {
                material_slots.push(MaterialSlot::Blend);
                continue;
            }
            let id = next_material_id(&mut next_material)?;
            let base_color = resolve_node_texture(&node.textures, material.base_color_texture);
            let normal = resolve_node_texture(&node.textures, material.normal_texture);
            let roughness_metallic =
                resolve_node_texture(&node.textures, material.roughness_metallic_texture);
            let occlusion = resolve_node_texture(&node.textures, material.occlusion_texture);

            for &key in
                [&base_color, &normal, &roughness_metallic, &occlusion].into_iter().flatten()
            {
                if register_texture_key(
                    &self.textures,
                    &mut new_textures,
                    &mut next_texture,
                    &TextureKey::Cached(key),
                )? {
                    texture_keys.push(key);
                }
            }

            let entry = MaterialEntry {
                factors: node_material_factors(material),
                base_color: base_color.map(TextureKey::Cached),
                normal: normal.map(TextureKey::Cached),
                roughness_metallic: roughness_metallic.map(TextureKey::Cached),
                occlusion: occlusion.map(TextureKey::Cached),
            };
            new_materials.push((id, entry));
            material_slots.push(MaterialSlot::Assigned(id));
        }

        let mut meshes = Vec::new();
        let mut mesh_primitives = Vec::with_capacity(node.meshes.len());
        for mesh in &node.meshes {
            let mut primitive_ids = Vec::with_capacity(mesh.primitives.len());
            for primitive in &mesh.primitives {
                let mesh_id = next_mesh_id(&mut next_mesh)?;
                meshes.push((mesh_id, convert_mesh(primitive)));
                primitive_ids.push(mesh_id);
            }
            mesh_primitives.push(primitive_ids);
        }

        self.next_mesh = next_mesh;
        self.next_material = next_material;
        self.next_texture = next_texture;
        self.textures.extend(new_textures);

        let mut materials = Vec::with_capacity(new_materials.len());
        for (id, entry) in new_materials {
            let resolved = self.resolve(&entry);
            self.materials.push(entry);
            materials.push((id, resolved));
        }

        let mut objects = Vec::new();
        for object in &node.objects {
            let Some(&MaterialSlot::Assigned(material)) =
                usize::try_from(object.material).ok().and_then(|index| material_slots.get(index))
            else {
                continue;
            };
            let Some(primitive_ids) =
                usize::try_from(object.mesh).ok().and_then(|index| mesh_primitives.get(index))
            else {
                continue;
            };
            let Ok(transform) = instance_transform(object.transform) else {
                continue;
            };
            let matrix = transform.matrix();
            for &mesh in primitive_ids {
                world.spawn(
                    transform,
                    Model { mesh: MeshKey::new(mesh.0), material: MaterialKey::new(material.0) },
                );
                objects.push(SceneObject {
                    transform: matrix,
                    mesh,
                    material,
                    ground: false,
                    mobility: Mobility::Static,
                });
            }
        }

        Ok((SceneChanges { meshes, textures: Vec::new(), materials, objects }, texture_keys))
    }

    pub fn add_texture(
        &mut self,
        job: &TextureJob,
        texture: CompiledTexture,
    ) -> Option<SceneChanges> {
        self.add_texture_key(&TextureKey::Job(job.clone()), texture)
    }

    pub fn fail_texture(&mut self, job: &TextureJob) -> SceneChanges {
        self.fail_texture_key(&TextureKey::Job(job.clone()))
    }

    pub fn add_cached_texture(
        &mut self,
        key: ProductKey,
        texture: CompiledTexture,
    ) -> Option<SceneChanges> {
        self.add_texture_key(&TextureKey::Cached(key), texture)
    }

    pub fn fail_cached_texture(&mut self, key: ProductKey) -> SceneChanges {
        self.fail_texture_key(&TextureKey::Cached(key))
    }

    fn add_texture_key(
        &mut self,
        key: &TextureKey,
        texture: CompiledTexture,
    ) -> Option<SceneChanges> {
        let state = self.textures.get_mut(key)?;
        let TextureState::Waiting(id) = *state else {
            return None;
        };
        *state = TextureState::Ready(id);
        let materials = self.resolved_materials_using(key);
        Some(SceneChanges {
            textures: vec![(id, convert_texture(texture))],
            materials,
            ..SceneChanges::default()
        })
    }

    fn fail_texture_key(&mut self, key: &TextureKey) -> SceneChanges {
        let Some(state) = self.textures.get_mut(key) else {
            return SceneChanges::default();
        };
        let was_ready = match *state {
            TextureState::Ready(id) => {
                *state = TextureState::Failed(Some(id));
                true
            }
            TextureState::Waiting(id) => {
                *state = TextureState::Failed(Some(id));
                false
            }
            TextureState::Failed(_) => false,
        };
        if !was_ready {
            return SceneChanges::default();
        }
        SceneChanges { materials: self.resolved_materials_using(key), ..SceneChanges::default() }
    }

    fn resolve(&self, entry: &MaterialEntry) -> Material {
        Material {
            base_color_texture: self.ready_texture(entry.base_color.as_ref()),
            normal_texture: self.ready_texture(entry.normal.as_ref()),
            roughness_metallic_texture: self.ready_texture(entry.roughness_metallic.as_ref()),
            occlusion_texture: self.ready_texture(entry.occlusion.as_ref()),
            ..entry.factors
        }
    }

    fn ready_texture(&self, key: Option<&TextureKey>) -> Option<TextureId> {
        match self.textures.get(key?) {
            Some(&TextureState::Ready(id)) => Some(id),
            _ => None,
        }
    }

    fn resolved_materials_using(&self, key: &TextureKey) -> Vec<(MaterialId, Material)> {
        self.materials
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.uses(key))
            .filter_map(|(index, entry)| {
                u32::try_from(index).ok().map(|id| (MaterialId(id), self.resolve(entry)))
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelParts<'a> {
    pub model: &'a CompiledModel,
    pub materials: &'a [AssetMaterial],
    pub textures: &'a [TextureJob],
    pub material_textures: &'a [MaterialTextures],
}

impl<'a> From<&'a ModelImport> for ModelParts<'a> {
    fn from(import: &'a ModelImport) -> Self {
        Self {
            model: &import.model,
            materials: &import.materials,
            textures: &import.textures,
            material_textures: &import.material_textures,
        }
    }
}

#[derive(Debug)]
pub struct ModelChanges {
    pub changes: SceneChanges,
    pub texture_jobs: Vec<TextureJob>,
    pub skipped: Vec<SkippedObject>,
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum SkippedObject {
    #[error("material {material} uses alpha blending, which isn't drawn yet")]
    Blend { material: usize },
    #[error("instance {instance}: {error}")]
    Transform { instance: usize, error: TransformError },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum AssemblyError {
    #[error("the scene has more meshes, materials or objects than Radia can number")]
    IdsExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TextureKey {
    Job(TextureJob),
    Cached(ProductKey),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextureState {
    Waiting(TextureId),
    Ready(TextureId),
    Failed(Option<TextureId>),
}

#[derive(Debug)]
struct MaterialEntry {
    factors: Material,
    base_color: Option<TextureKey>,
    normal: Option<TextureKey>,
    roughness_metallic: Option<TextureKey>,
    occlusion: Option<TextureKey>,
}

impl MaterialEntry {
    fn uses(&self, key: &TextureKey) -> bool {
        self.base_color.as_ref() == Some(key)
            || self.normal.as_ref() == Some(key)
            || self.roughness_metallic.as_ref() == Some(key)
            || self.occlusion.as_ref() == Some(key)
    }
}

#[derive(Clone, Copy)]
enum MaterialSlot {
    Assigned(MaterialId),
    Blend,
}

#[derive(Clone, Copy)]
enum PrimitiveRef {
    Draw { mesh: MeshId, material: MaterialId },
    Blend { material: usize },
    Skipped,
}

fn next_mesh_id(next_mesh: &mut u32) -> Result<MeshId, AssemblyError> {
    let id = MeshId(*next_mesh);
    *next_mesh = next_mesh.checked_add(1).ok_or(AssemblyError::IdsExhausted)?;
    Ok(id)
}

fn next_material_id(next_material: &mut u32) -> Result<MaterialId, AssemblyError> {
    let id = MaterialId(*next_material);
    *next_material = next_material.checked_add(1).ok_or(AssemblyError::IdsExhausted)?;
    Ok(id)
}

fn register_texture_key(
    existing: &HashMap<TextureKey, TextureState>,
    pending: &mut HashMap<TextureKey, TextureState>,
    next_texture: &mut u32,
    key: &TextureKey,
) -> Result<bool, AssemblyError> {
    if existing.contains_key(key) || pending.contains_key(key) {
        return Ok(false);
    }
    if (*next_texture as usize) >= Texture::MAX_PER_SCENE {
        pending.insert(key.clone(), TextureState::Failed(None));
        return Ok(false);
    }
    let id = TextureId(*next_texture);
    *next_texture = next_texture.checked_add(1).ok_or(AssemblyError::IdsExhausted)?;
    pending.insert(key.clone(), TextureState::Waiting(id));
    Ok(true)
}

fn resolve_job(textures: &[TextureJob], index: Option<usize>) -> Option<TextureJob> {
    textures.get(index?).cloned()
}

fn resolve_node_texture(textures: &[NodeTexture], index: Option<u32>) -> Option<ProductKey> {
    let index = usize::try_from(index?).ok()?;
    textures.get(index).map(|texture| texture.key)
}

fn material_factors(material: &AssetMaterial) -> Material {
    let [r, g, b, _] = material.base_color_factor;
    Material {
        base_color: Vec3::new(clamp_unit(r), clamp_unit(g), clamp_unit(b)),
        metallic: clamp_unit(material.metallic_factor),
        roughness: clamp_roughness(material.roughness_factor),
        normal_scale: finite_or_one(material.normal_scale),
        occlusion_strength: clamp_unit(material.occlusion_strength),
        base_color_texture: None,
        normal_texture: None,
        roughness_metallic_texture: None,
        occlusion_texture: None,
    }
}

fn node_material_factors(material: &NodeMaterial) -> Material {
    let [r, g, b, _] = material.base_color;
    Material {
        base_color: Vec3::new(clamp_unit(r), clamp_unit(g), clamp_unit(b)),
        metallic: clamp_unit(material.metallic),
        roughness: clamp_roughness(material.roughness),
        normal_scale: finite_or_one(material.normal_scale),
        occlusion_strength: clamp_unit(material.occlusion_strength),
        base_color_texture: None,
        normal_texture: None,
        roughness_metallic_texture: None,
        occlusion_texture: None,
    }
}

fn default_material_entry() -> MaterialEntry {
    MaterialEntry {
        factors: Material {
            base_color: Vec3::ONE,
            metallic: 1.0,
            roughness: 1.0,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: None,
            normal_texture: None,
            roughness_metallic_texture: None,
            occlusion_texture: None,
        },
        base_color: None,
        normal: None,
        roughness_metallic: None,
        occlusion: None,
    }
}

fn clamp_unit(value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, 1.0) } else { 1.0 }
}

fn clamp_roughness(value: f32) -> f32 {
    if value.is_finite() { value.clamp(Material::MIN_ROUGHNESS, 1.0) } else { 1.0 }
}

fn finite_or_one(value: f32) -> f32 {
    if value.is_finite() { value } else { 1.0 }
}

fn convert_mesh(primitive: &CompiledPrimitive) -> Mesh {
    Mesh {
        positions: primitive.positions.clone(),
        attributes: primitive
            .attributes
            .iter()
            .map(|attribute| VertexAttributes { frame: attribute.frame.bits(), uv: attribute.uv })
            .collect(),
        indices: primitive.indices.clone(),
    }
}

fn convert_texture(texture: CompiledTexture) -> Texture {
    Texture {
        format: match texture.format {
            BlockFormat::Bc7Srgb => TextureFormat::Bc7Srgb,
            BlockFormat::Bc5 => TextureFormat::Bc5,
            BlockFormat::Bc4 => TextureFormat::Bc4,
        },
        levels: texture
            .levels
            .into_iter()
            .map(|CompiledLevel { width, height, blocks }| TextureLevel { width, height, blocks })
            .collect(),
    }
}

fn instance_transform(world: Mat4) -> Result<Transform, TransformError> {
    if !world.is_finite() {
        return Err(TransformError::NonFinite);
    }
    let (scale, rotation, translation) = world.to_scale_rotation_translation();
    if scale.x == 0.0 || scale.y == 0.0 || scale.z == 0.0 {
        return Err(TransformError::ZeroScale);
    }
    Transform::new(translation, rotation, scale)
}
