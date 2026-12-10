use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use assets::{
    AlphaMode, Asset, AssetId, BlockFormat, BudgetError, Camera, CancelToken, CompiledLevel,
    CompiledMap, CompiledMesh, CompiledModel, CompiledPrimitive, CompiledTexture, CompiledView,
    CompiledWorld, CompiledWorldNode, CpuBudget, ImportError, ImportSettings, Instance, Job,
    Loaded, LoadedCompiledMap, MapFile, MapStart, Material as AssetMaterial, MaterialTextures,
    ModelImport, NodeMaterial, NodeObject, NodeTexture, ProductKey, ProductKind, SceneId,
    SubmitError, TangentFrame, TextureImport, TextureJob, TextureKind,
    VertexAttributes as AssetVertexAttributes, WorldNodeRef,
};
use glam::{Mat4, Vec3};
use render::{FrameId, SceneError, SceneUpdate, UploadProgress};
use world::World;

use super::load::SceneLoad;
use crate::views::MAX_VIEWS;

fn test_asset(path: PathBuf) -> Asset {
    Asset { id: AssetId::generate(), path, import: ImportSettings::default() }
}

fn test_map(models: Vec<PathBuf>) -> MapFile {
    MapFile {
        name: "test-map".to_owned(),
        path: PathBuf::from("test-map.map"),
        root: PathBuf::from("test-project"),
        models: models.into_iter().map(test_asset).collect(),
        unresolved: Vec::new(),
        light: None,
        start: None,
        environment: None,
    }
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

fn start_after_miss(id: SceneId, file: MapFile, world: &mut World) -> SceneLoad {
    let mut load = SceneLoad::start(id, file, CpuBudget::new(u64::MAX), world, accept_submit);
    load.handle(Loaded::CompiledMap { scene: id, result: Ok(None) }, world, accept_submit);
    load
}

fn albedo_job() -> TextureJob {
    TextureJob::BaseColor { image: PathBuf::from("albedo.png") }
}

fn import_albedo_model_after_miss(
    compile_budget: CpuBudget,
    import_budget: &CpuBudget,
    world: &mut World,
    submitted: &mut Vec<Job>,
) -> SceneLoad {
    let mut load = SceneLoad::start(
        SceneId(1),
        test_map(vec![PathBuf::from("a.gltf")]),
        compile_budget,
        world,
        record_submit(submitted),
    );
    load.handle(
        Loaded::CompiledMap { scene: SceneId(1), result: Ok(None) },
        world,
        record_submit(submitted),
    );
    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import(
                import_budget,
                64,
                vec![albedo_job()],
                vec![MaterialTextures {
                    base_color: Some(0),
                    normal: None,
                    roughness_metallic: None,
                    occlusion: None,
                }],
            )),
        },
        world,
        record_submit(submitted),
    );
    load
}

fn is_compiled_save(job: &Job) -> bool {
    matches!(job, Job::SaveCompiledMap { .. })
}

fn wait_for(budget: &CpuBudget, cancel: &CancelToken, waiting: bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while budget.has_waiters() != waiting {
        if Instant::now() > deadline {
            cancel.cancel();
            panic!("the budget never reported has_waiters() == {waiting}");
        }
        thread::yield_now();
    }
}

#[test]
fn stale_scene_results_are_dropped() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);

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
    let mut load = start_after_miss(
        SceneId(1),
        test_map(vec![PathBuf::from("a.gltf"), PathBuf::from("b.gltf")]),
        &mut world,
    );

    let first_model = Loaded::Model {
        scene: SceneId(1),
        path: PathBuf::from("a.gltf"),
        result: Ok(model_import(&budget, 64, Vec::new(), Vec::new())),
    };
    load.handle(first_model, &mut world, accept_submit);
    let frame1 = FrameId::FIRST;
    assert!(matches!(load.send(frame1, UploadProgress::default()), Some(SceneUpdate::Add(_))));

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
    assert!(matches!(load.send(frame2, UploadProgress::default()), Some(SceneUpdate::Add(_))));
}

