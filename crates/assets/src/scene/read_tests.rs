use std::{assert_matches, ffi::OsString, fs, path::PathBuf};

use super::*;
use crate::{
    project::Project,
    registry::{AssetRegistry, MetaPolicy},
    scene::{CelestialBody, Clouds, MAX_ENTITIES, MAX_PARENT_DEPTH, TimeOfDay},
    test_dir::TempDir,
};

const SCENE_ID: &str = "9f3c2b1e-4a7d-4c55-b0e2-6d1a8f2c7e90";
const MODEL_ID: &str = "3e91c0d4-5b6a-4c7d-8e9f-a0b1c2d3e4f5";
const SKY_ID: &str = "7c1e0f2a-0d7e-4a8e-9a43-3f2b9c51e2d1";
const UNKNOWN_ID: &str = "11111111-2222-4333-8444-555555555555";

const CANONICAL: &str = "SceneId: 9f3c2b1e-4a7d-4c55-b0e2-6d1a8f2c7e90
SceneName: Sponza
Entities:
  - Id: 00000000-0000-4000-8000-000000000001
    Tag: Sun
    Transform:
      Translation: [0.0, 0.0, 0.0]
      Rotation: [-0.4834, 0.239, 0.1477, 0.8285]
      Scale: [1.0, 1.0, 1.0]
    DirectionalLight:
      Color: [1.0, 0.96, 0.9]
      Illuminance: 100000.0
  - Id: 00000000-0000-4000-8000-000000000002
    Tag: Sky
    HdriSky:
      SkyId: 7c1e0f2a-0d7e-4a8e-9a43-3f2b9c51e2d1
      Intensity: 1.0
      Rotation: 0.0
  - Id: 00000000-0000-4000-8000-000000000003
    Tag: Sponza
    Transform:
      Translation: [0.0, 0.0, 0.0]
      Rotation: [0.0, 0.0, 0.0, 1.0]
      Scale: [1.0, 1.0, 1.0]
    Mesh:
      MeshId: 3e91c0d4-5b6a-4c7d-8e9f-a0b1c2d3e4f5
  - Id: 00000000-0000-4000-8000-000000000004
    Tag: Curtains
    Transform:
      Translation: [0.0, 0.0, 0.0]
      Rotation: [0.0, 0.0, 0.0, 1.0]
      Scale: [1.0, 1.0, 1.0]
    Mesh:
      MeshId: 3e91c0d4-5b6a-4c7d-8e9f-a0b1c2d3e4f5
    Parent: 00000000-0000-4000-8000-000000000003
  - Id: 00000000-0000-4000-8000-000000000005
    Tag: Start
    Transform:
      Translation: [-8.0, 2.0, 0.0]
      Rotation: [0.0, 0.7071068, 0.0, 0.7071068]
      Scale: [1.0, 1.0, 1.0]
    Camera:
      IsMain: true
      Fov: 60.0
";

type Check = fn(&SceneError) -> bool;

struct Fixture {
    dir: TempDir,
    project: Project,
    registry: AssetRegistry,
}

impl Fixture {
    fn new() -> Self {
        let dir = TempDir::new();
        for (name, id) in [("models/hall.gltf", MODEL_ID), ("skies/day.hdr", SKY_ID)] {
            let path = dir.0.join(name);
            fs::create_dir_all(path.parent().expect("the asset has a folder"))
                .expect("creating the folder failed");
            fs::write(&path, b"data").expect("writing the asset failed");
            fs::write(dir.0.join(format!("{name}.meta")), format!("Id: {id}\nImport: {{}}\n"))
                .expect("writing the .meta failed");
        }
        let project = dir.open_project();
        let registry = AssetRegistry::scan(&project, MetaPolicy::ReadOnly);
        Self { dir, project, registry }
    }

    fn scene_path(&self) -> PathBuf {
        self.dir.0.join("scenes").join("hall.scn")
    }

    fn write(&self, contents: &[u8]) -> PathBuf {
        let path = self.scene_path();
        fs::create_dir_all(path.parent().expect("the scene has a folder"))
            .expect("creating the folder failed");
        fs::write(&path, contents).expect("writing the scene failed");
        path
    }

    fn read(&self, contents: &[u8]) -> Result<Scene, SceneError> {
        let path = self.write(contents);
        read_scene(&path, &self.project, &self.registry)
    }
}

fn id(number: u32) -> String {
    format!("00000000-0000-4000-8000-{number:012}")
}

