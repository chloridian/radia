use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use super::files::{
    FileResult, MAX_FILE_REQUESTS, MapFiles, MapTarget, OpenError, OpenedMap, RequestError, Ticket,
};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("radia-viewer-files-{}-{id}", process::id()));
        fs::create_dir_all(&path).expect("creating temp dir failed");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            assert_eq!(error.kind(), io::ErrorKind::NotFound);
        }
    }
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
    let library = dir.0.join("library");
    fs::create_dir_all(&library).expect("creating library failed");
    write_map(&library, "sponza", r#"{"version": 1, "models": []}"#);
    let broken = write_map(&dir.0, "broken", "not json");
    let missing_path = dir.0.join("missing.map");

    let files = MapFiles::start(library, None, Arc::new(|| {})).expect("starting map-files failed");

    type Check = fn(&Result<OpenedMap, OpenError>) -> bool;
    let cases: [(MapTarget, Check); 7] = [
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
fn listing_missing_library_returns_empty() {
    let dir = TempDir::new();
    let missing = dir.0.join("no-library");
    let files = MapFiles::start(missing, None, Arc::new(|| {})).expect("starting map-files failed");

    let ticket = Ticket::new(1);
    files.list(ticket).expect("sending list request failed");
    let received = files.recv_timeout(TEST_TIMEOUT).expect("receiving list result failed");
    let FileResult::Listed { ticket: got_ticket, result, recent } = received else {
        panic!("expected Listed result");
    };
    assert_eq!(got_ticket, ticket);
    assert_eq!(result, Ok(Vec::new()));
    assert!(recent.is_empty());

    files.close(TEST_TIMEOUT);
}

#[test]
fn opening_file_map_records_recent_and_test_scene_does_not() {
    let dir = TempDir::new();
    let library = dir.0.join("library");
    fs::create_dir_all(&library).expect("creating library failed");
    write_map(&library, "sponza", r#"{"version": 1, "models": []}"#);
    let recent_path = dir.0.join("cache").join("recent_maps.json");

    let files = MapFiles::start(library.clone(), Some(recent_path.clone()), Arc::new(|| {}))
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

    let reloaded = MapFiles::start(library, Some(recent_path), Arc::new(|| {}))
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
