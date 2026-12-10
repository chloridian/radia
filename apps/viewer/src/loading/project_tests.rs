use std::fs;

use assets::RecentProjects;

use super::{
    project::open_launch_project,
    test_dir::{TempDir, open_project},
};

#[test]
fn requested_project_opens_and_is_recorded_as_recent() {
    let dir = TempDir::new();
    let root = dir.0.join("game");
    let expected = open_project(&root);
    let recent_path = dir.0.join("cache").join("recent_projects.json");

    let opened = open_launch_project(Some(&root), Some(&recent_path))
        .expect("opening the requested project failed");

    assert_eq!(opened, Some(expected.clone()));
    assert_eq!(RecentProjects::load(&recent_path).most_recent(), Some(expected.root()));
}

#[test]
fn invalid_requested_project_fails_and_records_nothing() {
    let dir = TempDir::new();
    let empty = dir.0.join("empty");
    fs::create_dir_all(&empty).expect("creating folder failed");
    let recent_path = dir.0.join("recent_projects.json");

    let error = open_launch_project(Some(&empty), Some(&recent_path))
        .expect_err("a folder without a manifest was opened");

    assert!(format!("{error:#}").contains("no .proj file"), "{error:#}");
    assert!(!recent_path.exists());
}
