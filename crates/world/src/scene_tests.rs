use std::{assert_matches, f32::consts::FRAC_PI_2};

use assets::{
    AssetId, SceneFile,
    scene::{
        Camera, CelestialBody, Clouds, DirectionalLight, Entity, Id, Mesh,
        Transform as SceneTransform,
    },
};

use super::*;
use crate::object::Model;

fn translated(x: f32) -> SceneTransform {
    SceneTransform { translation: [x, 0.0, 0.0], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] }
}

fn entity(translation_x: f32, parent: Option<Id>) -> Entity {
    Entity { transform: Some(translated(translation_x)), parent, ..Entity::new(Id::generate()) }
}

fn scene(entities: Vec<Entity>) -> SceneFile {
    SceneFile {
        scene_id: AssetId::generate(),
        scene_name: "Test".to_owned(),
        time_of_day: None,
        entities,
    }
}

fn spawned(entities: Vec<Entity>) -> World {
    let mut world = World::default();
    let prepared = PreparedScene::new(&scene(entities)).expect("preparing the scene failed");
    world.spawn_scene(prepared).expect("spawning the scene failed");
    world
}

fn x(world: &World, id: Id) -> f32 {
    world.world_matrix(id).expect("the entity has no matrix").translation.x
}

#[test]
fn child_world_matrix_composes_with_its_parent_in_any_file_order() {
    let parent = entity(10.0, None);
    let child = entity(1.0, Some(parent.id));
    let grandchild = entity(0.5, Some(child.id));
    let ids = (parent.id, child.id, grandchild.id);
    let world = spawned(vec![grandchild, child, parent]);
    assert_eq!(x(&world, ids.0), 10.0);
    assert_eq!(x(&world, ids.1), 11.0);
    assert_eq!(x(&world, ids.2), 11.5);
}