#[test]
fn merged_batch_keeps_last_material_version() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);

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
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);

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
    assert!(matches!(load.send(frame3, zero_pending), Some(SceneUpdate::Add(_))));
}

#[test]
fn rejected_add_fails_its_textures() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);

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
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);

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
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);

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

fn camera(node: usize, name: &str, position: Vec3) -> Camera {
    Camera {
        node,
        name: name.to_owned(),
        world: Mat4::from_translation(position),
        yfov: 60f32.to_radians(),
    }
}

fn model_import_with_cameras(budget: &CpuBudget, cameras: Vec<Camera>) -> ModelImport {
    let mut import = model_import(budget, 64, Vec::new(), Vec::new());
    import.model.cameras = cameras;
    import
}

#[test]
fn camera_views_follow_model_order() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(
        SceneId(1),
        test_map(vec![PathBuf::from("first.gltf"), PathBuf::from("second.gltf")]),
        &mut world,
    );

    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("second.gltf"),
            result: Ok(model_import_with_cameras(
                &budget,
                vec![camera(0, "Second A", Vec3::new(2.0, 0.0, 0.0))],
            )),
        },
        &mut world,
        accept_submit,
    );
    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("first.gltf"),
            result: Ok(model_import_with_cameras(
                &budget,
                vec![
                    camera(0, "First A", Vec3::new(1.0, 0.0, 0.0)),
                    camera(1, "First B", Vec3::new(1.0, 1.0, 0.0)),
                ],
            )),
        },
        &mut world,
        accept_submit,
    );

    let names: Vec<String> = load.views().into_iter().map(|view| view.name).collect();
    assert_eq!(names, ["First A", "First B", "Second A"]);
}

#[test]
fn start_view_comes_first() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut map = test_map(vec![PathBuf::from("a.gltf")]);
    map.start = Some(MapStart { position: [1.0, 2.0, 3.0], look_at: [1.0, 2.0, 0.0] });
    let mut load = start_after_miss(SceneId(1), map, &mut world);

    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import_with_cameras(
                &budget,
                vec![camera(0, "Atrium", Vec3::new(0.0, 1.0, 0.0))],
            )),
        },
        &mut world,
        accept_submit,
    );

    let views = load.views();
    assert_eq!(views.len(), 2);
    assert_eq!(views[0].name, "Start");
    assert_eq!(views[0].position, Vec3::new(1.0, 2.0, 3.0));
    assert_eq!(views[0].fov_degrees, None);
    assert_eq!(views[1].name, "Atrium");
}

#[test]
fn duplicate_camera_names_get_suffixes() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load = start_after_miss(
        SceneId(1),
        test_map(vec![PathBuf::from("a.gltf"), PathBuf::from("b.gltf")]),
        &mut world,
    );

    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import_with_cameras(
                &budget,
                vec![
                    camera(0, "Hall", Vec3::new(1.0, 0.0, 0.0)),
                    camera(1, "Hall", Vec3::new(2.0, 0.0, 0.0)),
                ],
            )),
        },
        &mut world,
        accept_submit,
    );
    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("b.gltf"),
            result: Ok(model_import_with_cameras(
                &budget,
                vec![camera(0, "Hall", Vec3::new(3.0, 0.0, 0.0))],
            )),
        },
        &mut world,
        accept_submit,
    );

    let names: Vec<String> = load.views().into_iter().map(|view| view.name).collect();
    assert_eq!(names, ["Hall", "Hall 2", "Hall 3"]);
}

#[test]
fn views_are_capped() {
    let budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);

    let cameras = (0..MAX_VIEWS + 10)
        .map(|index| camera(index, &format!("Cam {index}"), Vec3::new(index as f32, 0.0, 0.0)))
        .collect();
    load.handle(
        Loaded::Model {
            scene: SceneId(1),
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import_with_cameras(&budget, cameras)),
        },
        &mut world,
        accept_submit,
    );

    assert_eq!(load.views().len(), MAX_VIEWS);
}

