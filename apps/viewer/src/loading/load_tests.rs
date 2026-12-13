use std::{assert_matches, collections::HashSet, path::PathBuf};

use assets::{
    AlphaMode, Asset, AssetId, BlockFormat, CancelToken, CompiledLevel, CompiledMesh,
    CompiledModel, CompiledPrimitive, CompiledTexture, CpuBudget, ImportSettings, Instance, Job,
    Loaded, Material as AssetMaterial, MaterialTextures, ModelImport, ProductKey, ProductKind,
    Scene, SceneFile, SceneId, SceneModel, SubmitError, TangentFrame, TextureImport, TextureJob,
    VertexAttributes as AssetVertexAttributes,
    scene::{Entity, Id, Mesh, Transform as SceneTransform},
};
use glam::Mat4;
use render::{FrameId, SceneError, SceneUpdate, UploadProgress};
use world::{PreparedScene, World};

use super::load::SceneLoad;

struct TestScene {
    scene: Scene,
    entities: PreparedScene,
}

fn test_asset(path: PathBuf) -> Asset {
    Asset { id: AssetId::generate(), path, import: ImportSettings::default() }
}

fn test_scene(models: &[(&str, f32)]) -> TestScene {
    let mut entities = Vec::new();
    let mut placed = Vec::new();
    for &(path, x) in models {
        let asset = test_asset(PathBuf::from(path));
        let entity = Entity {
            transform: Some(SceneTransform {
                translation: [x, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            }),
            mesh: Some(Mesh { mesh_id: asset.id }),
            ..Entity::new(Id::generate())
        };
        placed.push(SceneModel { entity: entity.id, asset });
        entities.push(entity);
    }
    let file = SceneFile {
        scene_id: AssetId::generate(),
        scene_name: "Test".to_owned(),
        time_of_day: None,
        entities,
    };
    let prepared = PreparedScene::new(&file).expect("preparing the scene failed");
    let scene = Scene {
        name: "test-scene".to_owned(),
        path: PathBuf::from("test-scene.scn"),
        root: PathBuf::from("test-project"),
        file,
        models: placed,
        sky: None,
    };
    TestScene { scene, entities: prepared }
}

fn models(paths: &[&str]) -> TestScene {
    let placed: Vec<_> =
        paths.iter().enumerate().map(|(index, path)| (*path, index as f32)).collect();
    test_scene(&placed)
}

fn start_load(
    id: SceneId,
    scene: &TestScene,
    world: &mut World,
    submit: impl FnMut(SceneId, &CancelToken, Job) -> Result<(), SubmitError>,
) -> SceneLoad {
    SceneLoad::start(id, &scene.scene, scene.entities.clone(), world, submit)
}

fn triangle_primitive(material: Option<usize>) -> CompiledPrimitive {
    let frame = TangentFrame::encode([0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]).unwrap();
    CompiledPrimitive {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        attributes: vec![
            AssetVertexAttributes { frame, uv: [0.0, 0.0] },
            AssetVertexAttributes { frame, uv: [1.0, 0.0] },
            AssetVertexAttributes { frame, uv: [0.0, 1.0] },
        ],
        indices: vec![0, 1, 2],
        material,
    }
}

fn opaque_material() -> AssetMaterial {
    AssetMaterial {
        name: None,
        base_color_factor: [1.0, 1.0, 1.0, 1.0],
        metallic_factor: 0.0,
        roughness_factor: 0.5,
        emissive_factor: [0.0, 0.0, 0.0],
        normal_scale: 1.0,
        occlusion_strength: 1.0,
        alpha_mode: AlphaMode::Opaque,
        double_sided: false,
        base_color: None,
        normal: None,
        metallic_roughness: None,
        occlusion: None,
    }
}

fn model_import(
    budget: &CpuBudget,
    reserved: u64,
    textures: Vec<TextureJob>,
    material_textures: Vec<MaterialTextures>,
) -> ModelImport {
    let cancel = CancelToken::new();
    let reservation = budget.reserve(reserved, &cancel).unwrap();
    ModelImport {
        key: None,
        from_cache: false,
        model: CompiledModel {
            meshes: vec![CompiledMesh {
                name: None,
                primitives: vec![triangle_primitive(Some(0))],
                min: [0.0, 0.0, 0.0],
                max: [1.0, 1.0, 0.0],
            }],
            instances: vec![Instance {
                mesh: 0,
                node: 0,
                name: None,
                world: Mat4::IDENTITY,
                mirrored: false,
            }],
            cameras: Vec::new(),
            material_count: 1,
        },
        materials: vec![opaque_material()],
        textures,
        material_textures,
        notes: Vec::new(),
        reservation,
    }
}

fn texture_import(
    budget: &CpuBudget,
    reserved: u64,
    format: BlockFormat,
    side: u32,
) -> TextureImport {
    let cancel = CancelToken::new();
    let reservation = budget.reserve(reserved, &cancel).unwrap();
    let blocks_per_side = side.div_ceil(4) as usize;
    let blocks = vec![0u8; blocks_per_side * blocks_per_side * 16];
    TextureImport {
        key: None,
        from_cache: false,
        texture: CompiledTexture {
            format,
            levels: vec![CompiledLevel { width: side, height: side, blocks }],
        },
        note: None,
        reservation,
    }
}

fn accept_submit(_: SceneId, _: &CancelToken, _: Job) -> Result<(), SubmitError> {
    Ok(())
}

fn record_submit(
    submitted: &mut Vec<Job>,
) -> impl FnMut(SceneId, &CancelToken, Job) -> Result<(), SubmitError> + '_ {
    move |_, _, job| {
        submitted.push(job);
        Ok(())
    }
}

