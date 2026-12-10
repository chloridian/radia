use std::collections::HashSet;

use super::{
    ImportError, Importer, TAG_BASE_COLOR, TAG_NORMAL, TAG_OCCLUSION, TAG_ROUGHNESS_METALLIC,
    budget_error,
};
use crate::{
    budget::Reservation,
    cache::{Cache, ProductKey, ProductKind},
    cancel::CancelToken,
    gltf::GltfFile,
    map::{
        CompiledMap, CompiledView, CompiledWorld, CompiledWorldNode, MAP_COMPILER_VERSION, MapFile,
        MapLight, MapStart, NodeMaterial, NodeObject, NodeTexture, WorldNodeRef,
    },
    material::{TextureJob, plan_textures},
    model::MODEL_IMPORTER_VERSION,
    texture::TEXTURE_IMPORTER_VERSION,
};

const TAG_MODEL_OK: u8 = 1;
const TAG_MODEL_ERR: u8 = 2;
const TAG_MODEL_ERR_PRESENT: u8 = 3;
const TAG_MODEL_ERR_MISSING: u8 = 4;
const TAG_TEXTURE_OK: u8 = 5;
const TAG_TEXTURE_MISSING: u8 = 6;

#[derive(Debug)]
pub struct LoadedCompiledMap {
    pub key: ProductKey,
    pub map: CompiledMap,
    pub world: CompiledWorld,
    pub nodes: Vec<(ProductKey, CompiledWorldNode)>,
    pub reservation: Reservation,
}

