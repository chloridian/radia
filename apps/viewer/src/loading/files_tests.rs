use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use assets::{MetaPolicy, Project, RecentProjects};

use super::{
    files::{
        FileResult, MAX_FILE_REQUESTS, OpenError, OpenedProject, OpenedScene, RequestError,
        SceneFiles, SceneTarget, Ticket,
    },
    test_dir::{TempDir, open_project},
};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);
const EMPTY_SCENE: &str =
    "SceneId: 9f3c2b1e-4a7d-4c55-b0e2-6d1a8f2c7e90\nSceneName: Empty\nEntities: []\n";
const TOO_BRIGHT_SCENE: &str = "SceneId: 9f3c2b1e-4a7d-4c55-b0e2-6d1a8f2c7e91
SceneName: Bright
Entities:
  - Id: 9f3c2b1e-4a7d-4c55-b0e2-6d1a8f2c7e92
    Transform:
      Translation: [0.0, 0.0, 0.0]
      Rotation: [0.0, 0.0, 0.0, 1.0]
      Scale: [1.0, 1.0, 1.0]
    DirectionalLight:
      Color: [1.0, 1.0, 1.0]
      Illuminance: 300000.0
";

fn start_files(
    project: Option<Project>,
    recent_projects: RecentProjects,
    recent_projects_path: Option<PathBuf>,
) -> SceneFiles {
    SceneFiles::start(
        project,
        MetaPolicy::Create,
        recent_projects,
        recent_projects_path,
        Arc::new(|| {}),
    )
    .expect("starting scene-files failed")
}

fn write_scene(dir: &Path, name: &str, contents: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("creating scene folder failed");
    let path = dir.join(format!("{name}.scn"));
    fs::write(&path, contents).expect("writing scene failed");
    path
}

fn open_project_at(
    files: &SceneFiles,
    ticket: u64,
    path: &Path,
) -> Result<OpenedProject, OpenError> {
    files
        .open_project(Ticket::new(ticket), path.to_owned())
        .expect("sending project request failed");
    match files.recv_timeout(TEST_TIMEOUT).expect("receiving project result failed") {
        FileResult::ProjectOpened { result, .. } => result,
        other => panic!("expected ProjectOpened result, got {other:?}"),
    }
}

fn open_scene_named(files: &SceneFiles, ticket: u64, name: &str) -> Result<OpenedScene, OpenError> {
    files
        .open(Ticket::new(ticket), SceneTarget::Name(name.to_owned()))
        .expect("sending open request failed");
    match files.recv_timeout(TEST_TIMEOUT).expect("receiving open result failed") {
        FileResult::Opened { result, .. } => result,
        other => panic!("expected Opened result, got {other:?}"),
    }
}

fn project_with_scenes(root: &Path, scenes: &[&str]) -> Project {
    let project = open_project(root);
    for name in ["sponza"].iter().chain(scenes) {
        write_scene(&root.join("scenes"), name, EMPTY_SCENE);
    }
    project
}

#[test]
fn open_cases_return_expected_results() {
    let dir = TempDir::new();
    let root = dir.0.join("project");
    let project = open_project(&root);
    write_scene(&root.join("scenes"), "sponza", EMPTY_SCENE);
    let broken = write_scene(&root.join("scenes"), "broken", "not yaml: [");
    let missing = root.join("scenes").join("missing.scn");
    let outside = write_scene(&dir.0, "outside", EMPTY_SCENE);

    let files = start_files(Some(project), RecentProjects::default(), None);

    type Check = fn(&Result<OpenedScene, OpenError>) -> bool;
    let cases: [(SceneTarget, Check); 8] = [
        (SceneTarget::Name("test".to_owned()), |result| matches!(result, Ok(OpenedScene::Test))),
        (SceneTarget::Name("shadow_test".to_owned()), |result| {
            matches!(result, Ok(OpenedScene::ShadowTest))
        }),
        (SceneTarget::Name("culling_stress".to_owned()), |result| {
            matches!(result, Ok(OpenedScene::CullingStress))
        }),
        (
            SceneTarget::Name("sponza".to_owned()),
            |result| matches!(result, Ok(OpenedScene::File { scene, .. }) if scene.name == "sponza"),
        ),
        (SceneTarget::Name("unknown".to_owned()), |result| {
            matches!(result, Err(OpenError::NotFound(_)))
        }),
        (SceneTarget::Path(missing), |result| matches!(result, Err(OpenError::NotFound(_)))),
        (SceneTarget::Path(broken), |result| matches!(result, Err(OpenError::Invalid(_)))),
        (SceneTarget::Path(outside), |result| matches!(result, Err(OpenError::Invalid(_)))),
    ];

    for (index, (target, check)) in cases.into_iter().enumerate() {
        let ticket = Ticket::new((index + 1) as u64);
        files.open(ticket, target).expect("sending open request failed");
        let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving open result failed");
        let FileResult::Opened { ticket: got_ticket, result } = received else {
            panic!("case {index}: expected Opened result");
        };
        assert_eq!(got_ticket, ticket);
        assert!(check(&result), "case {index}: unexpected result {result:?}");
    }

    files.close(TEST_TIMEOUT);
}

