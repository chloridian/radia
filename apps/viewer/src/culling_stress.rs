use std::f32::consts::{PI, TAU};

use assets::TangentFrame;
use glam::{Quat, Vec3};
use render::{Material, Mesh, VertexAttributes};
use thiserror::Error;
use world::{MaterialKey, MeshKey, Model, ObjectId, Transform, TransformError, World};

use crate::{scene::Assets, views::View};

const SPHERE_SEGMENTS: u32 = 16;
const SPHERE_RINGS: u32 = 10;
const GROUND_SIZE: f32 = 300.0;

const OCCLUDED_COLS: u32 = 64;
const OCCLUDED_ROWS: u32 = 48;
const OCCLUDED_LAYERS: u32 = 4;
const OPEN_COLS: u32 = 64;
const OPEN_ROWS: u32 = 64;

const SPHERE: MeshKey = MeshKey::new(0);
const CUBE: MeshKey = MeshKey::new(1);
const PLANE: MeshKey = MeshKey::new(2);

pub struct CullingStressScene {
    pub world: World,
    pub assets: Assets,
    pub ground: ObjectId,
}

#[derive(Debug, Error)]
pub enum CullingStressError {
    #[error(transparent)]
    Transform(#[from] TransformError),
    #[error("the culling stress scene has a vertex with a zero normal")]
    ZeroNormal,
}

pub fn views() -> Vec<View> {
    let entries = [
        ("Occluded wall", Vec3::new(0.0, 4.0, 2.0), Vec3::new(0.0, 4.0, -5.0)),
        ("Open field", Vec3::new(0.0, 18.0, 5.0), Vec3::new(0.0, 1.0, 55.0)),
        ("Behind wall", Vec3::new(0.0, 16.0, -8.0), Vec3::new(0.0, 4.0, -45.0)),
    ];
    entries
        .into_iter()
        .map(|(name, position, target)| View {
            name: name.to_owned(),
            position,
            forward: (target - position).normalize_or(Vec3::NEG_Z),
            fov_degrees: None,
        })
        .collect()
}

pub fn build() -> Result<CullingStressScene, CullingStressError> {
    let mut world = World::default();
    let materials = palette();
    let wall_material = MaterialKey::new(0);
    let ground_material = MaterialKey::new(1);
    let object_material_base = 2u32;
    let object_material_count = u32::try_from(materials.len()).unwrap_or(2).saturating_sub(2);

    world.spawn(
        Transform::new(Vec3::new(0.0, 10.0, -5.0), Quat::IDENTITY, Vec3::new(120.0, 20.0, 2.0))?,
        Model { mesh: CUBE, material: wall_material },
    );
    world.spawn(
        Transform::new(Vec3::new(-58.0, 10.0, -45.0), Quat::IDENTITY, Vec3::new(2.0, 20.0, 82.0))?,
        Model { mesh: CUBE, material: wall_material },
    );
    world.spawn(
        Transform::new(Vec3::new(58.0, 10.0, -45.0), Quat::IDENTITY, Vec3::new(2.0, 20.0, 82.0))?,
        Model { mesh: CUBE, material: wall_material },
    );

    for layer in 0..OCCLUDED_LAYERS {
        let y = 0.75 + layer as f32 * 2.2;
        for row in 0..OCCLUDED_ROWS {
            let z = -10.0 - row as f32 * 1.45;
            for col in 0..OCCLUDED_COLS {
                let x = (col as f32 - (OCCLUDED_COLS - 1) as f32 * 0.5) * 1.5;
                let idx = (layer * OCCLUDED_ROWS + row) * OCCLUDED_COLS + col;
                let mesh = if idx.is_multiple_of(2) { CUBE } else { SPHERE };
                let material =
                    MaterialKey::new(object_material_base + (idx % object_material_count));
                let scale = if mesh == SPHERE { Vec3::splat(0.45) } else { Vec3::splat(0.8) };
                world.spawn(
                    Transform::new(Vec3::new(x, y, z), Quat::IDENTITY, scale)?,
                    Model { mesh, material },
                );
            }
        }
    }

    for row in 0..OPEN_ROWS {
        let z = 14.0 + row as f32 * 1.5;
        for col in 0..OPEN_COLS {
            let x = (col as f32 - (OPEN_COLS - 1) as f32 * 0.5) * 1.5;
            let idx = row * OPEN_COLS + col;
            let mesh = if idx.is_multiple_of(2) { SPHERE } else { CUBE };
            let material = MaterialKey::new(object_material_base + (idx % object_material_count));
            let scale = if mesh == SPHERE { Vec3::splat(0.42) } else { Vec3::splat(0.75) };
            world.spawn(
                Transform::new(Vec3::new(x, 0.55, z), Quat::IDENTITY, scale)?,
                Model { mesh, material },
            );
        }
    }

    let ground = world.spawn(
        Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::new(GROUND_SIZE, 1.0, GROUND_SIZE))?,
        Model { mesh: PLANE, material: ground_material },
    );

    Ok(CullingStressScene {
        world,
        assets: Assets { meshes: vec![sphere()?, cube()?, plane()?], materials },
        ground,
    })
}