fn start_after_miss(id: SceneId, scene: &TestScene, world: &mut World) -> SceneLoad {
    start_load(id, scene, world, accept_submit)
}

fn albedo_job() -> TextureJob {
    TextureJob::BaseColor { image: PathBuf::from("albedo.png") }
}

#[test]
fn stale_scene_results_are_dropped() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf"]), &mut world);

    let stale = Loaded::Model {
        scene: SceneId(99),
        path: PathBuf::from("a.gltf"),
        result: Ok(model_import(&budget, 64, Vec::new(), Vec::new())),
    };
    load.handle(stale, &mut world, accept_submit);

    assert_eq!(world.snapshot().len(), 0);
    assert!(load.send(FrameId::FIRST, UploadProgress::default()).is_none());
    assert!(!load.is_done(UploadProgress::default()));
}

#[test]
fn only_one_add_is_in_flight() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf", "b.gltf"]), &mut world);

    let first_model = Loaded::Model {
        scene: SceneId(1),
        path: PathBuf::from("a.gltf"),
        result: Ok(model_import(&budget, 64, Vec::new(), Vec::new())),
    };
    load.handle(first_model, &mut world, accept_submit);
    let frame1 = FrameId::FIRST;
    assert_matches!(load.send(frame1, UploadProgress::default()), Some(SceneUpdate::Add(_)));

    let second_model = Loaded::Model {
        scene: SceneId(1),
        path: PathBuf::from("b.gltf"),
        result: Ok(model_import(&budget, 64, Vec::new(), Vec::new())),
    };
    load.handle(second_model, &mut world, accept_submit);

    let frame2 = frame1.next();
    assert!(load.send(frame2, UploadProgress::default()).is_none());

    load.frame_done(
        frame1,
        Some(&Ok(())),
        UploadProgress { pending_bytes: 0, uploaded_through: Some(frame1) },
    );
    assert_matches!(load.send(frame2, UploadProgress::default()), Some(SceneUpdate::Add(_)));
}