#[test]
fn without_a_project_scenes_are_unavailable() {
    let dir = TempDir::new();
    let scene = write_scene(&dir.0, "sponza", EMPTY_SCENE);
    let files = start_files(None, RecentProjects::default(), None);

    files.list(Ticket::new(1)).expect("sending list request failed");
    let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving list result failed");
    let FileResult::Listed { result, .. } = received else {
        panic!("expected Listed result");
    };
    assert_eq!(result.expect("listing failed"), Vec::new());

    let targets = [SceneTarget::Name("sponza".to_owned()), SceneTarget::Path(scene)];
    for (index, target) in targets.into_iter().enumerate() {
        files.open(Ticket::new(index as u64 + 2), target).expect("sending open request failed");
        let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving open result failed");
        let FileResult::Opened { result, .. } = received else {
            panic!("expected Opened result");
        };
        assert!(result.is_err(), "case {index}: a scene opened without a project");
    }

    files.close(TEST_TIMEOUT);
}

#[test]
fn listing_returns_the_project_scenes_sorted_by_name() {
    let dir = TempDir::new();
    let project = project_with_scenes(&dir.0.join("project"), &["atrium"]);
    let files = start_files(Some(project), RecentProjects::default(), None);

    files.list(Ticket::new(1)).expect("sending list request failed");
    let FileResult::Listed { result, .. } =
        files.recv_timeout(TEST_TIMEOUT).expect("receiving list result failed")
    else {
        panic!("expected Listed result");
    };
    let names: Vec<_> =
        result.expect("listing failed").into_iter().map(|scene| scene.name).collect();
    assert_eq!(names, ["atrium", "sponza"]);
    files.close(TEST_TIMEOUT);
}

#[test]
fn full_request_queue_returns_busy() {
    let (files, _requests, _results) = SceneFiles::without_thread();
    for index in 0..MAX_FILE_REQUESTS {
        files
            .open(Ticket::new(index as u64 + 1), SceneTarget::Name("test".to_owned()))
            .expect("queue should accept up to MAX_FILE_REQUESTS");
    }
    let error = files
        .open(Ticket::new(MAX_FILE_REQUESTS as u64 + 1), SceneTarget::Name("test".to_owned()))
        .expect_err("full queue should return Busy");
    assert_eq!(error, RequestError::Busy);
}

#[test]
fn scene_target_from_arg_classifies_names_and_paths() {
    let cases = [
        ("test", SceneTarget::Name("test".to_owned())),
        ("shadow_test", SceneTarget::Name("shadow_test".to_owned())),
        ("culling_stress", SceneTarget::Name("culling_stress".to_owned())),
        ("sponza", SceneTarget::Name("sponza".to_owned())),
        ("sponza.scn", SceneTarget::Path(PathBuf::from("sponza.scn"))),
        ("scenes/sponza", SceneTarget::Path(PathBuf::from("scenes/sponza"))),
        (r"scenes\sponza", SceneTarget::Path(PathBuf::from(r"scenes\sponza"))),
        ("C:sponza", SceneTarget::Path(PathBuf::from("C:sponza"))),
    ];
    for (value, expected) in cases {
        assert_eq!(SceneTarget::from_arg(value), expected, "value={value:?}");
    }
}

#[test]
fn opening_a_project_switches_the_files_thread_and_records_it() {
    let dir = TempDir::new();
    let first = project_with_scenes(&dir.0.join("first"), &["first_only"]);
    let second = project_with_scenes(&dir.0.join("second"), &["second_only"]);
    let recent_path = dir.0.join("cache").join("recent_projects.json");
    let mut recent = RecentProjects::default();
    recent.record(first.root().to_owned());
    let files = start_files(Some(first.clone()), recent, Some(recent_path.clone()));

    let opened = open_project_at(&files, 1, second.root()).expect("opening the project failed");

    assert_eq!(opened.project, second);
    let OpenedScene::File { scene, .. } = &opened.scene else {
        panic!("expected the startup scene");
    };
    assert_eq!(scene.path, second.root().join("scenes").join("sponza.scn"));
    assert_eq!(opened.recent_projects, [second.root(), first.root()]);
    assert!(open_scene_named(&files, 2, "second_only").is_ok());
    assert!(matches!(open_scene_named(&files, 3, "first_only"), Err(OpenError::NotFound(_))));
    assert_eq!(RecentProjects::load(&recent_path).entries(), [second.root(), first.root()]);
    files.close(TEST_TIMEOUT);
}

#[test]
fn failed_project_open_keeps_the_current_project_and_records_nothing() {
    let dir = TempDir::new();
    let current = project_with_scenes(&dir.0.join("current"), &[]);
    let empty = dir.0.join("empty");
    fs::create_dir_all(&empty).expect("creating folder failed");
    let no_startup = dir.0.join("no_startup");
    open_project(&no_startup);
    let broken_startup = dir.0.join("broken_startup");
    open_project(&broken_startup);
    write_scene(&broken_startup.join("scenes"), "sponza", "not yaml: [");
    let too_bright = dir.0.join("too_bright");
    open_project(&too_bright);
    write_scene(&too_bright.join("scenes"), "sponza", TOO_BRIGHT_SCENE);
    let recent_path = dir.0.join("recent_projects.json");
    let files =
        start_files(Some(current.clone()), RecentProjects::default(), Some(recent_path.clone()));

    for (index, folder) in [empty, no_startup, broken_startup, too_bright, dir.0.join("missing")]
        .into_iter()
        .enumerate()
    {
        let result = open_project_at(&files, index as u64 + 1, &folder);
        assert!(matches!(result, Err(OpenError::Invalid(_))), "{folder:?}: {result:?}");
    }

    assert!(
        matches!(open_scene_named(&files, 10, "sponza"), Ok(OpenedScene::File { scene, .. }) if scene.root == current.root())
    );
    assert!(!recent_path.exists());
    files.close(TEST_TIMEOUT);
}