fn scene(entities: &[String]) -> String {
    let mut text = format!("SceneId: {SCENE_ID}\nSceneName: Hall\n");
    text.push_str(if entities.is_empty() { "Entities: []\n" } else { "Entities:\n" });
    for entity in entities {
        text.push_str(entity);
    }
    text
}

fn entity(number: u32, extra: &str) -> String {
    let mut text = format!("  - Id: {}\n", id(number));
    for line in extra.lines() {
        text.push_str("    ");
        text.push_str(line);
        text.push('\n');
    }
    text
}

fn child(number: u32, parent: u32) -> String {
    entity(number, &format!("Parent: {}", id(parent)))
}

fn invalid(error: &SceneError, check: fn(&SceneFileProblem) -> bool) -> bool {
    matches!(error, SceneError::Invalid { source, .. } if check(source))
}

#[test]
fn canonical_scene_round_trips_to_identical_bytes() {
    let fixture = Fixture::new();
    let scene = fixture.read(CANONICAL.as_bytes()).expect("reading the canonical scene failed");
    assert_eq!(scene.name, "hall");
    assert_eq!(scene.file.entities.len(), 5);
    let path = fixture.dir.0.join("saved.scn");
    write_scene(&path, &scene.file).expect("writing the scene failed");
    assert_eq!(fs::read_to_string(&path).expect("reading the saved scene failed"), CANONICAL);
}

#[test]
fn hand_written_whole_numbers_gain_a_decimal_point_once() {
    let fixture = Fixture::new();
    let hand_written =
        CANONICAL.replace("Fov: 60.0", "Fov: 60").replace("[1.0, 1.0, 1.0]", "[1, 1, 1]");
    let scene = fixture.read(hand_written.as_bytes()).expect("reading the scene failed");
    let first = scene.file.to_yaml().expect("formatting failed");
    assert_eq!(first, CANONICAL);
    let again = fixture.read(first.as_bytes()).expect("rereading the scene failed");
    assert_eq!(again.file.to_yaml().expect("formatting failed"), first);
}

#[test]
fn read_resolves_models_and_the_sky_through_the_registry() {
    let fixture = Fixture::new();
    let scene = fixture.read(CANONICAL.as_bytes()).expect("reading the canonical scene failed");
    let hall = fixture.registry.asset(scene.models[0].asset.id).expect("the model has no ID");
    assert_eq!(scene.models.len(), 2);
    assert_eq!(scene.models[0].asset, *hall);
    assert_eq!(scene.models[1].asset, *hall);
    assert_eq!(scene.models[0].entity.to_string(), id(3));
    assert_eq!(scene.models[1].entity.to_string(), id(4));
    let sky = scene.sky.expect("the sky didn't resolve");
    assert_eq!(sky.id.to_string(), SKY_ID);
}