#[test]
fn compiled_map_hit_restores_views_and_submits_cached_textures() {
    let budget = CpuBudget::new(1 << 20);
    let cancel = CancelToken::new();
    let reservation = budget.reserve(128, &cancel).expect("budget reservation");
    let mut world = World::default();
    let mut submitted = Vec::new();
    let mut load = SceneLoad::start(
        SceneId(1),
        test_map(vec![PathBuf::from("a.gltf")]),
        CpuBudget::new(u64::MAX),
        &mut world,
        record_submit(&mut submitted),
    );
    assert!(matches!(submitted.as_slice(), [Job::CompiledMap { .. }]));
    submitted.clear();

    let tex_key = ProductKey::from_bytes([7; 32]);
    let node_key = ProductKey::from_bytes([8; 32]);
    let world_key = ProductKey::from_bytes([9; 32]);
    let map_key = ProductKey::from_bytes([10; 32]);
    let node = CompiledWorldNode {
        meshes: vec![CompiledMesh {
            name: None,
            primitives: vec![triangle_primitive(Some(0))],
            min: [0.0, 0.0, 0.0],
            max: [1.0, 1.0, 0.0],
        }],
        textures: vec![NodeTexture { key: tex_key, kind: TextureKind::BaseColor }],
        materials: vec![NodeMaterial {
            base_color: [1.0, 1.0, 1.0, 1.0],
            metallic: 0.0,
            roughness: 0.5,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            alpha_mode: AlphaMode::Opaque,
            base_color_texture: Some(0),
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
    let compiled = LoadedCompiledMap {
        key: map_key,
        map: CompiledMap {
            world: world_key,
            light: None,
            start: None,
            views: vec![CompiledView {
                name: "Courtyard".to_owned(),
                position: [1.0, 2.0, 3.0],
                forward: [0.0, 0.0, -1.0],
                fov_degrees: Some(60.0),
            }],
        },
        world: CompiledWorld {
            nodes: vec![WorldNodeRef {
                key: node_key,
                bounds_min: [0.0, 0.0, 0.0],
                bounds_max: [1.0, 1.0, 0.0],
            }],
        },
        nodes: vec![(node_key, node)],
        reservation,
    };

    load.handle(
        Loaded::CompiledMap { scene: SceneId(1), result: Ok(Some(compiled)) },
        &mut world,
        |_, _, job| {
            submitted.push(job);
            Ok(())
        },
    );

    assert_eq!(submitted, vec![Job::CachedTexture { key: tex_key }]);
    assert_eq!(load.views().len(), 1);
    assert_eq!(load.views()[0].name, "Courtyard");
    assert_eq!(load.views()[0].position, Vec3::new(1.0, 2.0, 3.0));
    assert_eq!(load.error_count(), 0);
    assert_eq!(world.snapshot().len(), 1);
}

#[test]
fn cache_miss_submits_save_compiled_map_when_jobs_finish() {
    let import_budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut submitted = Vec::new();
    let mut load = import_albedo_model_after_miss(
        CpuBudget::new(u64::MAX),
        &import_budget,
        &mut world,
        &mut submitted,
    );
    assert!(matches!(
        submitted.as_slice(),
        [Job::CompiledMap { .. }, Job::Model { .. }, Job::Texture(job)] if *job == albedo_job()
    ));
    submitted.clear();

    let tex_key = ProductKey::from_bytes([42; 32]);
    let mut tex = texture_import(&import_budget, 64, BlockFormat::Bc7Srgb, 4);
    tex.key = Some(tex_key);
    load.handle(
        Loaded::Texture { scene: SceneId(1), job: albedo_job(), result: Ok(tex) },
        &mut world,
        record_submit(&mut submitted),
    );

    match submitted.as_slice() {
        [Job::SaveCompiledMap { node, bounds_min, bounds_max, .. }] => {
            assert_eq!(node.meshes.len(), 1);
            assert_eq!(node.meshes[0].primitives, vec![triangle_primitive(Some(0))]);
            assert_eq!(
                node.textures,
                vec![NodeTexture { key: tex_key, kind: TextureKind::BaseColor }]
            );
            assert_eq!(node.materials.len(), 1);
            assert_eq!(node.materials[0].base_color_texture, Some(0));
            assert_eq!(node.objects.len(), 1);
            assert_eq!(*bounds_min, [0.0, 0.0, 0.0]);
            assert_eq!(*bounds_max, [1.0, 1.0, 0.0]);
        }
        other => panic!("expected one SaveCompiledMap, got {other:?}"),
    }
}

#[test]
fn failed_import_skips_compiled_save() {
    let import_budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut submitted = Vec::new();
    let mut load = import_albedo_model_after_miss(
        CpuBudget::new(u64::MAX),
        &import_budget,
        &mut world,
        &mut submitted,
    );

    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: albedo_job(),
            result: Err(ImportError::TooLarge(BudgetError::TooLarge { requested: 2, total: 1 })),
        },
        &mut world,
        record_submit(&mut submitted),
    );

    assert_eq!(load.waiting(), 0);
    assert!(!submitted.iter().any(is_compiled_save));
}

#[test]
fn full_budget_skips_compiled_save() {
    let import_budget = CpuBudget::new(1 << 20);
    let mut world = World::default();
    let mut submitted = Vec::new();
    let mut load = import_albedo_model_after_miss(
        CpuBudget::new(1),
        &import_budget,
        &mut world,
        &mut submitted,
    );

    assert!(!submitted.iter().any(is_compiled_save));
    assert!(matches!(
        load.send(FrameId::FIRST, UploadProgress::default()),
        Some(SceneUpdate::Add(_))
    ));

    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: albedo_job(),
            result: Ok(texture_import(&import_budget, 64, BlockFormat::Bc7Srgb, 4)),
        },
        &mut world,
        record_submit(&mut submitted),
    );

    assert_eq!(load.waiting(), 0);
    assert!(!submitted.iter().any(is_compiled_save));
}

