use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use assets::MetaPolicy;

use super::{
    files::{
        FileResult, MAX_FILE_REQUESTS, MapFiles, MapTarget, OpenError, OpenedMap, RequestError,
        Ticket,
    },
    test_dir::{TempDir, open_project},
};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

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

    let files = MapFiles::start(Some(project), MetaPolicy::Create, None, Arc::new(|| {}))
        .expect("starting map-files failed");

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
    let files = MapFiles::start(None, MetaPolicy::Create, None, Arc::new(|| {}))
        .expect("starting map-files failed");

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

    let files = MapFiles::start(
        Some(project.clone()),
        MetaPolicy::Create,
        Some(recent_path.clone()),
        Arc::new(|| {}),
    )
    .expect("starting map-files failed");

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

    let reloaded =
        MapFiles::start(Some(project), MetaPolicy::Create, Some(recent_path), Arc::new(|| {}))
            .expect("restarting map-files failed");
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
        let files = MapFiles::start(Some(project.clone()), policy, None, Arc::new(|| {}))
            .expect("starting map-files failed");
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