impl Importer {
    pub fn map_product_key(&self, file: &MapFile) -> Option<ProductKey> {
        let cache = self.cache.as_ref()?;
        if !file.unresolved.is_empty() {
            return None;
        }
        let map_hash = match cache.source_hash(&file.path) {
            Ok(hash) => hash,
            Err(error) => {
                self.cache_failed(&error);
                return None;
            }
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(&(file.models.len() as u64).to_le_bytes());
        for model in &file.models {
            let settings = model.import.key_bytes();
            match GltfFile::open(&model.path, &file.root) {
                Ok(gltf) => {
                    let mut sources = Vec::with_capacity(1 + gltf.buffer_paths().len());
                    sources.push(gltf.path());
                    for buffer_path in gltf.buffer_paths() {
                        sources.push(buffer_path.as_path());
                    }
                    let model_key =
                        self.product_key(&sources, MODEL_IMPORTER_VERSION, &settings)?;
                    hasher.update(&[TAG_MODEL_OK]);
                    hasher.update(model_key.as_bytes());
                    let plan = plan_textures(gltf.materials(), gltf.images());
                    hasher.update(&(plan.jobs.len() as u64).to_le_bytes());
                    for job in &plan.jobs {
                        hash_texture_job(cache, &mut hasher, job);
                    }
                }
                Err(_) => {
                    hasher.update(&[TAG_MODEL_ERR]);
                    let path_bytes = model.path.as_os_str().as_encoded_bytes();
                    hasher.update(&(path_bytes.len() as u64).to_le_bytes());
                    hasher.update(path_bytes);
                    match cache.source_hash(&model.path) {
                        Ok(hash) => {
                            hasher.update(&[TAG_MODEL_ERR_PRESENT]);
                            let key =
                                ProductKey::derive(&[hash], MODEL_IMPORTER_VERSION, &settings);
                            hasher.update(key.as_bytes());
                        }
                        Err(_) => {
                            hasher.update(&[TAG_MODEL_ERR_MISSING]);
                        }
                    }
                }
            }
        }
        Some(ProductKey::derive(&[map_hash], MAP_COMPILER_VERSION, hasher.finalize().as_bytes()))
    }

    pub fn load_compiled_map(
        &self,
        file: &MapFile,
        cancel: &CancelToken,
    ) -> Result<Option<LoadedCompiledMap>, ImportError> {
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let Some(cache) = self.cache.as_ref() else {
            return Ok(None);
        };
        let Some(key) = self.map_product_key(file) else {
            return Ok(None);
        };
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let map_bytes = match cache.read(ProductKind::Map, key) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(None),
            Err(error) => {
                self.cache_failed(&error);
                return Ok(None);
            }
        };
        let map = match CompiledMap::from_bytes(&map_bytes) {
            Ok(map) => map,
            Err(error) => {
                self.cache_failed(&error);
                return Ok(None);
            }
        };
        if cancel.is_canceled() {
            return Err(ImportError::Canceled);
        }
        let world_bytes = match cache.read(ProductKind::World, map.world) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Ok(None),
            Err(error) => {
                self.cache_failed(&error);
                return Ok(None);
            }
        };
        let world = match CompiledWorld::from_bytes(&world_bytes) {
            Ok(world) => world,
            Err(error) => {
                self.cache_failed(&error);
                return Ok(None);
            }
        };
        let mut nodes = Vec::with_capacity(world.nodes.len());
        let mut total_bytes = 0u64;
        for node_ref in &world.nodes {
            if cancel.is_canceled() {
                return Err(ImportError::Canceled);
            }
            let node_bytes = match cache.read(ProductKind::WorldNode, node_ref.key) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Ok(None),
                Err(error) => {
                    self.cache_failed(&error);
                    return Ok(None);
                }
            };
            let estimate = (node_bytes.len() as u64).saturating_mul(2);
            let mut decode_reservation =
                self.budget.reserve(estimate, cancel).map_err(budget_error)?;
            let node = match CompiledWorldNode::from_bytes(&node_bytes) {
                Ok(node) => node,
                Err(error) => {
                    self.cache_failed(&error);
                    return Ok(None);
                }
            };
            drop(node_bytes);
            let decoded_bytes = compiled_world_node_bytes(&node);
            decode_reservation.shrink_to(decoded_bytes);
            total_bytes = total_bytes.saturating_add(decoded_bytes);
            drop(decode_reservation);
            nodes.push((node_ref.key, node));
        }
        let reservation = self.budget.reserve(total_bytes, cancel).map_err(budget_error)?;
        Ok(Some(LoadedCompiledMap { key, map, world, nodes, reservation }))
    }

    pub fn save_compiled_map(
        &self,
        file: &MapFile,
        node: &CompiledWorldNode,
        bounds_min: [f32; 3],
        bounds_max: [f32; 3],
        light: Option<MapLight>,
        start: Option<MapStart>,
        views: Vec<CompiledView>,
    ) -> Vec<(ProductKind, ProductKey)> {
        let Some(cache) = self.cache.as_ref() else {
            return Vec::new();
        };
        let Some(map_key) = self.map_product_key(file) else {
            return Vec::new();
        };
        let node_bytes = match node.to_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                self.cache_failed(&error);
                return Vec::new();
            }
        };
        let node_key = ProductKey::derive(&[], MAP_COMPILER_VERSION, &node_bytes);
        if let Err(error) = cache.write(ProductKind::WorldNode, node_key, &node_bytes) {
            self.cache_failed(&error);
            return Vec::new();
        }
        drop(node_bytes);
        let world =
            CompiledWorld { nodes: vec![WorldNodeRef { key: node_key, bounds_min, bounds_max }] };
        let world_bytes = match world.to_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                self.cache_failed(&error);
                return Vec::new();
            }
        };
        let world_key = ProductKey::derive(&[], MAP_COMPILER_VERSION, &world_bytes);
        if let Err(error) = cache.write(ProductKind::World, world_key, &world_bytes) {
            self.cache_failed(&error);
            return Vec::new();
        }
        let map = CompiledMap { world: world_key, light, start, views };
        let map_bytes = match map.to_bytes() {
            Ok(bytes) => bytes,
            Err(error) => {
                self.cache_failed(&error);
                return Vec::new();
            }
        };
        if let Err(error) = cache.write(ProductKind::Map, map_key, &map_bytes) {
            self.cache_failed(&error);
            return Vec::new();
        }
        vec![
            (ProductKind::WorldNode, node_key),
            (ProductKind::World, world_key),
            (ProductKind::Map, map_key),
        ]
    }

    pub fn evict_cache(&self, budget_bytes: u64, keep: &HashSet<(ProductKind, ProductKey)>) {
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        if let Err(error) = cache.evict(budget_bytes, keep) {
            self.cache_failed(&error);
        }
    }
}

