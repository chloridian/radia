use std::collections::HashMap;

use assets::{
    SceneFile, SceneFileProblem,
    scene::{Entity, Id},
};
use glam::{Affine3A, Quat, Vec3};
use hecs::EntityBuilder;
use thiserror::Error;

use crate::{
    object::World,
    transform::{MAX_DISTANCE, Transform, TransformError},
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Parent(pub hecs::Entity);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct WorldMatrix(pub Affine3A);

#[derive(Debug, Clone, PartialEq, Error)]
pub enum SceneEntityError {
    #[error(transparent)]
    Invalid(#[from] SceneFileProblem),
    #[error("entity {entity} has a transform that isn't valid: {source}")]
    Transform { entity: Id, source: TransformError },
    #[error("entity {entity}'s world transform is non-finite, flat or over {MAX_DISTANCE} m out")]
    NotPlaceable { entity: Id },
    #[error("entity {entity} is already in the world")]
    Duplicate { entity: Id },
    #[error("entity {entity} isn't in the world")]
    Missing { entity: Id },
}

#[derive(Debug, Clone)]
pub struct PreparedScene {
    entities: Vec<Prepared>,
}

impl PreparedScene {
    pub fn new(file: &SceneFile) -> Result<Self, SceneEntityError> {
        file.check()?;
        let index: HashMap<Id, usize> = file
            .entities
            .iter()
            .enumerate()
            .map(|(position, entity)| (entity.id, position))
            .collect();
        let mut entities = Vec::with_capacity(file.entities.len());
        for entity in &file.entities {
            entities.push(Prepared {
                source: entity.clone(),
                transform: local_transform(entity)?,
                matrix: Affine3A::IDENTITY,
                parent: entity.parent.and_then(|parent| index.get(&parent).copied()),
            });
        }
        let mut done = vec![false; entities.len()];
        let mut chain = Vec::new();
        for start in 0..entities.len() {
            chain.clear();
            let mut current = start;
            while !done[current] {
                chain.push(current);
                match entities[current].parent {
                    Some(parent) => current = parent,
                    None => break,
                }
            }
            for &position in chain.iter().rev() {
                let parent_matrix = entities[position]
                    .parent
                    .map_or(Affine3A::IDENTITY, |parent| entities[parent].matrix);
                let matrix = parent_matrix * entities[position].transform.matrix();
                if !placeable(matrix) {
                    return Err(SceneEntityError::NotPlaceable {
                        entity: entities[position].source.id,
                    });
                }
                entities[position].matrix = matrix;
                done[position] = true;
            }
        }
        Ok(Self { entities })
    }

    #[must_use]
    pub fn world_matrix(&self, id: Id) -> Option<Affine3A> {
        self.entities
            .iter()
            .find(|prepared| prepared.source.id == id)
            .map(|prepared| prepared.matrix)
    }
}

#[derive(Debug, Clone)]
struct Prepared {
    source: Entity,
    transform: Transform,
    matrix: Affine3A,
    parent: Option<usize>,
}

impl World {
    pub fn spawn_scene(&mut self, scene: PreparedScene) -> Result<(), SceneEntityError> {
        if let Some(existing) =
            scene.entities.iter().find(|entity| self.index.contains_key(&entity.source.id))
        {
            return Err(SceneEntityError::Duplicate { entity: existing.source.id });
        }
        let reserved: Vec<hecs::Entity> =
            scene.entities.iter().map(|_| self.entities.reserve_entity()).collect();
        let mut builder = EntityBuilder::new();
        for (position, prepared) in scene.entities.iter().enumerate() {
            let source = &prepared.source;
            builder.add(source.id).add(prepared.transform).add(WorldMatrix(prepared.matrix));
            if let Some(tag) = &source.tag {
                builder.add(Tag(tag.clone()));
            }
            if let Some(mesh) = source.mesh {
                builder.add(mesh);
            }
            if let Some(camera) = source.camera {
                builder.add(camera);
            }
            if let Some(light) = source.directional_light {
                builder.add(light);
            }
            if let Some(body) = source.celestial_body {
                builder.add(body);
            }
            if let Some(sky) = source.hdri_sky {
                builder.add(sky);
            }
            if let Some(clouds) = source.clouds {
                builder.add(clouds);
            }
            if let Some(parent) = prepared.parent {
                builder.add(Parent(reserved[parent]));
                self.children.entry(reserved[parent]).or_default().push(reserved[position]);
            }
            self.entities.spawn_at(reserved[position], builder.build());
            self.index.insert(source.id, reserved[position]);
        }
        Ok(())
    }

    pub fn set_transform(&mut self, id: Id, transform: Transform) -> Result<(), SceneEntityError> {
        let Some(&entity) = self.index.get(&id) else {
            return Err(SceneEntityError::Missing { entity: id });
        };
        let parent_matrix = self
            .entities
            .get::<&Parent>(entity)
            .ok()
            .and_then(|parent| self.entities.get::<&WorldMatrix>(parent.0).ok().map(|m| m.0))
            .unwrap_or(Affine3A::IDENTITY);
        let mut updates = Vec::new();
        let mut pending = vec![(entity, parent_matrix * transform.matrix())];
        while let Some((current, matrix)) = pending.pop() {
            if !placeable(matrix) {
                let blamed = self.entities.get::<&Id>(current).map_or(id, |found| *found);
                return Err(SceneEntityError::NotPlaceable { entity: blamed });
            }
            updates.push((current, matrix));
            for &child in self.children.get(&current).into_iter().flatten() {
                if let Ok(local) = self.entities.get::<&Transform>(child) {
                    pending.push((child, matrix * local.matrix()));
                }
            }
        }
        for (current, matrix) in updates {
            if let Ok(mut stored) = self.entities.get::<&mut WorldMatrix>(current) {
                stored.0 = matrix;
            }
        }
        if let Ok(mut stored) = self.entities.get::<&mut Transform>(entity) {
            *stored = transform;
        }
        Ok(())
    }

    pub fn world_matrix(&self, id: Id) -> Option<Affine3A> {
        let entity = *self.index.get(&id)?;
        self.entities.get::<&WorldMatrix>(entity).ok().map(|matrix| matrix.0)
    }
}

fn local_transform(entity: &Entity) -> Result<Transform, SceneEntityError> {
    let Some(source) = entity.transform else {
        return Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::ONE)
            .map_err(|source| SceneEntityError::Transform { entity: entity.id, source });
    };
    Transform::new(
        Vec3::from_array(source.translation),
        Quat::from_array(source.rotation),
        Vec3::from_array(source.scale),
    )
    .map_err(|error| SceneEntityError::Transform { entity: entity.id, source: error })
}

fn placeable(matrix: Affine3A) -> bool {
    let determinant = matrix.matrix3.determinant();
    matrix.is_finite()
        && determinant.is_finite()
        && determinant != 0.0
        && matrix.translation.length() <= MAX_DISTANCE
}

#[cfg(test)]
#[path = "scene_tests.rs"]
mod tests;
