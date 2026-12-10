use std::{collections::HashSet, f32::consts::FRAC_PI_4, path::PathBuf};

use assets::{
    AlphaMode, BlockFormat, CompiledLevel, CompiledMesh, CompiledModel, CompiledPrimitive,
    CompiledTexture, Instance, Material as AssetMaterial, MaterialTextures, TangentFrame,
    TextureJob, VertexAttributes as AssetVertexAttributes,
};
use glam::{Mat4, Quat, Vec3};
use render::{Material, Texture};
use world::{TransformError, World};

use super::assembly::{ModelParts, SceneAssembly, SkippedObject};

fn triangle_primitive(material: Option<usize>) -> CompiledPrimitive {
    let frame = TangentFrame::encode([0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]).unwrap();
    CompiledPrimitive {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        attributes: vec![
            AssetVertexAttributes { frame, uv: [0.0, 0.0] },
            AssetVertexAttributes { frame, uv: [1.0, 0.0] },
            AssetVertexAttributes { frame, uv: [0.0, 1.0] },
        ],
        indices: vec![0, 1, 2],
        material,
    }
}

fn compiled_mesh(primitives: Vec<CompiledPrimitive>) -> CompiledMesh {
    CompiledMesh { name: None, primitives, min: [0.0, 0.0, 0.0], max: [1.0, 1.0, 0.0] }
}

fn instance(mesh: usize, world: Mat4) -> Instance {
    Instance { mesh, node: 0, name: None, world, mirrored: false }
}

fn opaque_material() -> AssetMaterial {
    AssetMaterial {
        name: None,
        base_color_factor: [1.0, 1.0, 1.0, 1.0],
        metallic_factor: 0.0,
        roughness_factor: 0.5,
        emissive_factor: [0.0, 0.0, 0.0],
        normal_scale: 1.0,
        occlusion_strength: 1.0,
        alpha_mode: AlphaMode::Opaque,
        double_sided: false,
        base_color: None,
        normal: None,
        metallic_roughness: None,
        occlusion: None,
    }
}

fn base_color_job(name: &str) -> TextureJob {
    TextureJob::BaseColor { image: PathBuf::from(name) }
}

fn normal_job(name: &str) -> TextureJob {
    TextureJob::Normal { image: PathBuf::from(name) }
}

fn compiled_texture(format: BlockFormat) -> CompiledTexture {
    let block_bytes = match format {
        BlockFormat::Bc7Srgb | BlockFormat::Bc5 => 16,
        BlockFormat::Bc4 => 8,
    };
    CompiledTexture {
        format,
        levels: vec![CompiledLevel { width: 4, height: 4, blocks: vec![0; block_bytes] }],
    }
}

#[test]
fn primitives_become_one_mesh_and_object_each() {
    let mut assembly = SceneAssembly::new();
    let mut world = World::default();
    let model = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0)), triangle_primitive(Some(0))])],
        instances: vec![
            instance(0, Mat4::IDENTITY),
            instance(0, Mat4::from_translation(Vec3::new(2.0, 0.0, 0.0))),
        ],
        cameras: Vec::new(),
        material_count: 1,
    };
    let materials = [opaque_material()];
    let parts =
        ModelParts { model: &model, materials: &materials, textures: &[], material_textures: &[] };

    let assembled = assembly.add_model(parts).unwrap();
    let placed = assembled.place(&mut world, Mat4::IDENTITY);

    assert_eq!(assembled.changes.meshes.len(), 2);
    assert_eq!(placed.objects.len(), 4);
    assert_eq!(world.snapshot().len(), 4);
    let mesh_ids: HashSet<_> = assembled.changes.meshes.iter().map(|(id, _)| *id).collect();
    assert_eq!(mesh_ids.len(), 2);
}