fn hash_texture_job(cache: &Cache, hasher: &mut blake3::Hasher, job: &TextureJob) {
    let (image_path, normal_path, tag) = match job {
        TextureJob::BaseColor { image } => (image.as_path(), None, TAG_BASE_COLOR),
        TextureJob::Normal { image } => (image.as_path(), None, TAG_NORMAL),
        TextureJob::RoughnessMetallic { image, normal } => {
            (image.as_path(), normal.as_deref(), TAG_ROUGHNESS_METALLIC)
        }
        TextureJob::Occlusion { image } => (image.as_path(), None, TAG_OCCLUSION),
    };
    let mut hashes = Vec::with_capacity(2);
    let mut missing = Vec::new();
    match cache.source_hash(image_path) {
        Ok(hash) => hashes.push(hash),
        Err(_) => missing.push(image_path),
    }
    if let Some(normal) = normal_path {
        match cache.source_hash(normal) {
            Ok(hash) => hashes.push(hash),
            Err(_) => missing.push(normal),
        }
    }
    let key = ProductKey::derive(&hashes, TEXTURE_IMPORTER_VERSION, &[tag]);
    if missing.is_empty() {
        hasher.update(&[TAG_TEXTURE_OK]);
        hasher.update(key.as_bytes());
    } else {
        hasher.update(&[TAG_TEXTURE_MISSING, tag]);
        hasher.update(key.as_bytes());
        hasher.update(&(missing.len() as u64).to_le_bytes());
        for path in missing {
            let bytes = path.as_os_str().as_encoded_bytes();
            hasher.update(&(bytes.len() as u64).to_le_bytes());
            hasher.update(bytes);
        }
    }
}

