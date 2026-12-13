use assets::{Scene, TimeOfDay};
use cvars::{Registry, SetError, Value};
use glam::Vec3;
use render::{CelestialBody, Environment, SkyBodies, sun_angles_for_time, sun_direction_for_time};
use tracing::warn;
use world::PreparedScene;

use crate::settings::Settings;

pub fn values(scene: &Scene, entities: &PreparedScene) -> Vec<(&'static str, Value)> {
    let mut values = Vec::new();
    if let Some(sky) = scene.file.entities.iter().find_map(|entity| entity.hdri_sky) {
        values.push(("env.hdri.intensity", Value::Float(f64::from(sky.intensity))));
        values.push(("env.hdri.rotation", Value::Float(f64::from(sky.rotation))));
    }
    let sun =
        scene.file.entities.iter().find_map(|entity| Some((entity.id, entity.directional_light?)));
    if let Some((id, light)) = sun
        && let Some(matrix) = entities.world_matrix(id)
    {
        let travel = matrix.transform_vector3(Vec3::NEG_Z);
        if let Some(to_light) = (-travel).try_normalize() {
            let elevation = to_light.y.clamp(-1.0, 1.0).asin().to_degrees();
            let azimuth = to_light.x.atan2(to_light.z).to_degrees().rem_euclid(360.0);
            values.push(("env.sun.elevation", Value::Float(f64::from(elevation))));
            values.push(("env.sun.azimuth", Value::Float(f64::from(azimuth))));
            values.push(("env.sun.color", Value::Vec3(light.color.map(f64::from))));
            values.push(("env.sun.illuminance", Value::Float(f64::from(light.illuminance))));
        } else {
            warn!(scene = %scene.name, "skipped the sun with a zero or non-finite direction");
        }
    }
    values
}

#[must_use]
pub fn celestial_bodies(scene: &Scene, entities: &PreparedScene) -> SkyBodies {
    let mut list = Vec::new();
    for entity in &scene.file.entities {
        let Some(body) = entity.celestial_body else {
            continue;
        };
        let Some(matrix) = entities.world_matrix(entity.id) else {
            continue;
        };
        let travel = matrix.transform_vector3(Vec3::NEG_Z);
        let Some(direction) = (-travel).try_normalize() else {
            warn!(scene = %scene.name, entity = %entity.id, "skipped celestial body with invalid direction");
            continue;
        };
        list.push(CelestialBody {
            direction,
            angular_diameter_degrees: body.angular_diameter,
            lit: entity.directional_light.is_some(),
        });
    }
    SkyBodies::from_scene(list)
}

pub fn apply_time_of_day(environment: &mut Environment, time_of_day: TimeOfDay) {
    let (elevation, azimuth) = sun_angles_for_time(time_of_day.hours, time_of_day.tilt);
    environment.sun.elevation_degrees = elevation;
    environment.sun.azimuth_degrees = azimuth;
    let direction = sun_direction_for_time(time_of_day.hours, time_of_day.tilt);
    if let SkyBodies::Scene { bodies, count } = &mut environment.celestial_bodies {
        for body in bodies[..*count].iter_mut().flatten() {
            if body.lit {
                body.direction = direction;
            }
        }
    }
}

pub fn open(
    cvars: &mut Registry<Settings>,
    scene: Option<(&Scene, &PreparedScene)>,
) -> Result<(), SetError> {
    let values = scene.map(|(scene, entities)| values(scene, entities)).unwrap_or_default();
    cvars.open_scene(values)
}

#[cfg(test)]
mod tests {
    use std::{f32::consts::FRAC_PI_2, path::PathBuf};

    use assets::{
        AssetId, SceneFile,
        scene::{
            CelestialBody as SceneCelestialBody, DirectionalLight, Entity, HdriSky, Id, Transform,
        },
    };
    use cvars::{Layer, Source};
    use glam::Quat;
    use render::DEFAULT_SUN_ANGULAR_DIAMETER_DEGREES;

    use super::*;
    use crate::settings;

    const COLOR: [f32; 3] = [1.0, 0.9, 0.8];

    fn sun_looking_along(travel: Vec3) -> Entity {
        let rotation = Quat::from_rotation_arc(Vec3::NEG_Z, travel.normalize());
        let mut entity = Entity::new(Id::generate());
        entity.transform = Some(Transform {
            translation: [4.0, 5.0, 6.0],
            rotation: rotation.to_array(),
            scale: [1.0; 3],
        });
        entity.directional_light = Some(DirectionalLight { color: COLOR, illuminance: 50_000.0 });
        entity
    }