#[test]
fn placing_a_model_again_adds_objects_without_meshes_or_materials() {
    let mut assembly = SceneAssembly::new();
    let mut world = World::default();
    let model = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0)), triangle_primitive(None)])],
        instances: vec![instance(0, Mat4::IDENTITY), instance(0, Mat4::IDENTITY)],
        cameras: Vec::new(),
        material_count: 1,
    };
    let materials = [opaque_material()];
    let parts =
        ModelParts { model: &model, materials: &materials, textures: &[], material_textures: &[] };
    let placements = 5;

    let assembled = assembly.add_model(parts).unwrap();
    let placed: Vec<_> = (0..placements)
        .map(|index| {
            let root = Mat4::from_translation(Vec3::new(index as f32, 0.0, 0.0));
            assembled.place(&mut world, root)
        })
        .collect();

    assert_eq!(assembled.changes.meshes.len(), 2);
    assert_eq!(assembled.changes.materials.len(), 2);
    assert!(placed.iter().all(|placed| placed.objects.len() == 4));
    assert_eq!(world.snapshot().len(), 4 * placements);
    let used_meshes: HashSet<_> =
        placed.iter().flat_map(|placed| &placed.objects).map(|object| object.mesh).collect();
    let assembled_meshes: HashSet<_> = assembled.changes.meshes.iter().map(|(id, _)| *id).collect();
    assert_eq!(used_meshes, assembled_meshes);
}

#[test]
fn ids_stay_unique_across_models() {
    let mut assembly = SceneAssembly::new();
    let model = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
        instances: vec![instance(0, Mat4::IDENTITY)],
        cameras: Vec::new(),
        material_count: 1,
    };
    let materials = [opaque_material()];
    let textures_a = [base_color_job("a.png")];
    let textures_b = [base_color_job("b.png")];
    let material_textures = [MaterialTextures {
        base_color: Some(0),
        normal: None,
        roughness_metallic: None,
        occlusion: None,
    }];

    let first = assembly
        .add_model(ModelParts {
            model: &model,
            materials: &materials,
            textures: &textures_a,
            material_textures: &material_textures,
        })
        .unwrap();
    let second = assembly
        .add_model(ModelParts {
            model: &model,
            materials: &materials,
            textures: &textures_b,
            material_textures: &material_textures,
        })
        .unwrap();

    let first_tex =
        assembly.add_texture(&textures_a[0], compiled_texture(BlockFormat::Bc7Srgb)).unwrap();
    let second_tex =
        assembly.add_texture(&textures_b[0], compiled_texture(BlockFormat::Bc7Srgb)).unwrap();

    let mesh_ids: HashSet<_> =
        first.changes.meshes.iter().chain(&second.changes.meshes).map(|(id, _)| *id).collect();
    let material_ids: HashSet<_> = first
        .changes
        .materials
        .iter()
        .chain(&second.changes.materials)
        .map(|(id, _)| *id)
        .collect();
    let texture_ids: HashSet<_> =
        first_tex.textures.iter().chain(&second_tex.textures).map(|(id, _)| *id).collect();

    assert_eq!(mesh_ids.len(), 2);
    assert_eq!(material_ids.len(), 2);
    assert_eq!(texture_ids.len(), 2);
}

#[test]
fn shared_texture_job_is_submitted_once() {
    let mut assembly = SceneAssembly::new();
    let shared = base_color_job("shared.png");
    let model_a = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0)), triangle_primitive(Some(1))])],
        instances: vec![instance(0, Mat4::IDENTITY)],
        cameras: Vec::new(),
        material_count: 2,
    };
    let materials_a = [opaque_material(), opaque_material()];
    let textures = [shared.clone()];
    let material_textures_a = [
        MaterialTextures {
            base_color: Some(0),
            normal: None,
            roughness_metallic: None,
            occlusion: None,
        },
        MaterialTextures {
            base_color: Some(0),
            normal: None,
            roughness_metallic: None,
            occlusion: None,
        },
    ];

    let first = assembly
        .add_model(ModelParts {
            model: &model_a,
            materials: &materials_a,
            textures: &textures,
            material_textures: &material_textures_a,
        })
        .unwrap();

    let model_b = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
        instances: vec![instance(0, Mat4::IDENTITY)],
        cameras: Vec::new(),
        material_count: 1,
    };
    let materials_b = [opaque_material()];
    let material_textures_b = [MaterialTextures {
        base_color: Some(0),
        normal: None,
        roughness_metallic: None,
        occlusion: None,
    }];

    let second = assembly
        .add_model(ModelParts {
            model: &model_b,
            materials: &materials_b,
            textures: &textures,
            material_textures: &material_textures_b,
        })
        .unwrap();

    assert_eq!(first.texture_jobs, vec![shared.clone()]);
    assert!(second.texture_jobs.is_empty());

    let tex_changes =
        assembly.add_texture(&shared, compiled_texture(BlockFormat::Bc7Srgb)).unwrap();
    assert_eq!(tex_changes.textures.len(), 1);
    let expected_id = tex_changes.textures[0].0;
    assert_eq!(tex_changes.materials.len(), 3);
    assert!(
        tex_changes
            .materials
            .iter()
            .all(|(_, material)| material.base_color_texture == Some(expected_id))
    );
}

