use std::{collections::HashMap, fmt};

use thiserror::Error;

use super::{
    Entity, Id, MAX_CELESTIAL_ANGULAR_DIAMETER_DEGREES, MAX_CLOUD_COVERAGE, MAX_CLOUD_DENSITY,
    MAX_CLOUD_SHADOW_STRENGTH, MAX_CLOUD_WIND_SPEED, MAX_ENTITIES, MAX_FOV_DEGREES,
    MAX_HDRI_INTENSITY, MAX_HDRI_ROTATION_DEGREES, MAX_ILLUMINANCE, MAX_NAME_BYTES,
    MAX_PARENT_DEPTH, MAX_TIME_OF_DAY_SCALE, MAX_TIME_OF_DAY_TILT_DEGREES, SceneFile, TimeOfDay,
};
use crate::registry::RegistryError;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SceneFileProblem {
    #[error("the scene has {count} entities, and the limit is {MAX_ENTITIES}")]
    TooManyEntities { count: usize },
    #[error("{what} is {bytes} bytes, and the limit is {MAX_NAME_BYTES}")]
    NameTooLong { what: &'static str, bytes: usize },
    #[error("entity {id} appears more than once")]
    DuplicateId { id: Id },
    #[error("{first} and {second} both have a DirectionalLight, and a scene can have only one")]
    SeveralDirectionalLights { first: EntityLabel, second: EntityLabel },
    #[error("{first} and {second} both have an HdriSky, and a scene can have only one")]
    SeveralHdriSkies { first: EntityLabel, second: EntityLabel },
    #[error("{entity} has a Parent {parent} that isn't in the scene")]
    MissingParent { entity: EntityLabel, parent: Id },
    #[error("{entity} is its own Parent")]
    SelfParent { entity: EntityLabel },
    #[error("{entity} is part of a Parent cycle")]
    ParentCycle { entity: EntityLabel },
    #[error("{entity} has more than {MAX_PARENT_DEPTH} ancestors")]
    ParentChainTooDeep { entity: EntityLabel },
    #[error("{entity} has {problem}")]
    BadValue { entity: EntityLabel, problem: &'static str },
    #[error("the scene has {problem}")]
    BadSceneValue { problem: &'static str },
    #[error("{entity} refers to {role}: {source}")]
    UnknownAsset { entity: EntityLabel, role: &'static str, source: Box<RegistryError> },
    #[error("{entity} uses {path} as {role}, but it isn't {expected}")]
    WrongAssetKind { entity: EntityLabel, role: &'static str, path: String, expected: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityLabel(String);

impl EntityLabel {
    pub(super) fn of(entity: &Entity) -> Self {
        match &entity.tag {
            Some(tag) => Self(format!("entity {} (\"{tag}\")", entity.id)),
            None => Self(format!("entity {}", entity.id)),
        }
    }
}

impl fmt::Display for EntityLabel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl SceneFile {
    pub fn check(&self) -> Result<(), SceneFileProblem> {
        if self.entities.len() > MAX_ENTITIES {
            return Err(SceneFileProblem::TooManyEntities { count: self.entities.len() });
        }
        check_name("SceneName", &self.scene_name)?;
        if let Some(time_of_day) = self.time_of_day {
            check_time_of_day(time_of_day)?;
        }
        let mut index = HashMap::with_capacity(self.entities.len());
        for (position, entity) in self.entities.iter().enumerate() {
            if index.insert(entity.id, position).is_some() {
                return Err(SceneFileProblem::DuplicateId { id: entity.id });
            }
        }
        self.check_singletons()?;
        for entity in &self.entities {
            check_values(entity)?;
        }
        self.check_parents(&index)
    }

    fn check_singletons(&self) -> Result<(), SceneFileProblem> {
        let mut light = None;
        let mut sky = None;
        for entity in &self.entities {
            if entity.directional_light.is_some()
                && let Some(first) = light.replace(entity)
            {
                return Err(SceneFileProblem::SeveralDirectionalLights {
                    first: EntityLabel::of(first),
                    second: EntityLabel::of(entity),
                });
            }
            if entity.hdri_sky.is_some()
                && let Some(first) = sky.replace(entity)
            {
                return Err(SceneFileProblem::SeveralHdriSkies {
                    first: EntityLabel::of(first),
                    second: EntityLabel::of(entity),
                });
            }
        }
        Ok(())
    }

    fn check_parents(&self, index: &HashMap<Id, usize>) -> Result<(), SceneFileProblem> {
        let entities = &self.entities;
        let mut depths: Vec<Option<usize>> = vec![None; entities.len()];
        let mut on_path = vec![false; entities.len()];
        let mut path = Vec::new();
        for start in 0..entities.len() {
            if depths[start].is_some() {
                continue;
            }
            path.clear();
            let mut current = start;
            let known_parent_depth = loop {
                let entity = &entities[current];
                on_path[current] = true;
                path.push(current);
                let Some(parent) = entity.parent else {
                    break None;
                };
                if parent == entity.id {
                    return Err(SceneFileProblem::SelfParent { entity: EntityLabel::of(entity) });
                }
                let Some(&next) = index.get(&parent) else {
                    return Err(SceneFileProblem::MissingParent {
                        entity: EntityLabel::of(entity),
                        parent,
                    });
                };
                if on_path[next] {
                    return Err(SceneFileProblem::ParentCycle {
                        entity: EntityLabel::of(&entities[next]),
                    });
                }
                if let Some(depth) = depths[next] {
                    break Some(depth);
                }
                current = next;
            };
            let first_depth = known_parent_depth.map_or(0, |parent| parent + 1);
            for (steps, &position) in path.iter().rev().enumerate() {
                let depth = first_depth + steps;
                if depth > MAX_PARENT_DEPTH {
                    return Err(SceneFileProblem::ParentChainTooDeep {
                        entity: EntityLabel::of(&entities[position]),
                    });
                }
                depths[position] = Some(depth);
                on_path[position] = false;
            }
        }
        Ok(())
    }
}

fn check_values(entity: &Entity) -> Result<(), SceneFileProblem> {
    let bad = |problem| SceneFileProblem::BadValue { entity: EntityLabel::of(entity), problem };
    if let Some(tag) = &entity.tag
        && tag.len() > MAX_NAME_BYTES
    {
        return Err(bad("a Tag longer than 128 bytes"));
    }
    if let Some(camera) = entity.camera
        && !(camera.fov.is_finite() && camera.fov > 0.0 && camera.fov <= MAX_FOV_DEGREES)
    {
        return Err(bad("a Camera Fov outside 0 to 179 degrees"));
    }
    if let Some(light) = entity.directional_light {
        if !light.color.iter().all(|channel| (0.0..=1.0).contains(channel)) {
            return Err(bad("a DirectionalLight Color outside 0 to 1"));
        }
        if !(0.0..=MAX_ILLUMINANCE).contains(&light.illuminance) {
            return Err(bad("a DirectionalLight Illuminance outside 0 to 200000 lux"));
        }
    }
    if let Some(body) = entity.celestial_body
        && !(body.angular_diameter.is_finite()
            && body.angular_diameter > 0.0
            && body.angular_diameter <= MAX_CELESTIAL_ANGULAR_DIAMETER_DEGREES)
    {
        return Err(bad("a CelestialBody AngularDiameter outside 0 to 45 degrees"));
    }
    if let Some(sky) = entity.hdri_sky {
        if !(0.0..=MAX_HDRI_INTENSITY).contains(&sky.intensity) {
            return Err(bad("an HdriSky Intensity outside 0 to 100000"));
        }
        if !(0.0..=MAX_HDRI_ROTATION_DEGREES).contains(&sky.rotation) {
            return Err(bad("an HdriSky Rotation outside 0 to 360 degrees"));
        }
    }
    if let Some(clouds) = entity.clouds {
        if !(0.0..=MAX_CLOUD_COVERAGE).contains(&clouds.coverage) {
            return Err(bad("a Clouds Coverage outside 0 to 1"));
        }
        if !(0.0..=MAX_CLOUD_DENSITY).contains(&clouds.density) {
            return Err(bad("a Clouds Density outside 0 to 2"));
        }
        if !(0.0..=MAX_CLOUD_WIND_SPEED).contains(&clouds.wind_speed) {
            return Err(bad("a Clouds WindSpeed outside 0 to 100"));
        }
        if !(0.0..=MAX_CLOUD_SHADOW_STRENGTH).contains(&clouds.shadow_strength) {
            return Err(bad("a Clouds ShadowStrength outside 0 to 1"));
        }
    }
    Ok(())
}

fn check_time_of_day(time_of_day: TimeOfDay) -> Result<(), SceneFileProblem> {
    if !(-MAX_TIME_OF_DAY_SCALE..=MAX_TIME_OF_DAY_SCALE).contains(&time_of_day.scale) {
        return Err(SceneFileProblem::BadSceneValue {
            problem: "a TimeOfDay Scale outside -1440 to 1440",
        });
    }
    if !(-MAX_TIME_OF_DAY_TILT_DEGREES..=MAX_TIME_OF_DAY_TILT_DEGREES).contains(&time_of_day.tilt) {
        return Err(SceneFileProblem::BadSceneValue {
            problem: "a TimeOfDay Tilt outside -60 to 60 degrees",
        });
    }
    Ok(())
}

fn check_name(what: &'static str, name: &str) -> Result<(), SceneFileProblem> {
    if name.len() > MAX_NAME_BYTES {
        return Err(SceneFileProblem::NameTooLong { what, bytes: name.len() });
    }
    Ok(())
}
