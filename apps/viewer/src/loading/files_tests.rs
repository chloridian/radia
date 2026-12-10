use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use assets::{MetaPolicy, Project, RecentProjects};

use super::{
    files::{
        FileResult, MAX_FILE_REQUESTS, MapFiles, MapTarget, OpenError, OpenedMap, OpenedProject,
        RequestError, Ticket,
    },
    test_dir::{TempDir, open_project},
};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

fn start_files(
    project: Option<Project>,
    policy: MetaPolicy,
    recent_maps_path: Option<PathBuf>,
) -> MapFiles {
    MapFiles::start(
        project,
        policy,
        recent_maps_path,
        RecentProjects::default(),
        None,
        Arc::new(|| {}),
    )
    .expect("starting map-files failed")
}

fn write_map(dir: &Path, stem: &str, contents: &str) -> PathBuf {
    fs::create_dir_all(dir.join(stem)).expect("creating map folder failed");
    let path = dir.join(format!("{stem}.map"));
    fs::write(&path, contents).expect("writing map failed");
    path
}

#[test]
fn open_cases_return_expected_results() {
    let dir = TempDir::new();
    let root = dir.0.join("project");
    let project = open_project(&root);
    write_map(&root, "sponza", r#"{"version": 1, "models": []}"#);
    let broken = write_map(&root, "broken", "not json");
    let missing_path = root.join("missing.map");
    let outside = write_map(&dir.0, "outside", r#"{"version": 1, "models": []}"#);

    let files = start_files(Some(project), MetaPolicy::Create, None);

    type Check = fn(&Result<OpenedMap, OpenError>) -> bool;
    let cases: [(MapTarget, Check); 8] = [
        (MapTarget::Name("test".to_owned()), |result| matches!(result, Ok(OpenedMap::Test))),
        (MapTarget::Name("shadow_test".to_owned()), |result| {
            matches!(result, Ok(OpenedMap::ShadowTest))
        }),
        (MapTarget::Name("culling_stress".to_owned()), |result| {
            matches!(result, Ok(OpenedMap::CullingStress))
        }),
        (
            MapTarget::Name("sponza".to_owned()),
            |result| matches!(result, Ok(OpenedMap::File(file)) if file.name == "sponza"),
        ),
        (MapTarget::Name("unknown".to_owned()), |result| {
            matches!(result, Err(OpenError::NotFound(_)))
        }),
        (MapTarget::Path(missing_path), |result| matches!(result, Err(OpenError::NotFound(_)))),
        (MapTarget::Path(broken), |result| matches!(result, Err(OpenError::Invalid(_)))),
        (MapTarget::Path(outside), |result| matches!(result, Err(OpenError::Invalid(_)))),
    ];

    for (index, (target, check)) in cases.into_iter().enumerate() {
        let ticket = Ticket::new((index + 1) as u64);
        files.open(ticket, target).expect("sending open request failed");
        let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving open result failed");
        let FileResult::Opened { ticket: got_ticket, result, .. } = received else {
            panic!("case {index}: expected Opened result");
        };
        assert_eq!(got_ticket, ticket);
        assert!(check(&result), "case {index}: unexpected result {result:?}");
    }

    files.close(TEST_TIMEOUT);
}

#[test]
fn without_a_project_maps_are_unavailable() {
    let dir = TempDir::new();
    let map = write_map(&dir.0, "sponza", r#"{"version": 1, "models": []}"#);
    let files = start_files(None, MetaPolicy::Create, None);

    files.list(Ticket::new(1)).expect("sending list request failed");
    let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving list result failed");
    let FileResult::Listed { result, recent, .. } = received else {
        panic!("expected Listed result");
    };
    assert_eq!(result, Ok(Vec::new()));
    assert!(recent.is_empty());

    let targets = [MapTarget::Name("sponza".to_owned()), MapTarget::Path(map)];
    for (index, target) in targets.into_iter().enumerate() {
        files.open(Ticket::new(index as u64 + 2), target).expect("sending open request failed");
        let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving open result failed");
        let FileResult::Opened { result, .. } = received else {
            panic!("expected Opened result");
        };
        assert!(result.is_err(), "case {index}: a map opened without a project");
    }

    files.close(TEST_TIMEOUT);
}

#[test]
fn opening_file_map_records_recent_and_test_scene_does_not() {
    let dir = TempDir::new();
    let root = dir.0.join("project");
    let project = open_project(&root);
    write_map(&root, "sponza", r#"{"version": 1, "models": []}"#);
    let recent_path = dir.0.join("cache").join("recent_maps.json");

    let files = start_files(Some(project.clone()), MetaPolicy::Create, Some(recent_path.clone()));

    files.open(Ticket::new(1), MapTarget::Name("test".to_owned())).expect("sending open failed");
    let FileResult::Opened { result, recent, .. } =
        files.recv_timeout(TEST_TIMEOUT).expect("receiving open failed")
    else {
        panic!("expected Opened result");
    };
    assert!(matches!(result, Ok(OpenedMap::Test)));
    assert!(recent.is_empty());

    files.open(Ticket::new(2), MapTarget::Name("sponza".to_owned())).expect("sending open failed");
    let FileResult::Opened { result, recent, .. } =
        files.recv_timeout(TEST_TIMEOUT).expect("receiving open failed")
    else {
        panic!("expected Opened result");
    };
    let Ok(OpenedMap::File(file)) = result else {
        panic!("expected OpenedMap::File");
    };
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].name, "sponza");
    assert_eq!(recent[0].path, file.path);

    files.list(Ticket::new(3)).expect("sending list failed");
    let FileResult::Listed { recent: listed_recent, .. } =
        files.recv_timeout(TEST_TIMEOUT).expect("receiving list failed")
    else {
        panic!("expected Listed result");
    };
    assert_eq!(listed_recent, recent);
    files.close(TEST_TIMEOUT);

    let reloaded = start_files(Some(project), MetaPolicy::Create, Some(recent_path));
    reloaded.list(Ticket::new(1)).expect("sending list failed");
    let FileResult::Listed { recent: persisted, .. } =
        reloaded.recv_timeout(TEST_TIMEOUT).expect("receiving list failed")
    else {
        panic!("expected Listed result");
    };
    assert_eq!(persisted, recent);
    reloaded.close(TEST_TIMEOUT);
}

#[test]
fn full_request_queue_returns_busy() {
    let (files, _requests, _results) = MapFiles::without_thread();
    for index in 0..MAX_FILE_REQUESTS {
        files
            .open(Ticket::new(index as u64 + 1), MapTarget::Name("test".to_owned()))
            .expect("queue should accept up to MAX_FILE_REQUESTS");
    }
    let error = files
        .open(Ticket::new(MAX_FILE_REQUESTS as u64 + 1), MapTarget::Name("test".to_owned()))
        .expect_err("full queue should return Busy");
    assert_eq!(error, RequestError::Busy);
}

#[test]
fn map_target_from_arg_classifies_names_and_paths() {
    let cases = [
        ("test", MapTarget::Name("test".to_owned())),
        ("shadow_test", MapTarget::Name("shadow_test".to_owned())),
        ("culling_stress", MapTarget::Name("culling_stress".to_owned())),
        ("sponza", MapTarget::Name("sponza".to_owned())),
        ("sponza.map", MapTarget::Path(PathBuf::from("sponza.map"))),
        ("maps/sponza", MapTarget::Path(PathBuf::from("maps/sponza"))),
        (r"maps\sponza", MapTarget::Path(PathBuf::from(r"maps\sponza"))),
        ("C:sponza", MapTarget::Path(PathBuf::from("C:sponza"))),
    ];
    for (value, expected) in cases {
        assert_eq!(MapTarget::from_arg(value), expected, "value={value:?}");
    }
}

#[test]
fn headless_policy_writes_no_meta_files_and_the_default_policy_creates_them() {
    let dir = TempDir::new();
    let root = dir.0.join("project");
    let project = open_project(&root);
    let map = write_map(&root, "place", r#"{"version": 1, "models": ["a.gltf"]}"#);
    let model = root.join("place").join("a.gltf");
    fs::write(&model, b"data").expect("writing model failed");
    let meta = root.join("place").join("a.gltf.meta");

    for (policy, models, unresolved) in [(MetaPolicy::ReadOnly, 0, 1), (MetaPolicy::Create, 1, 0)] {
        let files = start_files(Some(project.clone()), policy, None);
        files.open(Ticket::new(1), MapTarget::Path(map.clone())).expect("sending open failed");
        let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving open result failed");
        let FileResult::Opened { result: Ok(OpenedMap::File(file)), .. } = received else {
            panic!("{policy:?}: expected an opened map");
        };
        assert_eq!(file.models.len(), models, "{policy:?}");
        assert_eq!(file.unresolved.len(), unresolved, "{policy:?}");
        assert_eq!(meta.exists(), policy == MetaPolicy::Create, "{policy:?}");
        files.close(TEST_TIMEOUT);
    }
}

const EMPTY_MAP: &str = r#"{"version": 1, "models": []}"#;

fn project_with_maps(root: &Path, maps: &[&str]) -> Project {
    let project = open_project(root);
    for stem in ["sponza"].iter().chain(maps) {
        write_map(root, stem, EMPTY_MAP);
    }
    project
}

fn open_project_at(files: &MapFiles, ticket: u64, path: &Path) -> Result<OpenedProject, OpenError> {
    files
        .open_project(Ticket::new(ticket), path.to_owned())
        .expect("sending project request failed");
    match files.recv_timeout(TEST_TIMEOUT).expect("receiving project result failed") {
        FileResult::ProjectOpened { result, .. } => result,
        other => panic!("expected ProjectOpened result, got {other:?}"),
    }
}

fn open_map_named(files: &MapFiles, ticket: u64, name: &str) -> Result<OpenedMap, OpenError> {
    files
        .open(Ticket::new(ticket), MapTarget::Name(name.to_owned()))
        .expect("sending open request failed");
    match files.recv_timeout(TEST_TIMEOUT).expect("receiving open result failed") {
        FileResult::Opened { result, .. } => result,
        other => panic!("expected Opened result, got {other:?}"),
    }
}

#[test]
fn opening_a_project_switches_the_files_thread_and_records_it() {
    let dir = TempDir::new();
    let first = project_with_maps(&dir.0.join("first"), &["first_only"]);
    let second = project_with_maps(&dir.0.join("second"), &["second_only"]);
    let recent_path = dir.0.join("cache").join("recent_projects.json");
    let mut recent = RecentProjects::default();
    recent.record(first.root().to_owned());
    let files = MapFiles::start(
        Some(first.clone()),
        MetaPolicy::Create,
        None,
        recent,
        Some(recent_path.clone()),
        Arc::new(|| {}),
    )
    .expect("starting map-files failed");

    let opened = open_project_at(&files, 1, second.root()).expect("opening the project failed");

    assert_eq!(opened.project, second);
    let OpenedMap::File(startup) = &opened.map else {
        panic!("expected the startup map");
    };
    assert_eq!(startup.path, second.root().join("sponza.map"));
    assert_eq!(opened.recent_projects, [second.root(), first.root()]);
    assert_eq!(opened.recent_maps.len(), 1);
    assert!(open_map_named(&files, 2, "second_only").is_ok());
    assert!(matches!(open_map_named(&files, 3, "first_only"), Err(OpenError::NotFound(_))));
    assert_eq!(RecentProjects::load(&recent_path).entries(), [second.root(), first.root()]);
    files.close(TEST_TIMEOUT);
}

#[test]
fn failed_project_open_keeps_the_current_project_and_records_nothing() {
    let dir = TempDir::new();
    let current = project_with_maps(&dir.0.join("current"), &[]);
    let empty = dir.0.join("empty");
    fs::create_dir_all(&empty).expect("creating folder failed");
    let no_startup = dir.0.join("no_startup");
    open_project(&no_startup);
    let broken_startup = dir.0.join("broken_startup");
    open_project(&broken_startup);
    write_map(&broken_startup, "sponza", "not json");
    let recent_path = dir.0.join("recent_projects.json");
    let files = MapFiles::start(
        Some(current.clone()),
        MetaPolicy::Create,
        None,
        RecentProjects::default(),
        Some(recent_path.clone()),
        Arc::new(|| {}),
    )
    .expect("starting map-files failed");

    for (index, folder) in
        [empty, no_startup, broken_startup, dir.0.join("missing")].into_iter().enumerate()
    {
        let result = open_project_at(&files, index as u64 + 1, &folder);
        assert!(matches!(result, Err(OpenError::Invalid(_))), "{folder:?}: {result:?}");
    }

    assert!(
        matches!(open_map_named(&files, 10, "sponza"), Ok(OpenedMap::File(file)) if file.root == current.root())
    );
    assert!(!recent_path.exists());
    files.close(TEST_TIMEOUT);
}
