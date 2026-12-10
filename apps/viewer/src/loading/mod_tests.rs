use std::{path::PathBuf, time::Duration};

use assets::{
    AlphaMode, CancelToken, CompiledMesh, CompiledModel, CompiledPrimitive, CpuBudget, Instance,
    Loaded, MapFile, Material as AssetMaterial, ModelImport, TangentFrame,
    VertexAttributes as AssetVertexAttributes,
};
use glam::Mat4;
use render::SceneChanges;
use world::World;

use super::{
    FileEvent, Loader, MapTarget, OpenError, OpenedMap, OpenedProject,
    files::FileResult,
    test_dir::{TempDir, open_project},
};

const CLOSE_LIMIT: Duration = Duration::from_secs(5);

fn empty_map(name: &str) -> MapFile {
    MapFile {
        name: name.to_owned(),
        path: PathBuf::from(format!("{name}.map")),
        root: PathBuf::from("test-project"),
        models: Vec::new(),
        unresolved: Vec::new(),
        light: None,
        start: None,
        environment: None,
    }
}

fn model_import(budget: &CpuBudget) -> ModelImport {
    let cancel = CancelToken::new();
    let reservation = budget.reserve(64, &cancel).expect("budget reservation failed");
    let frame = TangentFrame::encode([0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0])
        .expect("tangent frame encoding failed");
    ModelImport {
        key: None,
        from_cache: false,
        model: CompiledModel {
            meshes: vec![CompiledMesh {
                name: None,
                primitives: vec![CompiledPrimitive {
                    positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    attributes: vec![
                        AssetVertexAttributes { frame, uv: [0.0, 0.0] },
                        AssetVertexAttributes { frame, uv: [1.0, 0.0] },
                        AssetVertexAttributes { frame, uv: [0.0, 1.0] },
                    ],
                    indices: vec![0, 1, 2],
                    material: Some(0),
                }],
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
        materials: vec![AssetMaterial {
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
        }],
        textures: Vec::new(),
        material_textures: Vec::new(),
        notes: Vec::new(),
        reservation,
    }
}

#[test]
fn older_open_result_is_superseded() {
    let (mut loader, _requests, results) = Loader::for_test(CpuBudget::new(1 << 20));
    let first = loader
        .request_open(MapTarget::Name("first".to_owned()))
        .expect("first open request failed");
    let second = loader
        .request_open(MapTarget::Name("second".to_owned()))
        .expect("second open request failed");

    results
        .send(FileResult::Opened { ticket: first, result: Ok(OpenedMap::Test), recent: Vec::new() })
        .expect("sending first result failed");
    results
        .send(FileResult::Opened {
            ticket: second,
            result: Ok(OpenedMap::Test),
            recent: Vec::new(),
        })
        .expect("sending second result failed");

    assert!(
        matches!(loader.next_file_result(), Some(FileEvent::Superseded { ticket }) if ticket == first)
    );
    assert!(matches!(
        loader.next_file_result(),
        Some(FileEvent::Opened { ticket, map: OpenedMap::Test, .. }) if ticket == second
    ));
    loader.close(CLOSE_LIMIT);
}

#[test]
fn failed_open_keeps_active_scene() {
    let (mut loader, _requests, results) = Loader::for_test(CpuBudget::new(1 << 20));
    loader.open_test(SceneChanges::default(), Vec::new());
    let before = loader.status();

    let ticket =
        loader.request_open(MapTarget::Name("missing".to_owned())).expect("open request failed");
    results
        .send(FileResult::Opened {
            ticket,
            result: Err(OpenError::NotFound("not found".to_owned())),
            recent: Vec::new(),
        })
        .expect("sending error result failed");

    assert!(matches!(
        loader.next_file_result(),
        Some(FileEvent::OpenFailed { ticket: got, error: OpenError::NotFound(_) }) if got == ticket
    ));
    assert_eq!(loader.status(), before);
    loader.close(CLOSE_LIMIT);
}

#[test]
fn stale_scene_results_are_dropped_after_switch() {
    let budget = CpuBudget::new(1 << 20);
    let (mut loader, _requests, _results) = Loader::for_test(budget.clone());
    let mut world = World::default();

    loader.open_map(empty_map("first"), &mut world);
    let first_scene = loader.status().and_then(|status| status.scene).expect("first scene id");

    loader.open_map(empty_map("second"), &mut world);
    let before = loader.status().expect("second status");

    loader.handle_loaded(
        Loaded::Model {
            scene: first_scene,
            path: PathBuf::from("a.gltf"),
            result: Ok(model_import(&budget)),
        },
        &mut world,
    );

    let after = loader.status().expect("status after stale result");
    assert_eq!(after.jobs_submitted, before.jobs_submitted);
    assert_eq!(after.jobs_waiting, before.jobs_waiting);
    assert_eq!(after.jobs_loaded, before.jobs_loaded);
    assert_eq!(world.snapshot().len(), 0);
    loader.close(CLOSE_LIMIT);
}

#[test]
fn device_ready_cancels_previous_load() {
    let (mut loader, _requests, _results) = Loader::for_test(CpuBudget::new(1 << 20));
    let mut world = World::default();

    loader.open_map(empty_map("first"), &mut world);
    loader.device_recovering();
    loader.open_map(empty_map("second"), &mut world);
    let token = loader.active_cancel_token().expect("active cancel token").clone();
    assert!(!token.is_canceled());

    loader.device_ready(true, &mut world);
    assert!(token.is_canceled());
    loader.close(CLOSE_LIMIT);
}

#[test]
fn pending_open_counts_as_loading() {
    let (mut loader, _requests, results) = Loader::for_test(CpuBudget::new(1 << 20));
    assert!(!loader.is_loading());

    let ticket =
        loader.request_open(MapTarget::Name("sponza".to_owned())).expect("open request failed");
    assert!(loader.status().is_none());
    assert!(loader.is_loading());

    results
        .send(FileResult::Opened { ticket, result: Ok(OpenedMap::Test), recent: Vec::new() })
        .expect("sending opened result failed");
    assert!(matches!(
        loader.next_file_result(),
        Some(FileEvent::Opened { ticket: got, map: OpenedMap::Test, .. }) if got == ticket
    ));
    assert!(!loader.is_loading());
    loader.close(CLOSE_LIMIT);
}

fn opened_project(project: assets::Project) -> OpenedProject {
    OpenedProject {
        recent_projects: vec![project.root().to_owned()],
        project,
        map: OpenedMap::Test,
        recent_maps: Vec::new(),
    }
}

#[test]
fn opened_project_replaces_the_current_project_and_delivers_its_map() {
    let dir = TempDir::new();
    let first = open_project(&dir.0.join("first"));
    let second = open_project(&dir.0.join("second"));
    let (mut loader, _requests, results) = Loader::for_test(CpuBudget::new(1 << 20));
    loader.project = Some(first);

    let ticket =
        loader.request_open_project(second.root().to_owned()).expect("project request failed");
    assert!(loader.is_loading());
    results
        .send(FileResult::ProjectOpened { ticket, result: Ok(opened_project(second.clone())) })
        .expect("sending project result failed");

    assert!(matches!(
        loader.next_file_result(),
        Some(FileEvent::ProjectOpened { ticket: got, map: Some(OpenedMap::Test), .. }) if got == ticket
    ));
    assert_eq!(loader.project(), Some(&second));
    assert_eq!(loader.recent_projects(), [second.root()]);
    assert!(!loader.is_loading());
    loader.close(CLOSE_LIMIT);
}

#[test]
fn superseded_project_open_still_replaces_the_project_without_its_map() {
    let dir = TempDir::new();
    let second = open_project(&dir.0.join("second"));
    let (mut loader, _requests, results) = Loader::for_test(CpuBudget::new(1 << 20));

    let project_ticket =
        loader.request_open_project(second.root().to_owned()).expect("project request failed");
    let map_ticket =
        loader.request_open(MapTarget::Name("later".to_owned())).expect("map request failed");
    results
        .send(FileResult::ProjectOpened {
            ticket: project_ticket,
            result: Ok(opened_project(second.clone())),
        })
        .expect("sending project result failed");
    results
        .send(FileResult::Opened {
            ticket: map_ticket,
            result: Ok(OpenedMap::Test),
            recent: Vec::new(),
        })
        .expect("sending map result failed");

    assert!(matches!(
        loader.next_file_result(),
        Some(FileEvent::ProjectOpened { ticket, map: None, .. }) if ticket == project_ticket
    ));
    assert_eq!(loader.project(), Some(&second));
    assert!(matches!(
        loader.next_file_result(),
        Some(FileEvent::Opened { ticket, .. }) if ticket == map_ticket
    ));
    loader.close(CLOSE_LIMIT);
}

#[test]
fn failed_project_open_keeps_the_project_and_the_active_scene() {
    let dir = TempDir::new();
    let first = open_project(&dir.0.join("first"));
    let (mut loader, _requests, results) = Loader::for_test(CpuBudget::new(1 << 20));
    loader.project = Some(first.clone());
    loader.open_test(SceneChanges::default(), Vec::new());
    let before = loader.status();

    let ticket = loader.request_open_project(dir.0.join("empty")).expect("project request failed");
    results
        .send(FileResult::ProjectOpened {
            ticket,
            result: Err(OpenError::Invalid("no .proj file".to_owned())),
        })
        .expect("sending project error failed");

    assert!(matches!(
        loader.next_file_result(),
        Some(FileEvent::ProjectOpenFailed { ticket: got, .. }) if got == ticket
    ));
    assert_eq!(loader.project(), Some(&first));
    assert_eq!(loader.status(), before);
    assert_eq!(loader.latest_open, None);
    loader.close(CLOSE_LIMIT);
}
