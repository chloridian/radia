use glam::{Affine3A, Vec3};

use super::{
    GpuMaterial, Material, MaterialId, Mesh, MeshId, Mobility, SceneChanges, SceneError,
    SceneIndex, SceneObject, Texture, TextureFormat, TextureId, TextureLevel, VertexAttributes,
};

type Case = (fn(&mut SceneChanges), fn(&SceneError) -> bool);

fn triangle() -> Mesh {
    let attribute = VertexAttributes { frame: 0x001ffbff, uv: [0.0, 0.0] };
    Mesh {
        positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
        attributes: vec![attribute; 3],
        indices: vec![0, 1, 2],
    }
}

fn small_texture() -> Texture {
    Texture {
        format: TextureFormat::Bc5,
        levels: vec![
            TextureLevel { width: 8, height: 8, blocks: vec![0; 64] },
            TextureLevel { width: 4, height: 4, blocks: vec![0; 16] },
            TextureLevel { width: 2, height: 2, blocks: vec![0; 16] },
            TextureLevel { width: 1, height: 1, blocks: vec![0; 16] },
        ],
    }
}

fn material(normal_texture: Option<TextureId>) -> Material {
    Material {
        base_color: Vec3::splat(0.5),
        metallic: 0.0,
        roughness: 0.5,
        normal_scale: 1.0,
        occlusion_strength: 1.0,
        base_color_texture: None,
        normal_texture,
        roughness_metallic_texture: None,
        occlusion_texture: None,
    }
}

fn bc4_texture() -> Texture {
    Texture {
        format: TextureFormat::Bc4,
        levels: vec![
            TextureLevel { width: 8, height: 8, blocks: vec![0; 32] },
            TextureLevel { width: 4, height: 4, blocks: vec![0; 8] },
            TextureLevel { width: 2, height: 2, blocks: vec![0; 8] },
            TextureLevel { width: 1, height: 1, blocks: vec![0; 8] },
        ],
    }
}

fn base() -> SceneChanges {
    SceneChanges {
        meshes: vec![(MeshId(0), triangle())],
        textures: vec![(TextureId(0), small_texture())],
        materials: vec![(MaterialId(0), material(Some(TextureId(0))))],
        objects: vec![SceneObject {
            transform: Affine3A::IDENTITY,
            mesh: MeshId(0),
            material: MaterialId(0),
            ground: true,
            mobility: Mobility::Static,
        }],
    }
}

fn addition() -> SceneChanges {
    SceneChanges {
        meshes: vec![(MeshId(1), triangle())],
        textures: vec![(TextureId(1), small_texture())],
        materials: vec![(MaterialId(1), material(Some(TextureId(1))))],
        objects: vec![SceneObject {
            transform: Affine3A::IDENTITY,
            mesh: MeshId(1),
            material: MaterialId(1),
            ground: false,
            mobility: Mobility::Static,
        }],
    }
}