#[test]
fn moving_a_parent_moves_its_descendants_and_not_its_siblings() {
    let parent = entity(10.0, None);
    let child = entity(1.0, Some(parent.id));
    let grandchild = entity(0.5, Some(child.id));
    let sibling = entity(3.0, None);
    let ids = (parent.id, child.id, grandchild.id, sibling.id);
    let mut world = spawned(vec![parent, child, grandchild, sibling]);
    let moved = Transform::new(Vec3::new(20.0, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE)
        .expect("a valid transform was rejected");
    world.set_transform(ids.0, moved).expect("moving the parent failed");
    assert_eq!(x(&world, ids.0), 20.0);
    assert_eq!(x(&world, ids.1), 21.0);
    assert_eq!(x(&world, ids.2), 21.5);
    assert_eq!(x(&world, ids.3), 3.0);
}

#[test]
fn rotating_a_parent_swings_its_child_around_it() {
    let parent = entity(0.0, None);
    let child = entity(2.0, Some(parent.id));
    let ids = (parent.id, child.id);
    let mut world = spawned(vec![parent, child]);
    let turned = Transform::new(Vec3::ZERO, Quat::from_rotation_y(FRAC_PI_2), Vec3::ONE)
        .expect("a valid transform was rejected");
    world.set_transform(ids.0, turned).expect("rotating the parent failed");
    let position =
        Vec3::from(world.world_matrix(ids.1).expect("the child has no matrix").translation);
    assert!((position - Vec3::new(0.0, 0.0, -2.0)).length() < 1e-5, "{position}");
}

#[test]
fn move_that_pushes_a_descendant_out_of_range_changes_nothing() {
    let parent = entity(0.0, None);
    let child = entity(9_000.0, Some(parent.id));
    let ids = (parent.id, child.id);
    let mut world = spawned(vec![parent, child]);
    let moved = Transform::new(Vec3::new(5_000.0, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE)
        .expect("a valid transform was rejected");
    let error = world.set_transform(ids.0, moved).expect_err("an unplaceable move was applied");
    assert_eq!(error, SceneEntityError::NotPlaceable { entity: ids.1 });
    assert_eq!(x(&world, ids.0), 0.0);
    assert_eq!(x(&world, ids.1), 9_000.0);
}

#[test]
fn bad_scenes_are_refused_before_anything_is_spawned() {
    let parent = entity(0.0, None);
    let far_child = entity(10_000.0, Some(parent.id));
    let moved_parent = Entity { transform: Some(translated(5_000.0)), ..parent.clone() };
    let flat = Entity {
        transform: Some(SceneTransform { scale: [1.0, 0.0, 1.0], ..translated(0.0) }),
        ..Entity::new(Id::generate())
    };
    let cyclic_a = entity(0.0, None);
    let cyclic_b = entity(0.0, Some(cyclic_a.id));
    let cyclic_a = Entity { parent: Some(cyclic_b.id), ..cyclic_a };
    let cases = [
        ("flat entity", vec![flat]),
        ("child out of range", vec![moved_parent, far_child]),
        ("parent cycle", vec![cyclic_a, cyclic_b]),
    ];
    for (name, entities) in cases {
        let error = PreparedScene::new(&scene(entities)).expect_err("a bad scene was prepared");
        assert_matches!(
            error,
            SceneEntityError::Transform { .. }
                | SceneEntityError::NotPlaceable { .. }
                | SceneEntityError::Invalid(_),
            "{name}: {error:?}"
        );
    }
}

#[test]
fn spawning_a_scene_twice_is_refused_and_changes_nothing() {
    let file = scene(vec![entity(1.0, None)]);
    let id = file.entities[0].id;
    let mut world = World::default();
    world
        .spawn_scene(PreparedScene::new(&file).expect("preparing failed"))
        .expect("the first spawn failed");
    let error = world
        .spawn_scene(PreparedScene::new(&file).expect("preparing failed"))
        .expect_err("a duplicate entity was spawned");
    assert_eq!(error, SceneEntityError::Duplicate { entity: id });
    assert_eq!(x(&world, id), 1.0);
}

#[test]
fn unknown_entity_has_no_matrix_and_cannot_move() {
    let mut world = spawned(vec![entity(1.0, None)]);
    let stranger = Id::generate();
    assert_eq!(world.world_matrix(stranger), None);
    let moved = Transform::new(Vec3::ONE, Quat::IDENTITY, Vec3::ONE).expect("valid transform");
    assert_eq!(
        world.set_transform(stranger, moved),
        Err(SceneEntityError::Missing { entity: stranger })
    );
}

#[test]
fn celestial_body_spawns_alone_and_with_directional_light() {
    let planet = Entity {
        celestial_body: Some(CelestialBody { angular_diameter: 2.5 }),
        ..entity(0.0, None)
    };
    let sun = Entity {
        directional_light: Some(DirectionalLight { color: [1.0; 3], illuminance: 100_000.0 }),
        celestial_body: Some(CelestialBody { angular_diameter: 0.533 }),
        ..entity(0.0, None)
    };
    let (planet_id, sun_id) = (planet.id, sun.id);
    let world = spawned(vec![planet, sun]);
    let planet_handle = world.index[&planet_id];
    let sun_handle = world.index[&sun_id];
    assert_eq!(
        *world.entities.get::<&CelestialBody>(planet_handle).expect("planet missing CelestialBody"),
        CelestialBody { angular_diameter: 2.5 }
    );
    assert!(world.entities.get::<&DirectionalLight>(planet_handle).is_err());
    assert_eq!(
        *world.entities.get::<&CelestialBody>(sun_handle).expect("sun missing CelestialBody"),
        CelestialBody { angular_diameter: 0.533 }
    );
    assert!(world.entities.get::<&DirectionalLight>(sun_handle).is_ok());
}

#[test]
fn scene_entities_are_not_render_objects() {
    let mut world = spawned(vec![
        Entity { mesh: Some(Mesh { mesh_id: AssetId::generate() }), ..entity(1.0, None) },
        Entity { camera: Some(Camera { is_main: true, fov: 60.0 }), ..entity(2.0, None) },
    ]);
    assert!(world.snapshot().is_empty());
    let transform = Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE).expect("valid transform");
    let object = world.spawn(
        transform,
        Model { mesh: crate::MeshKey::new(0), material: crate::MaterialKey::new(0) },
    );
    assert_eq!(world.snapshot().len(), 1);
    assert_eq!(world.snapshot()[0].id, object);
}

#[test]
fn clouds_spawns_and_queries_deterministically() {
    let empty = spawned(vec![entity(0.0, None)]);
    assert_eq!(empty.clouds(), None);

    let first = Clouds { coverage: 0.45, density: 1.0, wind_speed: 12.0, shadow_strength: 0.8 };
    let second = Clouds { coverage: 0.75, density: 1.5, wind_speed: 20.0, shadow_strength: 0.5 };
    let a = Entity { clouds: Some(first), ..entity(0.0, None) };
    let b = Entity { clouds: Some(second), ..entity(1.0, None) };
    let expected = if a.id < b.id { first } else { second };
    let world = spawned(vec![a, b]);
    assert_eq!(world.clouds(), Some(expected));
}