#[test]
fn material_uses_texture_once_it_is_ready() {
    let mut assembly = SceneAssembly::new();
    let base = base_color_job("albedo.png");
    let normal = normal_job("normal.png");
    let model = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
        instances: vec![instance(0, Mat4::IDENTITY)],
        cameras: Vec::new(),
        material_count: 1,
    };
    let materials = [opaque_material()];
    let textures = [base.clone(), normal];
    let material_textures = [MaterialTextures {
        base_color: Some(0),
        normal: Some(1),
        roughness_metallic: None,
        occlusion: None,
    }];

    let added = assembly
        .add_model(ModelParts {
            model: &model,
            materials: &materials,
            textures: &textures,
            material_textures: &material_textures,
        })
        .unwrap();

    assert_eq!(added.changes.materials.len(), 1);
    assert_eq!(added.changes.materials[0].1.base_color_texture, None);
    assert_eq!(added.changes.materials[0].1.normal_texture, None);

    let ready = assembly.add_texture(&base, compiled_texture(BlockFormat::Bc7Srgb)).unwrap();
    assert_eq!(ready.textures.len(), 1);
    let texture_id = ready.textures[0].0;
    assert_eq!(ready.materials.len(), 1);
    assert_eq!(ready.materials[0].1.base_color_texture, Some(texture_id));
    assert_eq!(ready.materials[0].1.normal_texture, None);
}

#[test]
fn texture_results_change_state_once() {
    enum Initial {
        Waiting,
        Ready,
        Failed,
        Unknown,
    }
    enum Action {
        Add,
        Fail,
    }

    let cases = [
        (Initial::Waiting, Action::Add, true, 1, false),
        (Initial::Ready, Action::Add, false, 0, false),
        (Initial::Failed, Action::Add, false, 0, false),
        (Initial::Unknown, Action::Add, false, 0, false),
        (Initial::Ready, Action::Fail, true, 1, false),
        (Initial::Waiting, Action::Fail, true, 0, true),
    ];

    for (initial, action, expect_some, expected_materials, check_later_add_none) in cases {
        let mut assembly = SceneAssembly::new();
        let job = base_color_job("tex.png");
        let unknown = base_color_job("other.png");
        let model = CompiledModel {
            meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
            instances: vec![instance(0, Mat4::IDENTITY)],
            cameras: Vec::new(),
            material_count: 1,
        };
        let materials = [opaque_material()];
        let textures = [job.clone()];
        let material_textures = [MaterialTextures {
            base_color: Some(0),
            normal: None,
            roughness_metallic: None,
            occlusion: None,
        }];
        assembly
            .add_model(ModelParts {
                model: &model,
                materials: &materials,
                textures: &textures,
                material_textures: &material_textures,
            })
            .unwrap();

        let target = match initial {
            Initial::Waiting => &job,
            Initial::Ready => {
                assembly.add_texture(&job, compiled_texture(BlockFormat::Bc7Srgb)).unwrap();
                &job
            }
            Initial::Failed => {
                assembly.fail_texture(&job);
                &job
            }
            Initial::Unknown => &unknown,
        };

        match action {
            Action::Add => {
                let result = assembly.add_texture(target, compiled_texture(BlockFormat::Bc7Srgb));
                assert_eq!(result.is_some(), expect_some);
                if let Some(changes) = result {
                    assert_eq!(changes.materials.len(), expected_materials);
                }
            }
            Action::Fail => {
                let changes = assembly.fail_texture(target);
                assert_eq!(changes.materials.len(), expected_materials);
                if expected_materials > 0 {
                    assert_eq!(changes.materials[0].1.base_color_texture, None);
                }
                if check_later_add_none {
                    assert!(
                        assembly
                            .add_texture(target, compiled_texture(BlockFormat::Bc7Srgb))
                            .is_none()
                    );
                }
            }
        }
    }
}