fn palette() -> Vec<Material> {
    let entries = [
        (Vec3::new(0.28, 0.30, 0.34), 0.0, 0.85),
        (Vec3::splat(0.32), 0.0, 0.9),
        (Vec3::new(0.82, 0.28, 0.20), 0.0, 0.45),
        (Vec3::new(0.20, 0.55, 0.82), 0.0, 0.35),
        (Vec3::new(0.24, 0.72, 0.42), 0.0, 0.55),
        (Vec3::new(0.92, 0.72, 0.25), 1.0, 0.25),
        (Vec3::new(0.75, 0.76, 0.78), 1.0, 0.20),
        (Vec3::new(0.68, 0.34, 0.72), 0.0, 0.40),
    ];
    entries
        .into_iter()
        .map(|(base_color, metallic, roughness)| Material {
            base_color,
            metallic,
            roughness,
            normal_scale: 1.0,
            base_color_texture: None,
            normal_texture: None,
            roughness_metallic_texture: None,
        })
        .collect()
}

fn index(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn frame(normal: Vec3, tangent: Vec3, v_direction: Vec3) -> Result<u32, CullingStressError> {
    let handedness = if normal.cross(tangent).dot(v_direction) < 0.0 { -1.0 } else { 1.0 };
    TangentFrame::encode(normal.to_array(), [tangent.x, tangent.y, tangent.z, handedness])
        .map(TangentFrame::bits)
        .ok_or(CullingStressError::ZeroNormal)
}

fn sphere() -> Result<Mesh, CullingStressError> {
    let mut positions = Vec::new();
    let mut attributes = Vec::new();
    for ring in 0..=SPHERE_RINGS {
        let polar = PI * ring as f32 / SPHERE_RINGS as f32;
        for segment in 0..=SPHERE_SEGMENTS {
            let azimuth = TAU * segment as f32 / SPHERE_SEGMENTS as f32;
            let point =
                Vec3::new(polar.sin() * azimuth.cos(), polar.cos(), -polar.sin() * azimuth.sin());
            let tangent = Vec3::new(-azimuth.sin(), 0.0, -azimuth.cos());
            let v_direction =
                Vec3::new(polar.cos() * azimuth.cos(), -polar.sin(), -polar.cos() * azimuth.sin());
            let uv = [segment as f32 / SPHERE_SEGMENTS as f32, ring as f32 / SPHERE_RINGS as f32];
            positions.push(point.to_array());
            attributes.push(VertexAttributes { frame: frame(point, tangent, v_direction)?, uv });
        }
    }
    let row = SPHERE_SEGMENTS + 1;
    let mut indices = Vec::new();
    for ring in 0..SPHERE_RINGS {
        for segment in 0..SPHERE_SEGMENTS {
            let a = ring * row + segment;
            let b = a + row;
            indices.extend_from_slice(&[a, b, b + 1, a, b + 1, a + 1]);
        }
    }
    Ok(Mesh { positions, attributes, indices })
}

fn cube() -> Result<Mesh, CullingStressError> {
    let faces = [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (Vec3::NEG_X, Vec3::Z, Vec3::Y),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (Vec3::NEG_Y, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (Vec3::NEG_Z, Vec3::Y, Vec3::X),
    ];
    let mut mesh = Mesh::default();
    for (normal, u, v) in faces {
        quad(&mut mesh, normal * 0.5, normal, u * 0.5, v * 0.5)?;
    }
    Ok(mesh)
}

fn plane() -> Result<Mesh, CullingStressError> {
    let mut mesh = Mesh::default();
    quad(&mut mesh, Vec3::ZERO, Vec3::Y, Vec3::Z * 0.5, Vec3::X * 0.5)?;
    Ok(mesh)
}

fn quad(
    mesh: &mut Mesh,
    center: Vec3,
    normal: Vec3,
    u: Vec3,
    v: Vec3,
) -> Result<(), CullingStressError> {
    let first = index(mesh.positions.len());
    let encoded = frame(normal, u.normalize(), -v)?;
    let corners = [
        (center - u - v, [0.0, 1.0]),
        (center + u - v, [1.0, 1.0]),
        (center + u + v, [1.0, 0.0]),
        (center - u + v, [0.0, 0.0]),
    ];
    for (corner, uv) in corners {
        mesh.positions.push(corner.to_array());
        mesh.attributes.push(VertexAttributes { frame: encoded, uv });
    }
    mesh.indices.extend_from_slice(&[first, first + 1, first + 2, first, first + 2, first + 3]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_creates_stress_scene_with_objects_and_saved_views() {
        let built = build().expect("building culling stress scene failed");
        let objects = built.world.snapshot();
        assert!(objects.len() >= 16_384, "expected at least 16384 objects, got {}", objects.len());
        assert_eq!(built.assets.meshes.len(), 3);
        for mesh in &built.assets.meshes {
            assert!(!mesh.positions.is_empty());
            assert_eq!(mesh.positions.len(), mesh.attributes.len());
            assert_eq!(mesh.indices.len() % 3, 0);
        }
        let mesh_count = built.assets.meshes.len();
        let material_count = built.assets.materials.len();
        for object in &objects {
            assert!((object.model.mesh.get() as usize) < mesh_count);
            assert!((object.model.material.get() as usize) < material_count);
            assert!(object.transform.matrix().is_finite());
        }

        let saved = views();
        assert_eq!(saved.len(), 3);
        let names: Vec<&str> = saved.iter().map(|view| view.name.as_str()).collect();
        assert_eq!(names, ["Occluded wall", "Open field", "Behind wall"]);
    }
}
