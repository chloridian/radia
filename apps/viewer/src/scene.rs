use render::{Material, Mesh, SceneData, SceneObject};
use world::{ObjectId, World};

pub struct Assets {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
}

pub fn scene_data(world: &World, assets: Assets, ground: Option<ObjectId>) -> SceneData {
    let snapshot = world.snapshot();
    let ground = ground
        .and_then(|ground| snapshot.iter().position(|object| object.id == ground))
        .map(|index| u32::try_from(index).unwrap_or(u32::MAX));
    let objects = snapshot
        .iter()
        .map(|object| SceneObject {
            transform: object.transform.matrix(),
            mesh: object.model.mesh.get(),
            material: object.model.material.get(),
        })
        .collect();
    SceneData {
        meshes: assets.meshes,
        textures: Vec::new(),
        materials: assets.materials,
        objects,
        ground,
    }
}