#[test]
fn invalid_changes_are_rejected() {
    let cases: [Case; 25] = [
        (
            |changes| changes.meshes[0].1.indices.push(0),
            |error| matches!(error, SceneError::Triangles { .. }),
        ),
        (
            |changes| {
                changes.meshes[0]
                    .1
                    .attributes
                    .push(VertexAttributes { frame: 0x001ffbff, uv: [0.0, 0.0] });
            },
            |error| matches!(error, SceneError::AttributeCount { .. }),
        ),
        (
            |changes| changes.meshes[0].1.indices[2] = 3,
            |error| matches!(error, SceneError::IndexOutOfRange { .. }),
        ),
        (
            |changes| changes.meshes[0].1.positions[0] = [f32::NAN, 0.0, 0.0],
            |error| matches!(error, SceneError::NonFinite { .. }),
        ),
        (
            |changes| changes.meshes[0].1.attributes[0].uv[1] = f32::INFINITY,
            |error| matches!(error, SceneError::NonFinite { .. }),
        ),
        (
            |changes| changes.meshes[0].1.attributes[0].frame = 2047,
            |error| matches!(error, SceneError::Frame { .. }),
        ),
        (
            |changes| changes.materials[0].1.roughness = 0.0,
            |error| matches!(error, SceneError::Material { .. }),
        ),
        (
            |changes| changes.materials[0].1.normal_scale = f32::NAN,
            |error| matches!(error, SceneError::Material { .. }),
        ),
        (
            |changes| changes.materials[0].1.occlusion_strength = -0.1,
            |error| matches!(error, SceneError::Material { .. }),
        ),
        (
            |changes| changes.materials[0].1.occlusion_strength = f32::NAN,
            |error| matches!(error, SceneError::Material { .. }),
        ),
        (
            |changes| changes.materials[0].1.occlusion_texture = Some(TextureId(1)),
            |error| matches!(error, SceneError::MaterialTexture { .. }),
        ),
        (
            |changes| changes.objects[0].transform = Affine3A::from_scale(Vec3::new(1.0, 0.0, 1.0)),
            |error| matches!(error, SceneError::Transform { .. }),
        ),
        (
            |changes| {
                changes.textures[0].1.levels[0].blocks.pop();
            },
            |error| matches!(error, SceneError::Texture { .. }),
        ),
        (
            |changes| changes.textures[0].1.levels[0].width = 6,
            |error| matches!(error, SceneError::Texture { .. }),
        ),
        (
            |changes| changes.textures[0].1.levels[1].width = 8,
            |error| matches!(error, SceneError::Texture { .. }),
        ),
        (
            |changes| {
                changes.textures[0].1.levels.push(TextureLevel {
                    width: 1,
                    height: 1,
                    blocks: vec![0; 16],
                });
            },
            |error| matches!(error, SceneError::Texture { .. }),
        ),
        (
            |changes| changes.textures[0].1.levels.clear(),
            |error| matches!(error, SceneError::Texture { .. }),
        ),
        (
            |changes| changes.textures[0].1.format = TextureFormat::Bc7Srgb,
            |error| matches!(error, SceneError::MaterialTexture { .. }),
        ),
        (
            |changes| changes.meshes[0].0 = MeshId(0),
            |error| matches!(error, SceneError::DuplicateMesh { .. }),
        ),
        (
            |changes| changes.meshes.push((MeshId(1), triangle())),
            |error| matches!(error, SceneError::DuplicateMesh { .. }),
        ),
        (
            |changes| changes.textures[0].0 = TextureId(0),
            |error| matches!(error, SceneError::DuplicateTexture { .. }),
        ),
        (
            |changes| changes.materials.push((MaterialId(1), material(None))),
            |error| matches!(error, SceneError::DuplicateMaterial { .. }),
        ),
        (
            |changes| changes.objects[0].mesh = MeshId(9),
            |error| matches!(error, SceneError::MissingReference { .. }),
        ),
        (
            |changes| changes.objects[0].material = MaterialId(9),
            |error| matches!(error, SceneError::MissingReference { .. }),
        ),
        (
            |changes| changes.materials[0].1.normal_texture = Some(TextureId(9)),
            |error| matches!(error, SceneError::MaterialTexture { .. }),
        ),
    ];
    let limits = wgpu::Limits::default();
    let mut index = SceneIndex::default();
    let first = base();
    assert!(index.check(&first, &limits).is_ok());
    index.commit(&first);
    assert!(index.check(&addition(), &limits).is_ok());
    for (case_index, (change, expected)) in cases.into_iter().enumerate() {
        let mut changes = addition();
        change(&mut changes);
        let error = index.check(&changes, &limits).expect_err("an invalid update was accepted");
        assert!(expected(&error), "case {case_index} returned {error:?}");
    }
}

#[test]
fn later_changes_use_earlier_ones() {
    let limits = wgpu::Limits::default();
    let mut index = SceneIndex::default();
    let first = base();
    assert!(index.check(&first, &limits).is_ok());
    index.commit(&first);

    let replacement = material(None);
    let follow_up = SceneChanges {
        meshes: Vec::new(),
        textures: Vec::new(),
        materials: vec![(MaterialId(0), replacement)],
        objects: vec![SceneObject {
            transform: Affine3A::IDENTITY,
            mesh: MeshId(0),
            material: MaterialId(0),
            ground: false,
            mobility: Mobility::Static,
        }],
    };
    assert!(index.check(&follow_up, &limits).is_ok());
    let committed = index.commit(&follow_up);
    assert_eq!(committed.materials, vec![(0, replacement)]);
    assert_eq!(committed.objects, vec![(0, 0)]);
}

#[test]
fn too_many_textures_are_rejected() {
    let limits = wgpu::Limits::default();
    let mut index = SceneIndex::default();
    let max_textures = u32::try_from(Texture::MAX_PER_SCENE).unwrap();
    let full = SceneChanges {
        textures: (0..max_textures).map(|id| (TextureId(id), small_texture())).collect(),
        ..SceneChanges::default()
    };
    assert!(index.check(&full, &limits).is_ok());
    index.commit(&full);

    let overflow = SceneChanges {
        textures: vec![(TextureId(max_textures), small_texture())],
        ..SceneChanges::default()
    };
    let error = index.check(&overflow, &limits).expect_err("too many textures were accepted");
    assert!(matches!(error, SceneError::TooManyTextures { .. }), "returned {error:?}");
}

#[test]
fn bc4_occlusion_texture_and_gpu_material_layout_are_valid() {
    assert_eq!(size_of::<GpuMaterial>(), 48);

    let limits = wgpu::Limits::default();
    let index = SceneIndex::default();
    let changes = SceneChanges {
        meshes: vec![(MeshId(0), triangle())],
        textures: vec![(TextureId(0), bc4_texture())],
        materials: vec![(
            MaterialId(0),
            Material {
                occlusion_strength: 0.65,
                occlusion_texture: Some(TextureId(0)),
                ..material(None)
            },
        )],
        objects: vec![SceneObject {
            transform: Affine3A::IDENTITY,
            mesh: MeshId(0),
            material: MaterialId(0),
            ground: false,
            mobility: Mobility::Static,
        }],
    };
    assert!(index.check(&changes, &limits).is_ok());
}