#[test]
fn skipped_objects_are_reported() {
    let blend_material = AssetMaterial { alpha_mode: AlphaMode::Blend, ..opaque_material() };
    let cases = [
        (blend_material, Mat4::IDENTITY, 0, SkippedObject::Blend { material: 0 }),
        (
            opaque_material(),
            Mat4::from_scale(Vec3::ZERO),
            1,
            SkippedObject::Transform { instance: 0, error: TransformError::ZeroScale },
        ),
        (
            opaque_material(),
            Mat4::from_translation(Vec3::new(20_000.0, 0.0, 0.0)),
            1,
            SkippedObject::Transform { instance: 0, error: TransformError::TooFar },
        ),
    ];

    for (material, matrix, expected_meshes, expected_skipped) in cases {
        let mut assembly = SceneAssembly::new();
        let mut world = World::default();
        let model = CompiledModel {
            meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
            instances: vec![instance(0, matrix)],
            cameras: Vec::new(),
            material_count: 1,
        };
        let materials = [material];
        let assembled = assembly
            .add_model(ModelParts {
                model: &model,
                materials: &materials,
                textures: &[],
                material_textures: &[],
            })
            .unwrap();
        let placed = assembled.place(&mut world, Mat4::IDENTITY);

        assert_eq!(assembled.changes.meshes.len(), expected_meshes);
        assert!(placed.objects.is_empty());
        assert!(world.snapshot().is_empty());
        let skipped: Vec<_> = assembled.skipped.iter().chain(&placed.skipped).cloned().collect();
        assert_eq!(skipped, vec![expected_skipped]);
    }
}

#[test]
fn placement_skips_transforms_it_would_reshape() {
    let turn = Quat::from_rotation_z(FRAC_PI_4);
    let stretch = Vec3::new(1.0, 2.0, 3.0);
    let cases = [
        ("uniform scale with rotation", Vec3::splat(2.0), Vec3::ONE, turn, None),
        ("non-uniform scale without rotation", stretch, Vec3::ONE, Quat::IDENTITY, None),
        ("non-uniform scale and rotation on one node", Vec3::ONE, stretch, turn, None),
        (
            "rotated child of a non-uniform parent",
            Vec3::new(1.0, 2.0, 1.0),
            Vec3::ONE,
            turn,
            Some(TransformError::Sheared),
        ),
    ];

    for (name, parent_scale, child_scale, child_rotation, expected) in cases {
        let root = Mat4::from_scale(parent_scale);
        let local = Mat4::from_scale_rotation_translation(child_scale, child_rotation, Vec3::ZERO);
        let mut assembly = SceneAssembly::new();
        let mut world = World::default();
        let model = CompiledModel {
            meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
            instances: vec![instance(0, local)],
            cameras: Vec::new(),
            material_count: 1,
        };
        let materials = [opaque_material()];
        let assembled = assembly
            .add_model(ModelParts {
                model: &model,
                materials: &materials,
                textures: &[],
                material_textures: &[],
            })
            .unwrap();

        let placed = assembled.place(&mut world, root);

        match expected {
            None => {
                assert_eq!(placed.objects.len(), 1, "{name}");
                assert!(placed.skipped.is_empty(), "{name}");
            }
            Some(error) => {
                assert!(placed.objects.is_empty(), "{name}");
                assert_eq!(placed.skipped, [SkippedObject::Transform { instance: 0, error }]);
            }
        }
    }
}