#[test]
fn merged_batch_keeps_last_material_version() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf"]), &mut world);

    let albedo = TextureJob::BaseColor { image: PathBuf::from("albedo.png") };
    let normal = TextureJob::Normal { image: PathBuf::from("normal.png") };
    let model = Loaded::Model {
        scene: SceneId(1),
        path: PathBuf::from("a.gltf"),
        result: Ok(model_import(
            &budget,
            64,
            vec![albedo.clone(), normal.clone()],
            vec![MaterialTextures {
                base_color: Some(0),
                normal: Some(1),
                roughness_metallic: None,
                occlusion: None,
            }],
        )),
    };
    load.handle(model, &mut world, accept_submit);
    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: albedo,
            result: Ok(texture_import(&budget, 64, BlockFormat::Bc7Srgb, 4)),
        },
        &mut world,
        accept_submit,
    );
    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: normal,
            result: Ok(texture_import(&budget, 64, BlockFormat::Bc5, 4)),
        },
        &mut world,
        accept_submit,
    );

    let Some(SceneUpdate::Add(changes)) = load.send(FrameId::FIRST, UploadProgress::default())
    else {
        panic!("expected merged Add update");
    };
    assert_eq!(changes.materials.len(), 1);
    let material = changes.materials[0].1;
    assert!(material.base_color_texture.is_some());
    assert!(material.normal_texture.is_some());
}

#[test]
fn merge_stops_at_pending_limit() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf"]), &mut world);

    let tex_a = TextureJob::BaseColor { image: PathBuf::from("a.png") };
    let tex_b = TextureJob::Normal { image: PathBuf::from("b.png") };
    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import(
                &budget,
                64,
                vec![tex_a.clone(), tex_b.clone()],
                vec![MaterialTextures {
                    base_color: Some(0),
                    normal: Some(1),
                    roughness_metallic: None,
                    occlusion: None,
                }],
            )),
        },
        &mut world,
        accept_submit,
    );
    let frame1 = FrameId::FIRST;
    assert!(load.send(frame1, UploadProgress::default()).is_some());
    load.frame_done(frame1, Some(&Ok(())), UploadProgress::default());

    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: tex_a,
            result: Ok(texture_import(&budget, 64, BlockFormat::Bc7Srgb, 64)),
        },
        &mut world,
        accept_submit,
    );
    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: tex_b,
            result: Ok(texture_import(&budget, 64, BlockFormat::Bc5, 64)),
        },
        &mut world,
        accept_submit,
    );

    let near_full = UploadProgress {
        pending_bytes: UploadProgress::MAX_PENDING_BYTES - 16,
        uploaded_through: Some(frame1),
    };
    let frame2 = frame1.next();
    assert!(load.send(frame2, near_full).is_none());

    let one_fits = UploadProgress {
        pending_bytes: UploadProgress::MAX_PENDING_BYTES - 4096,
        uploaded_through: Some(frame1),
    };
    let Some(SceneUpdate::Add(changes)) = load.send(frame2, one_fits) else {
        panic!("expected one batch to fit");
    };
    assert_eq!(changes.textures.len(), 1);
    load.frame_done(frame2, Some(&Ok(())), one_fits);

    let frame3 = frame2.next();
    assert!(load.send(frame3, near_full).is_none());
    let zero_pending = UploadProgress { pending_bytes: 0, uploaded_through: Some(frame2) };
    assert_matches!(load.send(frame3, zero_pending), Some(SceneUpdate::Add(_)));
}

#[test]
fn rejected_add_fails_its_textures() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf"]), &mut world);

    let albedo = TextureJob::BaseColor { image: PathBuf::from("albedo.png") };
    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import(
                &budget,
                64,
                vec![albedo.clone()],
                vec![MaterialTextures {
                    base_color: Some(0),
                    normal: None,
                    roughness_metallic: None,
                    occlusion: None,
                }],
            )),
        },
        &mut world,
        accept_submit,
    );
    let frame1 = FrameId::FIRST;
    assert!(load.send(frame1, UploadProgress::default()).is_some());
    load.frame_done(frame1, Some(&Ok(())), UploadProgress::default());

    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: albedo,
            result: Ok(texture_import(&budget, 64, BlockFormat::Bc7Srgb, 4)),
        },
        &mut world,
        accept_submit,
    );
    let frame2 = frame1.next();
    let Some(SceneUpdate::Add(with_texture)) = load.send(frame2, UploadProgress::default()) else {
        panic!("expected texture Add");
    };
    assert!(with_texture.materials[0].1.base_color_texture.is_some());

    load.frame_done(
        frame2,
        Some(&Err(SceneError::Gpu("rejected".to_owned()))),
        UploadProgress::default(),
    );

    let frame3 = frame2.next();
    let Some(SceneUpdate::Add(fix)) = load.send(frame3, UploadProgress::default()) else {
        panic!("expected material fallback fix");
    };
    assert!(fix.textures.is_empty());
    assert_eq!(fix.materials.len(), 1);
    assert_eq!(fix.materials[0].1.base_color_texture, None);
}

