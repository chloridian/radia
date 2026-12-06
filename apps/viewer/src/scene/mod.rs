mod assembly;
#[cfg(test)]
mod assembly_tests;

pub use assembly::{ModelParts, SceneAssembly, SkippedObject};
use render::{Material, MaterialId, Mesh, MeshId, Mobility, SceneChanges, SceneObject};
use world::{ObjectId, World};

pub struct Assets {
    pub meshes: Vec<Mesh>,
    pub materials: Vec<Material>,
    pub dynamic: Vec<ObjectId>,
}

pub fn scene_changes(world: &World, assets: Assets, ground: Option<ObjectId>) -> SceneChanges {
    let snapshot = world.snapshot();
    let meshes = assets
        .meshes
        .into_iter()
        .enumerate()
        .map(|(index, mesh)| (MeshId(u32::try_from(index).unwrap_or(u32::MAX)), mesh))
        .collect();
    let materials = assets
        .materials
        .into_iter()
        .enumerate()
        .map(|(index, material)| (MaterialId(u32::try_from(index).unwrap_or(u32::MAX)), material))
        .collect();
    let objects = snapshot
        .iter()
        .map(|object| SceneObject {
            transform: object.transform.matrix(),
            mesh: MeshId(object.model.mesh.get()),
            material: MaterialId(object.model.material.get()),
            ground: Some(object.id) == ground,
            mobility: if assets.dynamic.contains(&object.id) {
                Mobility::Dynamic
            } else {
                Mobility::Static
            },
        })
        .collect();
    SceneChanges { meshes, textures: Vec::new(), materials, objects }
}
