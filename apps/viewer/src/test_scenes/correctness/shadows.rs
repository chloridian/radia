use glam::{Quat, Vec3};
use render::Material;
use thiserror::Error;
use world::{MaterialKey, MeshKey, Model, ObjectId, Transform, TransformError, World};

use crate::{
    scene::Assets,
    test_scenes::primitives::{cube, plane, sphere},
    views::View,
};

const SPHERE_SEGMENTS: u32 = 24;
const SPHERE_RINGS: u32 = 16;
const GROUND_SIZE: f32 = 400.0;

const SPHERE: MeshKey = MeshKey::new(0);
const CUBE: MeshKey = MeshKey::new(1);
const PLANE: MeshKey = MeshKey::new(2);

const MAT_GROUND: MaterialKey = MaterialKey::new(0);
const MAT_CONCRETE: MaterialKey = MaterialKey::new(1);
const MAT_SLOPE: MaterialKey = MaterialKey::new(2);
const MAT_DARK: MaterialKey = MaterialKey::new(3);
const MAT_ACCENT_C0: MaterialKey = MaterialKey::new(4);
const MAT_ACCENT_C1: MaterialKey = MaterialKey::new(5);
const MAT_ACCENT_C2: MaterialKey = MaterialKey::new(6);
const MAT_ACCENT_C3: MaterialKey = MaterialKey::new(7);

pub struct ShadowTestScene {
    pub world: World,
    pub assets: Assets,
    pub ground: ObjectId,
}