#[test]
fn waiting_import_drops_the_compile_copy() {
    let import_budget = CpuBudget::new(1 << 20);
    let compile_budget = CpuBudget::new(1 << 10);
    let mut world = World::default();
    let mut submitted = Vec::new();
    let mut load = import_albedo_model_after_miss(
        compile_budget.clone(),
        &import_budget,
        &mut world,
        &mut submitted,
    );
    assert!(compile_budget.in_use() > 0);

    let cancel = CancelToken::new();
    let waiter_budget = compile_budget.clone();
    let waiter_cancel = cancel.clone();
    let waiter =
        thread::spawn(move || waiter_budget.reserve(waiter_budget.total(), &waiter_cancel));
    wait_for(&compile_budget, &cancel, true);

    load.yield_budget_to_imports();
    wait_for(&compile_budget, &cancel, false);
    let reservation = waiter.join().unwrap().unwrap();
    assert_eq!(compile_budget.in_use(), compile_budget.total());
    drop(reservation);

    load.handle(
        Loaded::Texture {
            scene: SceneId(1),
            job: albedo_job(),
            result: Ok(texture_import(&import_budget, 64, BlockFormat::Bc7Srgb, 4)),
        },
        &mut world,
        record_submit(&mut submitted),
    );

    assert_eq!(load.waiting(), 0);
    assert!(!submitted.iter().any(is_compiled_save));
}

#[test]
fn saved_products_are_kept() {
    let mut world = World::default();
    let mut load =
        start_after_miss(SceneId(1), test_map(vec![PathBuf::from("a.gltf")]), &mut world);
    let waiting = load.waiting();
    let products = vec![
        (ProductKind::WorldNode, ProductKey::from_bytes([1; 32])),
        (ProductKind::World, ProductKey::from_bytes([2; 32])),
        (ProductKind::Map, ProductKey::from_bytes([3; 32])),
    ];

    load.handle(
        Loaded::CompiledMapSaved { scene: SceneId(1), products: products.clone() },
        &mut world,
        accept_submit,
    );

    for product in &products {
        assert!(load.kept_products().contains(product));
    }
    assert_eq!(load.waiting(), waiting);
}