#[test]
fn read_rejects_bad_scenes() {
    let mesh = |number| entity(number, &format!("Mesh:\n  MeshId: {MODEL_ID}"));
    let chain = |length: u32| {
        let mut entities = vec![entity(1, "Tag: Root")];
        entities.extend((2..=length + 1).map(|number| child(number, number - 1)));
        scene(&entities)
    };
    let light =
        |number| entity(number, "DirectionalLight:\n  Color: [1, 1, 1]\n  Illuminance: 1000");
    let sky = |number| {
        entity(number, &format!("HdriSky:\n  SkyId: {SKY_ID}\n  Intensity: 1\n  Rotation: 0"))
    };
    let bad_camera =
        |fov: &str| scene(&[entity(1, &format!("Camera:\n  IsMain: true\n  Fov: {fov}"))]);
    let too_many = {
        let mut text = format!("SceneId: {SCENE_ID}\nSceneName: Hall\nEntities:\n");
        for number in 0..=MAX_ENTITIES as u32 {
            text.push_str(&format!("  - Id: {}\n", id(number)));
        }
        text
    };
    let cases: Vec<(&str, String, Check)> = vec![
        ("unknown top-level field", format!("{}Extra: 1\n", scene(&[])), |error| {
            matches!(error, SceneError::UnknownField { .. })
        }),
        ("unknown entity field", scene(&[entity(1, "Colour: red")]), |error| {
            matches!(error, SceneError::UnknownField { line: 5, .. })
        }),
        (
            "unknown component field",
            scene(&[entity(1, "Camera:\n  IsMain: true\n  Fov: 60\n  Zoom: 2")]),
            |error| matches!(error, SceneError::UnknownField { .. }),
        ),
        ("missing scene name", format!("SceneId: {SCENE_ID}\nEntities: []\n"), |error| {
            matches!(error, SceneError::MissingField { field: "SceneName", .. })
        }),
        ("duplicate key", scene(&[entity(1, "Tag: A\nTag: B")]), |error| {
            matches!(error, SceneError::Malformed { .. })
        }),
        ("zero field of view", bad_camera("0"), |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. }))
        }),
        ("not a number", bad_camera("fast"), |error| matches!(error, SceneError::Malformed { .. })),
        ("field of view of 180", bad_camera("180"), |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. }))
        }),
        (
            "negative illuminance",
            scene(&[entity(1, "DirectionalLight:\n  Color: [1, 1, 1]\n  Illuminance: -5")]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "illuminance above the sun cvar range",
            scene(&[entity(
                1,
                "DirectionalLight:
  Color: [1, 1, 1]
  Illuminance: 200001",
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "color above one",
            scene(&[entity(1, "DirectionalLight:\n  Color: [2, 1, 1]\n  Illuminance: 5")]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "sky rotation above 360",
            scene(&[entity(
                1,
                &format!("HdriSky:\n  SkyId: {SKY_ID}\n  Intensity: 1\n  Rotation: 400"),
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "celestial body angular diameter zero",
            scene(&[entity(1, "CelestialBody:\n  AngularDiameter: 0")]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "celestial body angular diameter negative",
            scene(&[entity(1, "CelestialBody:\n  AngularDiameter: -1.5")]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "celestial body angular diameter above 45",
            scene(&[entity(1, "CelestialBody:\n  AngularDiameter: 45.1")]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "celestial body angular diameter NaN",
            scene(&[entity(1, "CelestialBody:\n  AngularDiameter: .nan")]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "celestial body angular diameter Inf",
            scene(&[entity(1, "CelestialBody:\n  AngularDiameter: .inf")]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "clouds coverage negative",
            scene(&[entity(
                1,
                "Clouds:\n  Coverage: -0.1\n  Density: 1.0\n  WindSpeed: 10.0\n  ShadowStrength: 0.5",
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "clouds coverage above 1",
            scene(&[entity(
                1,
                "Clouds:\n  Coverage: 1.1\n  Density: 1.0\n  WindSpeed: 10.0\n  ShadowStrength: 0.5",
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "clouds coverage NaN",
            scene(&[entity(
                1,
                "Clouds:\n  Coverage: .nan\n  Density: 1.0\n  WindSpeed: 10.0\n  ShadowStrength: 0.5",
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "clouds density above 2",
            scene(&[entity(
                1,
                "Clouds:\n  Coverage: 0.5\n  Density: 2.1\n  WindSpeed: 10.0\n  ShadowStrength: 0.5",
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "clouds wind speed above 100",
            scene(&[entity(
                1,
                "Clouds:\n  Coverage: 0.5\n  Density: 1.0\n  WindSpeed: 100.1\n  ShadowStrength: 0.5",
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "clouds shadow strength Inf",
            scene(&[entity(
                1,
                "Clouds:\n  Coverage: 0.5\n  Density: 1.0\n  WindSpeed: 10.0\n  ShadowStrength: .inf",
            )]),
            |error| invalid(error, |problem| matches!(problem, SceneFileProblem::BadValue { .. })),
        ),
        (
            "time of day unknown hours field",
            format!(
                "SceneId: {SCENE_ID}\nSceneName: Hall\nTimeOfDay:\n  Hours: 12\n  Scale: 0\n  Tilt: 23.4\nEntities: []\n"
            ),
            |error| matches!(error, SceneError::UnknownField { .. }),
        ),
        (
            "time of day scale out of range",
            format!(
                "SceneId: {SCENE_ID}\nSceneName: Hall\nTimeOfDay:\n  Scale: 1441\n  Tilt: 23.4\nEntities: []\n"
            ),
            |error| {
                invalid(error, |problem| matches!(problem, SceneFileProblem::BadSceneValue { .. }))
            },
        ),
        (
            "time of day scale NaN",
            format!(
                "SceneId: {SCENE_ID}\nSceneName: Hall\nTimeOfDay:\n  Scale: .nan\n  Tilt: 23.4\nEntities: []\n"
            ),
            |error| {
                invalid(error, |problem| matches!(problem, SceneFileProblem::BadSceneValue { .. }))
            },
        ),
        (
            "time of day tilt out of range",
            format!(
                "SceneId: {SCENE_ID}\nSceneName: Hall\nTimeOfDay:\n  Scale: 0\n  Tilt: 61\nEntities: []\n"
            ),
            |error| {
                invalid(error, |problem| matches!(problem, SceneFileProblem::BadSceneValue { .. }))
            },
        ),
        (
            "duplicate entity ID",
            scene(&[entity(1, "Tag: A"), entity(2, "Tag: B"), entity(1, "Tag: C")]),
            |error| {
                invalid(error, |problem| matches!(problem, SceneFileProblem::DuplicateId { .. }))
            },
        ),
        ("two lights", scene(&[light(1), light(2)]), |error| {
            invalid(error, |problem| {
                matches!(problem, SceneFileProblem::SeveralDirectionalLights { .. })
            })
        }),
        ("two skies", scene(&[sky(1), sky(2)]), |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::SeveralHdriSkies { .. }))
        }),
        (
            "unknown asset ID",
            scene(&[entity(1, &format!("Mesh:\n  MeshId: {UNKNOWN_ID}"))]),
            |error| {
                invalid(error, |problem| matches!(problem, SceneFileProblem::UnknownAsset { .. }))
            },
        ),
        (
            "model that is a sky",
            scene(&[entity(1, &format!("Mesh:\n  MeshId: {SKY_ID}"))]),
            |error| {
                invalid(error, |problem| matches!(problem, SceneFileProblem::WrongAssetKind { .. }))
            },
        ),
        (
            "sky that is a model",
            scene(&[entity(
                1,
                &format!("HdriSky:\n  SkyId: {MODEL_ID}\n  Intensity: 1\n  Rotation: 0"),
            )]),
            |error| {
                invalid(error, |problem| matches!(problem, SceneFileProblem::WrongAssetKind { .. }))
            },
        ),
        ("missing parent", scene(&[mesh(1), child(2, 9)]), |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::MissingParent { .. }))
        }),
        ("self parent", scene(&[child(1, 1)]), |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::SelfParent { .. }))
        }),
        ("parent cycle", scene(&[child(1, 3), child(2, 1), child(3, 2)]), |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::ParentCycle { .. }))
        }),
        ("parent chain too deep", chain(MAX_PARENT_DEPTH as u32 + 1), |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::ParentChainTooDeep { .. }))
        }),
        ("too many entities", too_many, |error| {
            invalid(error, |problem| matches!(problem, SceneFileProblem::TooManyEntities { .. }))
        }),
        ("oversized file", " ".repeat((MAX_SCENE_BYTES + 1) as usize), |error| {
            matches!(error, SceneError::TooLarge { .. })
        }),
        (
            "alias bomb",
            format!("SceneId: {SCENE_ID}\nSceneName: &a Hall\nEntities:\n  - Id: *a\n  - Id: *a\n"),
            |error| matches!(error, SceneError::Malformed { .. }),
        ),
        (
            "deep nesting",
            format!(
                "SceneId: {SCENE_ID}\nSceneName: Hall\nEntities: {}{}\n",
                "[".repeat(200),
                "]".repeat(200)
            ),
            |error| matches!(error, SceneError::Malformed { .. }),
        ),
    ];
    let fixture = Fixture::new();
    for (name, contents, expected) in cases {
        let error = fixture.read(contents.as_bytes()).expect_err("a bad scene was read");
        assert!(expected(&error), "{name}: {error:?}");
    }
}

#[test]
fn read_accepts_a_parent_chain_at_the_depth_limit_in_any_order() {
    let fixture = Fixture::new();
    let mut entities = vec![entity(1, "Tag: Root")];
    entities.extend((2..=MAX_PARENT_DEPTH as u32 + 1).map(|number| child(number, number - 1)));
    entities.reverse();
    fixture.read(scene(&entities).as_bytes()).expect("a chain at the limit was rejected");
}

#[test]
fn read_names_the_entity_and_the_asset_that_failed() {
    let fixture = Fixture::new();
    let text = scene(&[entity(7, &format!("Tag: Hall\nMesh:\n  MeshId: {UNKNOWN_ID}"))]);
    let message = fixture.read(text.as_bytes()).expect_err("an unknown asset was read").to_string();
    for part in [id(7).as_str(), "Hall", UNKNOWN_ID, "hall.scn"] {
        assert!(message.contains(part), "{part} is missing from: {message}");
    }
}

#[test]
fn read_rejects_a_scene_outside_the_project() {
    let fixture = Fixture::new();
    let outside = TempDir::new();
    let path = outside.0.join("away.scn");
    fs::write(&path, scene(&[])).expect("writing the scene failed");
    let error = read_scene(&path, &fixture.project, &fixture.registry)
        .expect_err("a scene outside the project was read");
    assert_matches!(error, SceneError::OutsideProject { .. }, "{error:?}");
}

#[test]
fn read_resolves_a_relative_path_against_the_project_root() {
    let fixture = Fixture::new();
    fixture.write(CANONICAL.as_bytes());
    let relative = Path::new("scenes").join("hall.scn");
    let scene = read_scene(&relative, &fixture.project, &fixture.registry)
        .expect("reading a relative path failed");
    assert_eq!(scene.path, fixture.scene_path());
}

#[test]
fn read_rejects_a_relative_path_that_leaves_the_project() {
    let fixture = Fixture::new();
    let outside = TempDir::new();
    fs::write(outside.0.join("away.scn"), scene(&[])).expect("writing the scene failed");
    let folder = outside.0.file_name().expect("the folder has a name");
    let relative = Path::new("..").join(folder).join("away.scn");
    let error = read_scene(&relative, &fixture.project, &fixture.registry)
        .expect_err("a scene outside the project was read");
    assert_matches!(error, SceneError::OutsideProject { .. }, "{error:?}");
}

#[test]
fn read_rejects_a_file_without_the_scene_extension() {
    let fixture = Fixture::new();
    let path = fixture.dir.0.join("hall.txt");
    fs::write(&path, scene(&[])).expect("writing the file failed");
    let error = read_scene(&path, &fixture.project, &fixture.registry)
        .expect_err("a non-scene file was read");
    assert_matches!(error, SceneError::NotAScene { .. }, "{error:?}");
}

#[test]
fn write_replaces_the_scene_and_leaves_no_temporary_file() {
    let fixture = Fixture::new();
    let path = fixture.write(b"old");
    let scene = fixture.read(CANONICAL.as_bytes()).expect("reading the canonical scene failed");
    write_scene(&path, &scene.file).expect("writing the scene failed");
    assert_eq!(fs::read_to_string(&path).expect("reading failed"), CANONICAL);
    let names: Vec<_> = fs::read_dir(path.parent().expect("the scene has a folder"))
        .expect("listing failed")
        .map(|entry| entry.expect("reading an entry failed").file_name())
        .collect();
    assert_eq!(names, [OsString::from("hall.scn")]);
}

#[test]
fn celestial_body_round_trips_through_yaml() {
    let fixture = Fixture::new();
    let text = scene(&[entity(1, "Tag: Sun\nCelestialBody:\n  AngularDiameter: 0.533")]);
    let loaded = fixture.read(text.as_bytes()).expect("reading celestial body scene failed");
    assert_eq!(
        loaded.file.entities[0].celestial_body,
        Some(CelestialBody { angular_diameter: 0.533 })
    );
    let yaml = loaded.file.to_yaml().expect("serializing celestial body failed");
    assert_eq!(yaml, text);
}

#[test]
fn clouds_round_trips_through_yaml() {
    let fixture = Fixture::new();
    let text = scene(&[entity(
        1,
        "Tag: Clouds\nClouds:\n  Coverage: 0.48\n  Density: 1.0\n  WindSpeed: 15.0\n  ShadowStrength: 0.85",
    )]);
    let loaded = fixture.read(text.as_bytes()).expect("reading clouds scene failed");
    assert_eq!(
        loaded.file.entities[0].clouds,
        Some(Clouds { coverage: 0.48, density: 1.0, wind_speed: 15.0, shadow_strength: 0.85 })
    );
    let yaml = loaded.file.to_yaml().expect("serializing clouds failed");
    assert_eq!(yaml, text);
}

#[test]
fn time_of_day_round_trips_through_yaml() {
    let fixture = Fixture::new();
    let text = format!(
        "SceneId: {SCENE_ID}\nSceneName: Hall\nTimeOfDay:\n  Scale: 60.0\n  Tilt: 23.4\nEntities: []\n"
    );
    let loaded = fixture.read(text.as_bytes()).expect("reading time of day scene failed");
    assert_eq!(loaded.file.time_of_day, Some(TimeOfDay { scale: 60.0, tilt: 23.4 }));
    assert_eq!(loaded.file.to_yaml().expect("serializing time of day failed"), text);
}

#[test]
fn write_to_a_missing_folder_fails_without_creating_it() {
    let fixture = Fixture::new();
    let scene = fixture.read(CANONICAL.as_bytes()).expect("reading the canonical scene failed");
    let path = fixture.dir.0.join("nowhere").join("a.scn");
    let error = write_scene(&path, &scene.file).expect_err("a scene was written to nowhere");
    assert_matches!(error, SceneError::Write { .. }, "{error:?}");
    assert!(!fixture.dir.0.join("nowhere").exists());
}