#[derive(Debug, Error)]
pub enum ShadowTestError {
    #[error(transparent)]
    Transform(#[from] TransformError),
    #[error("the shadow test scene has a vertex with a zero normal")]
    ZeroNormal,
}

pub fn views() -> Vec<View> {
    let entries = [
        ("Cubes and slopes", Vec3::new(-16.0, 5.5, 13.0), Vec3::new(-7.5, 1.2, -2.0)),
        ("Grazing wall and contact", Vec3::new(11.0, 2.2, 6.5), Vec3::new(26.0, 2.0, -5.0)),
        ("Penumbra heights", Vec3::new(-32.0, 10.0, 42.0), Vec3::new(-16.0, 2.0, 24.0)),
        ("Cascade lane", Vec3::new(0.0, 3.2, 8.0), Vec3::new(0.0, 1.5, -60.0)),
        ("Overview", Vec3::new(-38.0, 34.0, 48.0), Vec3::new(4.0, 0.0, -18.0)),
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

pub fn build() -> Result<ShadowTestScene, ShadowTestError> {
    let mut world = World::default();
    let materials = palette();

    add_grounded_cubes_and_spheres(&mut world)?;
    add_sloped_receivers(&mut world)?;
    add_thin_geometry(&mut world)?;
    add_multi_height_casters(&mut world)?;
    add_cascade_avenue(&mut world)?;
    add_contact_shadow_cases(&mut world)?;
    let dynamic = add_cascade_accent_targets(&mut world)?;

    let ground = world.spawn(
        Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::new(GROUND_SIZE, 1.0, GROUND_SIZE))?,
        Model { mesh: PLANE, material: MAT_GROUND },
    );

    let meshes = vec![
        sphere(SPHERE_SEGMENTS, SPHERE_RINGS).ok_or(ShadowTestError::ZeroNormal)?,
        cube().ok_or(ShadowTestError::ZeroNormal)?,
        plane().ok_or(ShadowTestError::ZeroNormal)?,
    ];
    Ok(ShadowTestScene { world, assets: Assets { meshes, materials, dynamic }, ground })
}

fn add_grounded_cubes_and_spheres(world: &mut World) -> Result<(), ShadowTestError> {
    let cube_sizes = [0.25f32, 0.5, 1.0, 2.0, 4.0];
    let mut x = -17.0f32;
    for size in cube_sizes {
        world.spawn(
            Transform::new(Vec3::new(x, size * 0.5, 4.5), Quat::IDENTITY, Vec3::splat(size))?,
            Model { mesh: CUBE, material: MAT_CONCRETE },
        );
        x += size + 1.5;
    }

    let rotated_cubes =
        [(Vec3::new(-14.0, 0.5, 8.0), 30.0f32, 1.0f32), (Vec3::new(-10.5, 1.0, 8.0), 45.0, 2.0)];
    for (pos, degrees, size) in rotated_cubes {
        world.spawn(
            Transform::new(pos, Quat::from_rotation_y(degrees.to_radians()), Vec3::splat(size))?,
            Model { mesh: CUBE, material: MAT_CONCRETE },
        );
    }

    let sphere_radii = [0.25f32, 0.5, 1.0, 1.5];
    let mut sx = -16.0f32;
    for radius in sphere_radii {
        world.spawn(
            Transform::new(Vec3::new(sx, radius, 0.0), Quat::IDENTITY, Vec3::splat(radius))?,
            Model { mesh: SPHERE, material: MAT_CONCRETE },
        );
        sx += radius * 2.0 + 1.5;
    }
    Ok(())
}

fn add_sloped_receivers(world: &mut World) -> Result<(), ShadowTestError> {
    let angles_deg = [15.0f32, 30.0, 45.0, 60.0];
    let ramp_width = 3.2;
    let ramp_length = 4.0;
    let ramp_thickness = 0.25;
    let cube_size = 0.8;

    for (index, degrees) in angles_deg.into_iter().enumerate() {
        let angle = degrees.to_radians();
        let rot = Quat::from_rotation_x(-angle);
        let x = -18.0 + index as f32 * 4.5;
        let z = -6.5;
        let half_height = (ramp_length * 0.5) * angle.sin() + (ramp_thickness * 0.5) * angle.cos();
        let ramp_center = Vec3::new(x, half_height, z);

        world.spawn(
            Transform::new(ramp_center, rot, Vec3::new(ramp_width, ramp_thickness, ramp_length))?,
            Model { mesh: CUBE, material: MAT_SLOPE },
        );

        let surface_normal = rot * Vec3::Y;
        let cube_center = ramp_center + surface_normal * (ramp_thickness * 0.5 + cube_size * 0.5);
        world.spawn(
            Transform::new(cube_center, rot, Vec3::splat(cube_size))?,
            Model { mesh: CUBE, material: MAT_CONCRETE },
        );
    }
    Ok(())
}

fn add_thin_geometry(world: &mut World) -> Result<(), ShadowTestError> {
    world.spawn(
        Transform::new(Vec3::new(16.0, 1.75, 2.0), Quat::IDENTITY, Vec3::new(6.0, 3.5, 0.08))?,
        Model { mesh: CUBE, material: MAT_CONCRETE },
    );

    for i in 0..10 {
        let x = 21.0 + i as f32 * 0.8;
        world.spawn(
            Transform::new(Vec3::new(x, 1.5, 2.0), Quat::IDENTITY, Vec3::new(0.10, 3.0, 0.10))?,
            Model { mesh: CUBE, material: MAT_DARK },
        );
    }

    let louver_x = 33.0;
    let louver_z = 2.0;
    let louver_width = 4.0;
    for post_x in [louver_x - louver_width * 0.5, louver_x + louver_width * 0.5] {
        world.spawn(
            Transform::new(
                Vec3::new(post_x, 1.6, louver_z),
                Quat::IDENTITY,
                Vec3::new(0.12, 3.2, 0.20),
            )?,
            Model { mesh: CUBE, material: MAT_DARK },
        );
    }
    let slat_thickness = 0.08;
    let slat_gap = 0.25;
    for i in 0..8 {
        let y = 0.4 + i as f32 * (slat_thickness + slat_gap);
        world.spawn(
            Transform::new(
                Vec3::new(louver_x, y, louver_z),
                Quat::IDENTITY,
                Vec3::new(louver_width, slat_thickness, 0.24),
            )?,
            Model { mesh: CUBE, material: MAT_CONCRETE },
        );
    }
    Ok(())
}

fn add_multi_height_casters(world: &mut World) -> Result<(), ShadowTestError> {
    let heights = [0.3f32, 1.5, 4.0, 8.0, 14.0];
    let beam_thickness = 0.24;
    let beam_length = 4.0;
    let beam_depth = 0.8;

    for (index, height) in heights.into_iter().enumerate() {
        let x = -26.0 + index as f32 * 5.2;
        let z = 24.0;
        let beam_y = height + beam_thickness * 0.5;
        world.spawn(
            Transform::new(
                Vec3::new(x, beam_y, z),
                Quat::IDENTITY,
                Vec3::new(beam_length, beam_thickness, beam_depth),
            )?,
            Model { mesh: CUBE, material: MAT_CONCRETE },
        );
        for post_x in [x - beam_length * 0.5 + 0.12, x + beam_length * 0.5 - 0.12] {
            world.spawn(
                Transform::new(
                    Vec3::new(post_x, height * 0.5, z),
                    Quat::IDENTITY,
                    Vec3::new(0.20, height, 0.20),
                )?,
                Model { mesh: CUBE, material: MAT_DARK },
            );
        }
    }
    Ok(())
}

fn add_cascade_avenue(world: &mut World) -> Result<(), ShadowTestError> {
    let steps = 46;
    for i in 0..steps {
        let z = -(i as f32) * 4.0;
        let x = if i % 2 == 0 { -3.0 } else { 3.0 };
        world.spawn(
            Transform::new(Vec3::new(x, 1.0, z), Quat::IDENTITY, Vec3::new(0.6, 2.0, 0.6))?,
            Model { mesh: CUBE, material: MAT_CONCRETE },
        );
    }
    Ok(())
}

fn add_contact_shadow_cases(world: &mut World) -> Result<(), ShadowTestError> {
    let wall_z = -8.0;
    let wall_thickness = 0.30;
    world.spawn(
        Transform::new(
            Vec3::new(30.0, 3.0, wall_z),
            Quat::IDENTITY,
            Vec3::new(40.0, 6.0, wall_thickness),
        )?,
        Model { mesh: CUBE, material: MAT_CONCRETE },
    );

    let rod_thickness = 0.06;
    let rod_z = wall_z + wall_thickness * 0.5 + 0.15 + rod_thickness * 0.5;
    for i in 0..8 {
        let x = 18.0 + i as f32 * 1.5;
        world.spawn(
            Transform::new(
                Vec3::new(x, 1.5, rod_z),
                Quat::IDENTITY,
                Vec3::new(rod_thickness, 3.0, rod_thickness),
            )?,
            Model { mesh: CUBE, material: MAT_DARK },
        );
    }

    let riser = 0.15;
    let tread = 0.25;
    for step in 0..12 {
        let step_height = (step + 1) as f32 * riser;
        let z = 8.0 + step as f32 * tread;
        world.spawn(
            Transform::new(
                Vec3::new(14.0, step_height * 0.5, z),
                Quat::IDENTITY,
                Vec3::new(2.0, step_height, tread),
            )?,
            Model { mesh: CUBE, material: MAT_SLOPE },
        );
    }
    Ok(())
}

fn add_cascade_accent_targets(world: &mut World) -> Result<Vec<ObjectId>, ShadowTestError> {
    let targets = [
        (-6.0f32, MAT_ACCENT_C0),
        (-22.0, MAT_ACCENT_C1),
        (-55.0, MAT_ACCENT_C2),
        (-100.0, MAT_ACCENT_C3),
    ];
    let mut dynamic = Vec::with_capacity(targets.len());
    for (z, material) in targets {
        let id = world.spawn(
            Transform::new(Vec3::new(0.0, 1.25, z), Quat::IDENTITY, Vec3::new(1.2, 2.5, 1.2))?,
            Model { mesh: CUBE, material },
        );
        dynamic.push(id);
    }
    Ok(dynamic)
}

fn palette() -> Vec<Material> {
    let entries = [
        (Vec3::splat(0.50), 0.0, 0.92),
        (Vec3::splat(0.68), 0.0, 0.85),
        (Vec3::new(0.58, 0.60, 0.62), 0.0, 0.88),
        (Vec3::new(0.24, 0.26, 0.30), 0.0, 0.78),
        (Vec3::new(0.88, 0.24, 0.20), 0.0, 0.45),
        (Vec3::new(0.20, 0.74, 0.34), 0.0, 0.45),
        (Vec3::new(0.20, 0.48, 0.88), 0.0, 0.45),
        (Vec3::new(0.92, 0.74, 0.18), 0.0, 0.45),
    ];
    entries
        .into_iter()
        .map(|(base_color, metallic, roughness)| Material {
            base_color,
            metallic,
            roughness,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: None,
            normal_texture: None,
            roughness_metallic_texture: None,
            occlusion_texture: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_creates_shadow_test_scene_with_objects_and_saved_views() {
        let built = build().expect("building shadow test scene failed");
        let objects = built.world.snapshot();
        assert_eq!(objects.len(), 127);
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
        assert_eq!(saved.len(), 5);
        let names: Vec<&str> = saved.iter().map(|view| view.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Cubes and slopes",
                "Grazing wall and contact",
                "Penumbra heights",
                "Cascade lane",
                "Overview",
            ]
        );
    }
}