#[test]
fn load_is_done_after_last_upload() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf"]), &mut world);

    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import(&budget, 64, Vec::new(), Vec::new())),
        },
        &mut world,
        accept_submit,
    );
    let frame1 = FrameId::FIRST;
    assert!(load.send(frame1, UploadProgress::default()).is_some());

    let uploading = UploadProgress { pending_bytes: 128, uploaded_through: None };
    load.frame_done(frame1, Some(&Ok(())), uploading);
    assert!(!load.is_done(uploading));

    let uploaded = UploadProgress { pending_bytes: 0, uploaded_through: Some(frame1) };
    load.frame_done(frame1.next(), None, uploaded);
    assert!(load.is_done(uploaded));
}

#[test]
fn reservations_are_released_after_send() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf"]), &mut world);

    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import(&budget, 4096, Vec::new(), Vec::new())),
        },
        &mut world,
        accept_submit,
    );
    assert_eq!(budget.in_use(), 4096);

    assert!(load.send(FrameId::FIRST, UploadProgress::default()).is_some());
    assert_eq!(budget.in_use(), 0);
}

#[test]
fn model_used_by_two_entities_is_imported_once_and_uploaded_once() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let scene = models(&["a.gltf", "a.gltf"]);
    let mut submitted = Vec::new();
    let mut load = start_load(SceneId(1), &scene, &mut world, record_submit(&mut submitted));
    let imports = submitted.iter().filter(|job| matches!(job, Job::Model { .. })).count();
    assert_eq!(submitted.len(), 1);
    assert_eq!(imports, 1);

    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import(&budget, 64, Vec::new(), Vec::new())),
        },
        &mut world,
        accept_submit,
    );

    assert_eq!(world.snapshot().len(), 2);
    let Some(SceneUpdate::Add(changes)) = load.send(FrameId::FIRST, UploadProgress::default())
    else {
        panic!("the load queued no update");
    };
    assert_eq!(changes.meshes.len(), 1);
    assert_eq!(changes.materials.len(), 1);
    assert_eq!(changes.objects.len(), 2);
}

#[test]
fn imported_products_are_kept_through_eviction() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(SceneId(1), &models(&["a.gltf"]), &mut world);
    let model_key = ProductKey::from_bytes([1; 32]);
    let texture_key = ProductKey::from_bytes([2; 32]);
    let mut import = model_import(&budget, 64, vec![albedo_job()], Vec::new());
    import.key = Some(model_key);
    let mut texture = texture_import(&budget, 64, BlockFormat::Bc7Srgb, 4);
    texture.key = Some(texture_key);

    load.handle(
        Loaded::Model { scene: SceneId(1), path: PathBuf::from("a.gltf"), result: Ok(import) },
        &mut world,
        accept_submit,
    );
    load.handle(
        Loaded::Texture { scene: SceneId(1), job: albedo_job(), result: Ok(texture) },
        &mut world,
        accept_submit,
    );

    let expected =
        HashSet::from([(ProductKind::Model, model_key), (ProductKind::Texture, texture_key)]);
    assert_eq!(load.kept_products(), &expected);
}

#[test]
fn scene_without_models_submits_nothing_and_is_done() {
    let mut world = World::default();
    let mut submitted = Vec::new();
    let load = start_load(SceneId(1), &models(&[]), &mut world, record_submit(&mut submitted));

    assert!(submitted.is_empty());
    assert!(load.is_done(UploadProgress::default()));
}