    fn scene(entities: Vec<Entity>) -> (Scene, PreparedScene) {
        let file = SceneFile {
            scene_id: AssetId::generate(),
            scene_name: "lit".to_owned(),
            time_of_day: None,
            entities,
        };
        let prepared = PreparedScene::new(&file).expect("preparing the scene failed");
        let scene = Scene {
            name: "lit".to_owned(),
            path: PathBuf::from("lit.scn"),
            root: PathBuf::from("test-project"),
            file,
            models: Vec::new(),
            sky: None,
        };
        (scene, prepared)
    }

    fn float(values: &[(&str, Value)], name: &str) -> f64 {
        values
            .iter()
            .find_map(|(found, value)| match value {
                Value::Float(number) if *found == name => Some(*number),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{name} is missing from {values:?}"))
    }

    fn legacy_sun_angles(travel: Vec3) -> (f32, f32) {
        let to_light = (-travel).normalize();
        (
            to_light.y.clamp(-1.0, 1.0).asin().to_degrees(),
            to_light.x.atan2(to_light.z).to_degrees().rem_euclid(360.0),
        )
    }

    #[test]
    fn sun_rotation_gives_the_angles_the_map_light_direction_gave() {
        let travels = [
            Vec3::new(0.3, -1.0, 0.2),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, -1.0, 0.01),
            Vec3::new(1.0, -0.2, -1.0),
            Vec3::new(0.0, 1.0, 0.5),
        ];
        for travel in travels {
            let (scene, prepared) = scene(vec![sun_looking_along(travel)]);
            let values = values(&scene, &prepared);
            let (elevation, azimuth) = legacy_sun_angles(travel);
            let found_elevation = float(&values, "env.sun.elevation");
            let found_azimuth = float(&values, "env.sun.azimuth");
            assert!((found_elevation - f64::from(elevation)).abs() < 1e-3, "{travel}");
            let azimuth_gap = (found_azimuth - f64::from(azimuth)).rem_euclid(360.0);
            assert!(azimuth_gap < 1e-3 || azimuth_gap > 360.0 - 1e-3, "{travel}: {azimuth_gap}");
        }
    }

    #[test]
    fn sun_follows_its_parent_rotation() {
        let mut parent = Entity::new(Id::generate());
        parent.transform = Some(Transform {
            translation: [0.0; 3],
            rotation: Quat::from_rotation_y(FRAC_PI_2).to_array(),
            scale: [1.0; 3],
        });
        let mut sun = sun_looking_along(Vec3::NEG_Z);
        sun.transform = None;
        sun.parent = Some(parent.id);
        let (scene, prepared) = scene(vec![parent, sun]);
        let values = values(&scene, &prepared);
        assert!((float(&values, "env.sun.azimuth") - 90.0).abs() < 1e-3, "{values:?}");
    }

    #[test]
    fn sun_light_fields_become_sun_cvars() {
        let (scene, prepared) = scene(vec![sun_looking_along(Vec3::NEG_Y)]);
        let values = values(&scene, &prepared);
        assert_eq!(float(&values, "env.sun.illuminance"), 50_000.0);
        assert!(
            values.contains(&("env.sun.color", Value::Vec3(COLOR.map(f64::from)))),
            "{values:?}"
        );
        assert!((float(&values, "env.sun.elevation") - 90.0).abs() < 1e-3);
    }

    #[test]
    fn celestial_bodies_extract_lit_unlit_and_light_only_semantics() {
        let mut sun = sun_looking_along(Vec3::NEG_Y);
        sun.celestial_body = Some(SceneCelestialBody { angular_diameter: 1.25 });
        let mut moon = Entity::new(Id::generate());
        moon.transform = Some(Transform {
            translation: [0.0; 3],
            rotation: Quat::from_rotation_arc(Vec3::NEG_Z, Vec3::NEG_X).to_array(),
            scale: [1.0; 3],
        });
        moon.celestial_body = Some(SceneCelestialBody { angular_diameter: 2.0 });
        let (both_scene, both_prepared) = scene(vec![sun, moon]);
        let bodies = celestial_bodies(&both_scene, &both_prepared);
        assert!(bodies.has_lit_body());
        assert!((bodies.lit_angular_radius_radians() - 1.25_f32.to_radians() * 0.5).abs() < 1e-6);

        let light_only = sun_looking_along(Vec3::NEG_Y);
        let (light_scene, light_prepared) = scene(vec![light_only]);
        let no_disc = celestial_bodies(&light_scene, &light_prepared);
        assert!(!no_disc.has_lit_body());
        assert!(
            (no_disc.lit_angular_radius_radians()
                - DEFAULT_SUN_ANGULAR_DIAMETER_DEGREES.to_radians() * 0.5)
                .abs()
                < 1e-6
        );
    }

    #[test]
    fn hdri_sky_fields_become_hdri_cvars() {
        let mut sky = Entity::new(Id::generate());
        sky.hdri_sky =
            Some(HdriSky { sky_id: AssetId::generate(), intensity: 2.5, rotation: 90.0 });
        let (scene, prepared) = scene(vec![sky]);
        let values = values(&scene, &prepared);
        assert_eq!(float(&values, "env.hdri.intensity"), 2.5);
        assert_eq!(float(&values, "env.hdri.rotation"), 90.0);
        assert!(values.iter().all(|(name, _)| !name.starts_with("env.sun")), "{values:?}");
    }

    #[test]
    fn scene_without_sun_or_sky_sets_no_environment() {
        let (scene, prepared) = scene(vec![Entity::new(Id::generate())]);
        assert!(values(&scene, &prepared).is_empty());
    }

    #[test]
    fn scene_values_at_their_limits_apply_to_the_cvars() {
        let mut sun = sun_looking_along(Vec3::NEG_Y);
        sun.directional_light = Some(DirectionalLight { color: [1.0; 3], illuminance: 200_000.0 });
        let mut sky = Entity::new(Id::generate());
        sky.hdri_sky =
            Some(HdriSky { sky_id: AssetId::generate(), intensity: 100_000.0, rotation: 360.0 });
        let (scene, prepared) = scene(vec![sun, sky]);
        assert_eq!(scene.file.check(), Ok(()));
        let mut cvars = match settings::registry() {
            Ok(cvars) => cvars,
            Err(error) => panic!("the settings registry is invalid: {error}"),
        };
        assert_eq!(open(&mut cvars, Some((&scene, &prepared))), Ok(()));
    }

    #[test]
    fn apply_time_of_day_overrides_sun_and_lit_celestial_body_only() {
        let mut environment = Environment {
            celestial_bodies: SkyBodies::from_scene([
                CelestialBody { direction: Vec3::Y, angular_diameter_degrees: 0.533, lit: true },
                CelestialBody { direction: Vec3::Z, angular_diameter_degrees: 1.0, lit: false },
            ]),
            ..Environment::default()
        };
        apply_time_of_day(&mut environment, TimeOfDay { hours: 6.0, scale: 0.0, tilt: 23.4 });
        assert!(environment.sun.to_light().abs_diff_eq(Vec3::X, 1e-5));
        let SkyBodies::Scene { bodies, count } = environment.celestial_bodies else {
            panic!("expected scene celestial bodies");
        };
        assert_eq!(count, 2);
        assert!(bodies[0].unwrap().direction.abs_diff_eq(Vec3::X, 1e-5));
        assert!(bodies[1].unwrap().direction.abs_diff_eq(Vec3::Z, 1e-5));
    }

    #[test]
    fn opening_a_scene_keeps_an_exposure_tweak() {
        let mut cvars = match settings::registry() {
            Ok(cvars) => cvars,
            Err(error) => panic!("the settings registry is invalid: {error}"),
        };
        let tweaks = [
            ("r.exposure.ev100", Value::Float(12.0)),
            ("env.sun.illuminance", Value::Float(1_000.0)),
        ];
        assert_eq!(cvars.set(Layer::User, tweaks), Ok(()));
        let (scene, prepared) = scene(vec![sun_looking_along(Vec3::NEG_Y)]);
        assert_eq!(open(&mut cvars, Some((&scene, &prepared))), Ok(()));
        let entries = cvars.entries();
        let entry = |name: &str| entries.iter().find(|entry| entry.name == name);
        let exposure = entry("r.exposure.ev100");
        assert_eq!(
            exposure.map(|entry| (&entry.value, entry.source)),
            Some((&Value::Float(12.0), Source::User))
        );
        let elevation = entry("env.sun.elevation");
        assert!(
            elevation.is_some_and(|entry| entry.source == Source::Scene
                && matches!(entry.value, Value::Float(degrees) if (degrees - 90.0).abs() < 1e-3)),
            "{elevation:?}"
        );
        let illuminance = entry("env.sun.illuminance");
        assert!(illuminance.is_some_and(|entry| entry.source != Source::User), "{illuminance:?}");
    }
}