#[test]
fn factors_are_clamped_for_the_renderer() {
    let cases = [
        AssetMaterial {
            base_color_factor: [-1.0, 2.0, f32::NAN, 1.0],
            metallic_factor: f32::INFINITY,
            roughness_factor: 0.0,
            normal_scale: f32::NEG_INFINITY,
            ..opaque_material()
        },
        AssetMaterial {
            base_color_factor: [f32::INFINITY, f32::NEG_INFINITY, 0.5, 1.0],
            metallic_factor: -0.5,
            roughness_factor: f32::NAN,
            normal_scale: f32::NAN,
            ..opaque_material()
        },
        AssetMaterial {
            base_color_factor: [0.25, 0.5, 0.75, 0.1],
            metallic_factor: 3.0,
            roughness_factor: 5.0,
            normal_scale: 2.0,
            ..opaque_material()
        },
    ];

    for material in cases {
        let mut assembly = SceneAssembly::new();
        let model = CompiledModel {
            meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
            instances: vec![instance(0, Mat4::IDENTITY)],
            cameras: Vec::new(),
            material_count: 1,
        };
        let materials = [material];
        let result = assembly
            .add_model(ModelParts {
                model: &model,
                materials: &materials,
                textures: &[],
                material_textures: &[],
            })
            .unwrap();

        let resolved = result.changes.materials[0].1;
        assert!((0.0..=1.0).contains(&resolved.base_color.x));
        assert!((0.0..=1.0).contains(&resolved.base_color.y));
        assert!((0.0..=1.0).contains(&resolved.base_color.z));
        assert!((0.0..=1.0).contains(&resolved.metallic));
        assert!((Material::MIN_ROUGHNESS..=1.0).contains(&resolved.roughness));
        assert!(resolved.normal_scale.is_finite());
    }
}

#[test]
fn textures_past_the_scene_limit_are_never_submitted() {
    let mut assembly = SceneAssembly::new();
    let count = Texture::MAX_PER_SCENE + 1;
    let textures: Vec<_> =
        (0..count).map(|index| base_color_job(&format!("{index}.png"))).collect();
    let materials: Vec<_> = (0..count).map(|_| opaque_material()).collect();
    let material_textures: Vec<_> = (0..count)
        .map(|index| MaterialTextures {
            base_color: Some(index),
            normal: None,
            roughness_metallic: None,
            occlusion: None,
        })
        .collect();
    let model = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
        instances: vec![instance(0, Mat4::IDENTITY)],
        cameras: Vec::new(),
        material_count: count,
    };

    let result = assembly
        .add_model(ModelParts {
            model: &model,
            materials: &materials,
            textures: &textures,
            material_textures: &material_textures,
        })
        .unwrap();

    assert_eq!(result.texture_jobs.len(), Texture::MAX_PER_SCENE);
    let extra = &textures[Texture::MAX_PER_SCENE];
    assert!(assembly.add_texture(extra, compiled_texture(BlockFormat::Bc7Srgb)).is_none());
}

#[test]
fn occlusion_texture_and_strength_wire_into_material() {
    let mut assembly = SceneAssembly::new();
    let ao_job = TextureJob::Occlusion { image: PathBuf::from("ao.png") };
    let model = CompiledModel {
        meshes: vec![compiled_mesh(vec![triangle_primitive(Some(0))])],
        instances: vec![instance(0, Mat4::IDENTITY)],
        cameras: Vec::new(),
        material_count: 1,
    };
    let materials = [AssetMaterial { occlusion_strength: 0.6, ..opaque_material() }];
    let textures = [ao_job.clone()];
    let material_textures = [MaterialTextures {
        base_color: None,
        normal: None,
        roughness_metallic: None,
        occlusion: Some(0),
    }];

    let added = assembly
        .add_model(ModelParts {
            model: &model,
            materials: &materials,
            textures: &textures,
            material_textures: &material_textures,
        })
        .unwrap();
    assert_eq!(added.texture_jobs, vec![ao_job.clone()]);
    assert_eq!(added.changes.materials[0].1.occlusion_strength, 0.6);
    assert_eq!(added.changes.materials[0].1.occlusion_texture, None);

    let ready = assembly.add_texture(&ao_job, compiled_texture(BlockFormat::Bc4)).unwrap();
    assert_eq!(ready.textures.len(), 1);
    assert_eq!(ready.textures[0].1.format, render::TextureFormat::Bc4);
    assert_eq!(ready.materials.len(), 1);
    assert_eq!(ready.materials[0].1.occlusion_strength, 0.6);
    assert_eq!(ready.materials[0].1.occlusion_texture, Some(ready.textures[0].0));
}