fn compiled_world_node_bytes(node: &CompiledWorldNode) -> u64 {
    let meshes =
        node.meshes.iter().flat_map(|mesh| &mesh.primitives).fold(0u64, |acc, primitive| {
            let positions = (primitive.positions.len() as u64).saturating_mul(12);
            let attributes = (primitive.attributes.len() as u64).saturating_mul(12);
            let indices = (primitive.indices.len() as u64).saturating_mul(4);
            acc.saturating_add(positions).saturating_add(attributes).saturating_add(indices)
        });
    let textures = (node.textures.len() as u64).saturating_mul(size_of::<NodeTexture>() as u64);
    let materials = (node.materials.len() as u64).saturating_mul(size_of::<NodeMaterial>() as u64);
    let objects = (node.objects.len() as u64).saturating_mul(size_of::<NodeObject>() as u64);
    meshes.saturating_add(textures).saturating_add(materials).saturating_add(objects)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use glam::Mat4;

    use super::*;
    use crate::{
        budget::CpuBudget,
        map::read_map,
        material::AlphaMode,
        model::{CompiledMesh, CompiledPrimitive, TangentFrame, VertexAttributes},
        registry::{AssetRegistry, MetaPolicy},
        test_dir::TempDir,
        test_gltf::{base_bin, base_document, write_model},
    };

    const SAMPLE_BOUNDS_MIN: [f32; 3] = [0.0, 0.0, 0.0];
    const SAMPLE_BOUNDS_MAX: [f32; 3] = [1.0, 1.0, 0.0];

    fn sample_map(dir: &TempDir) -> MapFile {
        let map_folder = dir.0.join("sample");
        fs::create_dir_all(&map_folder).expect("creating map folder failed");
        write_model(&map_folder, &base_document(), &base_bin());
        let map_path = dir.0.join("sample.map");
        fs::write(&map_path, r#"{"version": 1, "models": ["model.gltf"]}"#)
            .expect("writing map file failed");
        let project = dir.open_project();
        let registry = AssetRegistry::scan(&project, MetaPolicy::Create);
        read_map(&map_path, &project, &registry).expect("reading map file failed")
    }

    fn sample_compiled() -> (CompiledWorldNode, Vec<CompiledView>) {
        let frame =
            TangentFrame::encode([0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]).expect("unit frame");
        let node = CompiledWorldNode {
            meshes: vec![CompiledMesh {
                name: Some("tri".to_owned()),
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
            }],
            textures: Vec::new(),
            materials: vec![NodeMaterial {
                base_color: [1.0, 1.0, 1.0, 1.0],
                metallic: 0.0,
                roughness: 0.5,
                normal_scale: 1.0,
                occlusion_strength: 1.0,
                alpha_mode: AlphaMode::Opaque,
                base_color_texture: None,
                normal_texture: None,
                roughness_metallic_texture: None,
                occlusion_texture: None,
            }],
            objects: vec![NodeObject {
                mesh: 0,
                material: 0,
                transform: Mat4::IDENTITY,
                mirrored: false,
            }],
        };
        let views = vec![CompiledView {
            name: "Start".to_owned(),
            position: [0.0, 1.7, 5.0],
            forward: [0.0, 0.0, -1.0],
            fov_degrees: None,
        }];
        (node, views)
    }

    fn save_sample(
        importer: &Importer,
        file: &MapFile,
        node: &CompiledWorldNode,
        views: &[CompiledView],
    ) -> Vec<(ProductKind, ProductKey)> {
        importer.save_compiled_map(
            file,
            node,
            SAMPLE_BOUNDS_MIN,
            SAMPLE_BOUNDS_MAX,
            None,
            None,
            views.to_vec(),
        )
    }

    #[test]
    fn compiled_map_saves_and_reloads_from_cache() {
        let dir = TempDir::new();
        let file = sample_map(&dir);
        let cache = Cache::open(dir.0.join("cache")).expect("opening cache failed");
        let importer = Importer::new(Some(cache), CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();
        let (node, views) = sample_compiled();

        let key_before = importer.map_product_key(&file).expect("map product key");
        let products = save_sample(&importer, &file, &node, &views);

        let loaded = importer
            .load_compiled_map(&file, &cancel)
            .expect("load compiled map failed")
            .expect("compiled map cache hit expected");
        let node_key = loaded.world.nodes[0].key;
        assert_eq!(
            products,
            vec![
                (ProductKind::WorldNode, node_key),
                (ProductKind::World, loaded.map.world),
                (ProductKind::Map, key_before),
            ]
        );
        assert_eq!(loaded.key, key_before);
        assert_eq!(
            loaded.map,
            CompiledMap { world: loaded.map.world, light: None, start: None, views }
        );
        assert_eq!(
            loaded.world,
            CompiledWorld {
                nodes: vec![WorldNodeRef {
                    key: node_key,
                    bounds_min: SAMPLE_BOUNDS_MIN,
                    bounds_max: SAMPLE_BOUNDS_MAX,
                }],
            }
        );
        assert_eq!(loaded.nodes, vec![(node_key, node)]);
        drop(loaded);

        let mut bin = base_bin();
        bin[0..4].copy_from_slice(&3.5f32.to_le_bytes());
        fs::write(file.models[0].path.with_file_name("model.bin"), &bin)
            .expect("modifying buffer failed");

        let key_after = importer.map_product_key(&file).expect("updated map product key");
        assert_ne!(key_before, key_after);
        assert!(
            importer.load_compiled_map(&file, &cancel).expect("load after change failed").is_none()
        );
    }

    #[test]
    fn corrupt_world_node_causes_cache_miss() {
        let dir = TempDir::new();
        let file = sample_map(&dir);
        let cache_root = dir.0.join("cache");
        let cache = Cache::open(cache_root.clone()).expect("opening cache failed");
        let importer = Importer::new(Some(cache), CpuBudget::new(1 << 30));
        let cancel = CancelToken::new();
        let (node, views) = sample_compiled();

        let products = save_sample(&importer, &file, &node, &views);
        let [(ProductKind::WorldNode, node_key), ..] = products.as_slice() else {
            panic!("expected the world node first, got {products:?}");
        };

        let node_path = cache_root.join("assets").join(format!("{node_key}.wnod_c"));
        assert!(node_path.exists());
        fs::write(&node_path, b"corrupted node payload").expect("corrupting node file failed");

        let loaded =
            importer.load_compiled_map(&file, &cancel).expect("load compiled map should not error");
        assert!(loaded.is_none());
        assert!(!node_path.exists());
    }
}
