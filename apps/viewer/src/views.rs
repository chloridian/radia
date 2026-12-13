use assets::SceneFile;
use glam::Vec3;
use tracing::{debug, info};
use world::World;

use crate::navigation::Navigation;

pub const MAX_VIEWS: usize = 64;
pub const MIN_VIEW_FOV_DEGREES: f32 = 30.0;
pub const MAX_VIEW_FOV_DEGREES: f32 = 100.0;
const DEFAULT_CAMERA_NAME: &str = "Camera";

#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub name: String,
    pub position: Vec3,
    pub forward: Vec3,
    pub fov_degrees: Option<f32>,
}

impl View {
    pub fn navigation(&self) -> Navigation {
        Navigation::looking_at(self.position, self.position + self.forward)
    }
}

pub fn fallback_view() -> View {
    View {
        name: "Start".to_owned(),
        position: Vec3::new(0.0, 1.7, 5.0),
        forward: Vec3::NEG_Z,
        fov_degrees: None,
    }
}

pub fn from_scene(file: &SceneFile, world: &World) -> Vec<View> {
    let cameras = file.entities.iter().filter_map(|entity| {
        let camera = entity.camera?;
        let matrix = world.world_matrix(entity.id)?;
        Some((camera, entity.tag.as_deref(), matrix))
    });
    let (main, others): (Vec<_>, Vec<_>) = cameras.partition(|(camera, ..)| camera.is_main);
    let mut views: Vec<View> = Vec::new();
    let mut dropped = 0usize;
    for (camera, tag, matrix) in main.into_iter().chain(others) {
        if views.len() >= MAX_VIEWS {
            dropped = dropped.saturating_add(1);
            continue;
        }
        let position = Vec3::from(matrix.translation);
        let Some(forward) = matrix.transform_vector3(Vec3::NEG_Z).try_normalize() else {
            debug!(camera = tag.unwrap_or(DEFAULT_CAMERA_NAME), "skipped camera with zero forward");
            continue;
        };
        views.push(View {
            name: unique_name(&views, tag.unwrap_or(DEFAULT_CAMERA_NAME)),
            position,
            forward,
            fov_degrees: Some(clamp_fov_degrees(camera.fov)),
        });
    }
    if dropped > 0 {
        info!(dropped, limit = MAX_VIEWS, "dropped extra scene cameras");
    }
    views
}

pub fn clamp_fov_degrees(degrees: f32) -> f32 {
    degrees.clamp(MIN_VIEW_FOV_DEGREES, MAX_VIEW_FOV_DEGREES)
}

pub fn unique_name(existing: &[View], name: &str) -> String {
    if !existing.iter().any(|view| view.name == name) {
        return name.to_owned();
    }
    for suffix in 2..=MAX_VIEWS {
        let candidate = format!("{name} {suffix}");
        if !existing.iter().any(|view| view.name == candidate) {
            return candidate;
        }
    }
    format!("{name} {}", MAX_VIEWS + 1)
}

#[cfg(test)]
mod tests {
    use assets::{
        AssetId,
        scene::{Camera, Entity, Id, Transform},
    };
    use world::PreparedScene;

    use super::*;

    fn camera_at(tag: &str, x: f32, is_main: bool, fov: f32) -> Entity {
        Entity {
            tag: Some(tag.to_owned()),
            transform: Some(Transform {
                translation: [x, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            }),
            camera: Some(Camera { is_main, fov }),
            ..Entity::new(Id::generate())
        }
    }

    fn views_of(entities: Vec<Entity>) -> Vec<View> {
        let file = SceneFile {
            scene_id: AssetId::generate(),
            scene_name: "Test".to_owned(),
            time_of_day: None,
            entities,
        };
        let mut world = World::default();
        world
            .spawn_scene(PreparedScene::new(&file).expect("preparing the scene failed"))
            .expect("spawning the scene failed");
        from_scene(&file, &world)
    }

    #[test]
    fn main_camera_comes_first_and_the_rest_keep_scene_order() {
        let views = views_of(vec![
            camera_at("Hall", 1.0, false, 60.0),
            camera_at("Start", 2.0, true, 60.0),
            camera_at("Roof", 3.0, false, 60.0),
        ]);
        let names: Vec<_> = views.iter().map(|view| view.name.as_str()).collect();
        assert_eq!(names, ["Start", "Hall", "Roof"]);
        assert_eq!(views[0].position, Vec3::new(2.0, 0.0, 0.0));
        assert_eq!(views[0].forward, Vec3::NEG_Z);
    }

    #[test]
    fn duplicate_camera_tags_get_suffixes_and_fov_is_clamped() {
        let views = views_of(vec![
            camera_at("Hall", 1.0, false, 10.0),
            camera_at("Hall", 2.0, false, 150.0),
        ]);
        let names: Vec<_> = views.iter().map(|view| view.name.as_str()).collect();
        assert_eq!(names, ["Hall", "Hall 2"]);
        assert_eq!(views[0].fov_degrees, Some(MIN_VIEW_FOV_DEGREES));
        assert_eq!(views[1].fov_degrees, Some(MAX_VIEW_FOV_DEGREES));
    }

    #[test]
    fn views_are_capped() {
        let cameras = (0..MAX_VIEWS + 10)
            .map(|index| camera_at(&format!("Cam {index}"), index as f32, false, 60.0))
            .collect();
        assert_eq!(views_of(cameras).len(), MAX_VIEWS);
    }

    #[test]
    fn fov_degrees_is_clamped_to_supported_range() {
        let cases = [(10.0, MIN_VIEW_FOV_DEGREES), (60.0, 60.0), (150.0, MAX_VIEW_FOV_DEGREES)];
        for (input, expected) in cases {
            assert_eq!(clamp_fov_degrees(input), expected, "input {input}");
        }
    }
}
