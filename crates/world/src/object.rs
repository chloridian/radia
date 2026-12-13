use std::{collections::HashMap, fmt};

use assets::scene::{Clouds, Id};

use crate::transform::Transform;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ObjectId(hecs::Entity);

impl ObjectId {
    #[must_use]
    pub fn to_bits(self) -> u64 {
        self.0.to_bits().get()
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0.to_bits())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MeshKey(u32);

impl MeshKey {
    #[must_use]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MaterialKey(u32);

impl MaterialKey {
    #[must_use]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Model {
    pub mesh: MeshKey,
    pub material: MaterialKey,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Object {
    pub id: ObjectId,
    pub transform: Transform,
    pub model: Model,
}

#[derive(Default)]
pub struct World {
    pub(crate) entities: hecs::World,
    pub(crate) index: HashMap<Id, hecs::Entity>,
    pub(crate) children: HashMap<hecs::Entity, Vec<hecs::Entity>>,
}

impl World {
    pub fn spawn(&mut self, transform: Transform, model: Model) -> ObjectId {
        ObjectId(self.entities.spawn((transform, model)))
    }

    pub fn snapshot(&self) -> Vec<Object> {
        let mut query = self.entities.query::<(hecs::Entity, &Transform, &Model)>();
        query
            .iter()
            .map(|(entity, transform, model)| Object {
                id: ObjectId(entity),
                transform: *transform,
                model: *model,
            })
            .collect()
    }

    #[must_use]
    pub fn clouds(&self) -> Option<Clouds> {
        let mut query = self.entities.query::<(&Id, &Clouds)>();
        query.iter().min_by_key(|(id, _)| **id).map(|(_, clouds)| *clouds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_id_display_uses_full_entity_bits() {
        let mut entities = hecs::World::new();
        let first = entities.spawn(());
        entities.despawn(first).expect("despawn failed");
        let second = entities.spawn(());
        assert_eq!(first.id(), second.id());
        assert_ne!(first, second);
        assert_eq!(ObjectId(first).to_string(), first.to_bits().to_string());
        assert_eq!(ObjectId(second).to_string(), second.to_bits().to_string());
        assert_ne!(ObjectId(first).to_string(), ObjectId(second).to_string());
    }
}
