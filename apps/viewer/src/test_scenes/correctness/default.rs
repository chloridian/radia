use std::f32::consts::{FRAC_PI_4, FRAC_PI_6, PI};

use glam::{Quat, Vec3};
use render::Material;
use thiserror::Error;
use world::{MaterialKey, MeshKey, Model, ObjectId, Transform, TransformError, World};

use crate::{
    scene::Assets,
    test_scenes::primitives::{cube, plane, sphere},
    views::View,
};

const SPHERE_SEGMENTS: u32 = 64;
const SPHERE_RINGS: u32 = 32;
const ROUGHNESS_STEPS: u32 = 7;
const GROUND_SIZE: f32 = 100.0;

const SPHERE: MeshKey = MeshKey::new(0);
const CUBE: MeshKey = MeshKey::new(1);
const PLANE: MeshKey = MeshKey::new(2);

pub struct TestScene {
    pub world: World,
    pub assets: Assets,
    pub ground: ObjectId,
}

#[derive(Debug, Error)]
pub enum TestSceneError {
    #[error(transparent)]
    Transform(#[from] TransformError),
    #[error("the test scene has a vertex with a zero normal")]
    ZeroNormal,
}

pub fn views() -> Vec<View> {
    let entries = [
        ("Overview", Vec3::new(0.0, 4.0, 10.0), Vec3::new(0.0, 0.5, -0.5)),
        ("Materials", Vec3::new(0.0, 1.6, 5.0), Vec3::new(0.0, 0.45, -0.3)),
        ("Thin edges", Vec3::new(-0.5, 1.5, 3.0), Vec3::new(-1.0, 1.4, -3.1)),
        ("Toward the light", Vec3::new(-6.4, 2.0, -5.4), Vec3::new(0.0, 0.45, -0.6)),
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

pub fn build() -> Result<TestScene, TestSceneError> {
    let mut scene = Builder::default();
    let nonmetal = Vec3::new(0.8, 0.32, 0.18);
    let metal = Vec3::new(1.0, 0.78, 0.34);
    for step in 0..ROUGHNESS_STEPS {
        let t = step as f32 / (ROUGHNESS_STEPS - 1) as f32;
        let roughness = Material::MIN_ROUGHNESS + (1.0 - Material::MIN_ROUGHNESS) * t;
        let x = (step as f32 - 3.0) * 1.1;
        scene.sphere(Vec3::new(x, 0.45, 0.0), 0.45, nonmetal, 0.0, roughness)?;
        scene.sphere(Vec3::new(x, 0.45, -1.2), 0.45, metal, 1.0, roughness)?;
    }
    for (index, albedo) in [0.04, 0.18, 0.9].into_iter().enumerate() {
        let x = 1.1 * index as f32 - 1.1;
        scene.sphere(Vec3::new(x, 0.45, 1.4), 0.45, Vec3::splat(albedo), 0.0, 0.5)?;
    }
    let gray = scene.material(Vec3::splat(0.5), 0.0, 0.6);
    let blue = scene.material(Vec3::new(0.15, 0.3, 0.75), 0.0, 0.35);
    let steel = scene.material(Vec3::new(0.56, 0.57, 0.58), 1.0, 0.25);
    scene.object(
        CUBE,
        gray,
        Transform::new(Vec3::new(-5.5, 0.5, -0.6), Quat::from_rotation_y(FRAC_PI_6), Vec3::ONE)?,
    );
    scene.object(
        CUBE,
        blue,
        Transform::new(
            Vec3::new(5.6, 0.8, -0.6),
            Quat::from_rotation_z(FRAC_PI_6) * Quat::from_rotation_y(FRAC_PI_4),
            Vec3::new(2.0, 0.4, 0.6),
        )?,
    );
    scene.object(
        CUBE,
        gray,
        Transform::new(
            Vec3::new(5.2, 0.35, 1.4),
            Quat::from_rotation_y(-FRAC_PI_6),
            Vec3::new(-1.0, 0.7, 0.7),
        )?,
    );
    for index in 0..6 {
        let angle = index as f32 * PI / 12.0;
        scene.object(
            CUBE,
            steel,
            Transform::new(
                Vec3::new(-3.6 + index as f32 * 0.45, 1.2, -3.2),
                Quat::from_rotation_z(angle - FRAC_PI_4),
                Vec3::new(0.02, 3.0, 0.02),
            )?,
        );
    }
    scene.object(
        CUBE,
        steel,
        Transform::new(
            Vec3::new(2.5, 1.6, -3.0),
            Quat::from_rotation_y(0.05),
            Vec3::new(8.0, 0.015, 0.015),
        )?,
    );
    let ground_material = scene.material(Vec3::splat(0.35), 0.0, 0.85);
    let ground = scene.object(
        PLANE,
        ground_material,
        Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::new(GROUND_SIZE, 1.0, GROUND_SIZE))?,
    );
    let meshes = vec![
        sphere(SPHERE_SEGMENTS, SPHERE_RINGS).ok_or(TestSceneError::ZeroNormal)?,
        cube().ok_or(TestSceneError::ZeroNormal)?,
        plane().ok_or(TestSceneError::ZeroNormal)?,
    ];
    Ok(TestScene {
        world: scene.world,
        assets: Assets { meshes, materials: scene.materials, dynamic: Vec::new() },
        ground,
    })
}

#[derive(Default)]
struct Builder {
    world: World,
    materials: Vec<Material>,
}

impl Builder {
    fn material(&mut self, base_color: Vec3, metallic: f32, roughness: f32) -> MaterialKey {
        self.materials.push(Material {
            base_color,
            metallic,
            roughness,
            normal_scale: 1.0,
            occlusion_strength: 1.0,
            base_color_texture: None,
            normal_texture: None,
            roughness_metallic_texture: None,
            occlusion_texture: None,
        });
        MaterialKey::new(index(self.materials.len() - 1))
    }

    fn object(&mut self, mesh: MeshKey, material: MaterialKey, transform: Transform) -> ObjectId {
        self.world.spawn(transform, Model { mesh, material })
    }

    fn sphere(
        &mut self,
        center: Vec3,
        radius: f32,
        color: Vec3,
        metallic: f32,
        roughness: f32,
    ) -> Result<(), TransformError> {
        let material = self.material(color, metallic, roughness);
        self.object(SPHERE, material, Transform::new(center, Quat::IDENTITY, Vec3::splat(radius))?);
        Ok(())
    }
}

fn index(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
