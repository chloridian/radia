use std::{
    f32::consts::FRAC_PI_8,
    fs,
    path::{Path, PathBuf},
};

use glam::{Mat4, Quat, Vec3};
use serde_json::{Value, json};

use super::{
    AccessorProblem, Attribute, BufferProblem, CameraProblem, GltfError, Limit, MAX_DEPTH,
    MAX_JSON_BYTES, MaterialProblem, NodeProblem, PrimitiveProblem, SceneProblem, read::GltfFile,
    read_gltf,
};
use crate::{
    material::{AlphaMode, Image, ImageProblem, MIN_ROUGHNESS, Material},
    model::{MAX_INDICES, MAX_VERTICES, Mesh, Model, Primitive},
    paths::PathRule,
    test_dir::TempDir,
};

type Mutation = fn(&mut Value, &mut Vec<u8>);
type ErrorCheck = fn(&GltfError) -> bool;

const POSITIONS: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
const NORMALS: [[f32; 3]; 3] = [[0.0, 0.0, 1.0]; 3];
const TANGENTS: [[f32; 4]; 3] = [[1.0, 0.0, 0.0, 1.0]; 3];
const UVS: [[f32; 2]; 3] = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
const INDICES: [u16; 3] = [0, 1, 2];
const TANGENT_OFFSET: usize = 72;
const INDEX_OFFSET: usize = 144;
const BIN_LENGTH: usize = 152;
const PARENT_TRANSLATION: [f32; 3] = [1.0, 2.0, 3.0];
const CHILD_ROTATION: [f32; 4] = [0.0, 0.707_106_77, 0.0, 0.707_106_77];
const CHILD_SCALE: [f32; 3] = [2.0, 2.0, 2.0];
const CAMERA_TRANSLATION: [f32; 3] = [0.0, 1.0, 5.0];
const CAMERA_ROTATION: [f32; 4] = [-0.258_819_04, 0.0, 0.0, 0.965_925_8];
const CAMERA_SCALE: [f32; 3] = [3.0, 3.0, 3.0];
const YFOV: f32 = 0.8;

fn base_document() -> Value {
    json!({
        "asset": { "version": "2.0" },
        "scene": 0,
        "scenes": [{ "nodes": [0, 2] }],
        "nodes": [
            { "name": "parent", "translation": PARENT_TRANSLATION, "children": [1] },
            { "name": "child", "rotation": CHILD_ROTATION, "scale": CHILD_SCALE, "mesh": 0 },
            {
                "name": "eye",
                "translation": CAMERA_TRANSLATION,
                "rotation": CAMERA_ROTATION,
                "scale": CAMERA_SCALE,
                "camera": 0
            }
        ],
        "meshes": [{
            "name": "triangle",
            "primitives": [{
                "attributes": { "POSITION": 0, "NORMAL": 1, "TANGENT": 2, "TEXCOORD_0": 3 },
                "indices": 4,
                "material": 0
            }]
        }],
        "materials": [{}],
        "cameras": [{ "type": "perspective", "perspective": { "yfov": YFOV, "znear": 0.1 } }],
        "accessors": [
            { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3" },
            { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC4" },
            { "bufferView": 3, "componentType": 5126, "count": 3, "type": "VEC2" },
            { "bufferView": 4, "componentType": 5123, "count": 3, "type": "SCALAR" }
        ],
        "bufferViews": [
            { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
            { "buffer": 0, "byteOffset": 36, "byteLength": 36 },
            { "buffer": 0, "byteOffset": TANGENT_OFFSET, "byteLength": 48 },
            { "buffer": 0, "byteOffset": 120, "byteLength": 24 },
            { "buffer": 0, "byteOffset": INDEX_OFFSET, "byteLength": 6 }
        ],
        "buffers": [{ "uri": "model.bin", "byteLength": BIN_LENGTH }]
    })
}

fn base_bin() -> Vec<u8> {
    let floats = POSITIONS
        .iter()
        .flatten()
        .chain(NORMALS.iter().flatten())
        .chain(TANGENTS.iter().flatten())
        .chain(UVS.iter().flatten());
    let mut bin: Vec<u8> = floats.flat_map(|value| value.to_le_bytes()).collect();
    bin.extend(INDICES.iter().flat_map(|index| index.to_le_bytes()));
    bin.resize(BIN_LENGTH, 0);
    bin
}

fn write_model(dir: &Path, json: &Value, bin: &[u8]) -> PathBuf {
    fs::create_dir_all(dir).expect("creating the model folder failed");
    fs::write(dir.join("model.bin"), bin).expect("writing the buffer failed");
    let path = dir.join("model.gltf");
    fs::write(&path, serde_json::to_vec(json).expect("encoding the glTF failed"))
        .expect("writing the glTF failed");
    path
}

fn canonical(dir: &Path) -> PathBuf {
    fs::canonicalize(dir).expect("canonicalizing failed")
}

fn read_mutated(dir: &Path, mutate: Mutation) -> Result<Model, GltfError> {
    let mut json = base_document();
    let mut bin = base_bin();
    mutate(&mut json, &mut bin);
    let path = write_model(dir, &json, &bin);
    read_gltf(&path, &canonical(dir))
}

fn put_f32(bin: &mut [u8], offset: usize, value: f32) {
    bin[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn remove(object: &mut Value, key: &str) {
    object.as_object_mut().expect("expected a JSON object").remove(key);
}

fn push(array: &mut Value, item: Value) {
    array.as_array_mut().expect("expected a JSON array").push(item);
}

fn chain(length: usize) -> Value {
    let nodes: Vec<Value> = (1..=length)
        .map(|next| if next < length { json!({ "children": [next] }) } else { json!({}) })
        .collect();
    Value::Array(nodes)
}

#[test]
fn read_gltf_reads_model() {
    let dir = TempDir::new();
    let path = write_model(&dir.0, &base_document(), &base_bin());
    let model = read_gltf(&path, &canonical(&dir.0)).expect("reading the model failed");
    let expected_mesh = Mesh {
        name: Some("triangle".to_owned()),
        primitives: vec![Primitive {
            positions: POSITIONS.to_vec(),
            normals: NORMALS.to_vec(),
            tangents: TANGENTS.to_vec(),
            uvs: UVS.to_vec(),
            indices: vec![0, 1, 2],
            material: Some(0),
        }],
        min: [0.0, 0.0, 0.0],
        max: [1.0, 1.0, 0.0],
    };
    assert_eq!(model.path, canonical(&path));
    assert_eq!(model.meshes, vec![expected_mesh]);
    assert_eq!(model.materials.len(), 1);
    let [instance] = model.instances.as_slice() else {
        panic!("expected one instance, got {:?}", model.instances);
    };
    let world = Mat4::from_translation(Vec3::from_array(PARENT_TRANSLATION))
        * Mat4::from_quat(Quat::from_array(CHILD_ROTATION).normalize())
        * Mat4::from_scale(Vec3::from_array(CHILD_SCALE));
    assert_eq!((instance.mesh, instance.node, instance.name.as_deref()), (0, 1, Some("child")));
    assert!(instance.world.abs_diff_eq(world, 1e-6), "{:?}", instance.world);
    assert!(!instance.mirrored);
    let [camera] = model.cameras.as_slice() else {
        panic!("expected one camera, got {:?}", model.cameras);
    };
    let rigid = Mat4::from_rotation_translation(
        Quat::from_array(CAMERA_ROTATION).normalize(),
        Vec3::from_array(CAMERA_TRANSLATION),
    );
    assert_eq!((camera.node, camera.name.as_str(), camera.yfov), (2, "eye", YFOV));
    assert!(camera.world.abs_diff_eq(rigid, 1e-6), "{:?}", camera.world);
}

#[test]
fn read_gltf_rejects_invalid_files() {
    let cases: [(Mutation, ErrorCheck); 41] = [
        (
            |doc, _| (0..4).for_each(|index| doc["accessors"][index]["count"] = json!(4)),
            |e| {
                matches!(
                    e,
                    GltfError::Accessor { index: 0, problem: AccessorProblem::OutsideView, .. }
                )
            },
        ),
        (
            |doc, _| doc["bufferViews"][4]["byteLength"] = json!(16),
            |e| {
                matches!(
                    e,
                    GltfError::Accessor {
                        index: 4,
                        problem: AccessorProblem::ViewOutsideBuffer,
                        ..
                    }
                )
            },
        ),
        (
            |_, bin| bin.truncate(100),
            |e| matches!(e, GltfError::Buffer { index: 0, problem: BufferProblem::Short, .. }),
        ),
        (
            |doc, _| doc["accessors"][0]["byteOffset"] = json!(usize::MAX - 2),
            |e| {
                matches!(
                    e,
                    GltfError::Accessor {
                        index: 0,
                        problem: AccessorProblem::OutsideView | AccessorProblem::Misaligned,
                        ..
                    }
                )
            },
        ),
        (
            |doc, _| doc["bufferViews"][0]["byteOffset"] = json!(usize::MAX),
            |e| {
                matches!(
                    e,
                    GltfError::Accessor {
                        index: 0,
                        problem: AccessorProblem::ViewOutsideBuffer,
                        ..
                    }
                )
            },
        ),
        (
            |doc, _| doc["bufferViews"][0]["byteStride"] = json!(256),
            |e| {
                matches!(
                    e,
                    GltfError::Accessor { index: 0, problem: AccessorProblem::BadStride, .. }
                )
            },
        ),
        (
            |doc, _| doc["bufferViews"][0]["byteStride"] = json!(6),
            |e| {
                matches!(
                    e,
                    GltfError::Accessor { index: 0, problem: AccessorProblem::BadStride, .. }
                )
            },
        ),
        (
            |doc, _| doc["accessors"][0]["count"] = json!(0),
            |e| matches!(e, GltfError::Accessor { index: 0, problem: AccessorProblem::Empty, .. }),
        ),
        (
            |doc, _| doc["accessors"][1]["count"] = json!(2),
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::CountMismatch, .. }),
        ),
        (
            |doc, _| remove(&mut doc["meshes"][0]["primitives"][0]["attributes"], "NORMAL"),
            |e| {
                matches!(
                    e,
                    GltfError::Primitive {
                        problem: PrimitiveProblem::MissingAttribute(Attribute::Normal),
                        ..
                    }
                )
            },
        ),
        (
            |doc, _| {
                doc["accessors"][3]["componentType"] = json!(5123);
                doc["accessors"][3]["normalized"] = json!(true);
            },
            |e| {
                matches!(
                    e,
                    GltfError::Accessor {
                        index: 3,
                        problem: AccessorProblem::WrongType | AccessorProblem::Normalized,
                        ..
                    }
                )
            },
        ),
        (
            |doc, _| doc["accessors"][0]["sparse"] = json!({ "count": 1 }),
            |e| matches!(e, GltfError::Accessor { index: 0, problem: AccessorProblem::Sparse, .. }),
        ),
        (
            |doc, _| doc["meshes"][0]["primitives"][0]["mode"] = json!(1),
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::NotTriangles, .. }),
        ),
        (
            |doc, _| remove(&mut doc["meshes"][0]["primitives"][0], "indices"),
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::NoIndices, .. }),
        ),
        (
            |doc, _| doc["accessors"][4]["count"] = json!(2),
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::IndexCount, .. }),
        ),
        (
            |_, bin| bin[INDEX_OFFSET + 4..INDEX_OFFSET + 6].copy_from_slice(&3_u16.to_le_bytes()),
            |e| {
                matches!(e, GltfError::Primitive { problem: PrimitiveProblem::IndexOutOfRange, .. })
            },
        ),
        (
            |doc, _| doc["bufferViews"][4]["byteStride"] = json!(4),
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::StridedIndices, .. }),
        ),
        (
            |doc, _| doc["meshes"][0]["primitives"][0]["material"] = json!(5),
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::BadMaterial, .. }),
        ),
        (
            |_, bin| put_f32(bin, TANGENT_OFFSET + 12, 0.5),
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::TangentSign, .. }),
        ),
        (
            |_, bin| put_f32(bin, 0, f32::NAN),
            |e| {
                matches!(
                    e,
                    GltfError::Accessor { index: 0, problem: AccessorProblem::NotFinite, .. }
                )
            },
        ),
        (
            |doc, bin| {
                doc["accessors"][4]["componentType"] = json!(5121);
                bin[INDEX_OFFSET..INDEX_OFFSET + 3].copy_from_slice(&[0, 1, 255]);
            },
            |e| matches!(e, GltfError::Primitive { problem: PrimitiveProblem::RestartIndex, .. }),
        ),
        (
            |doc, _| {
                doc["nodes"][0]["translation"] = json!([10_000.0, 0.0, 0.0]);
                remove(&mut doc["nodes"][1], "rotation");
            },
            |e| matches!(e, GltfError::Node { index: 1, problem: NodeProblem::TooFar, .. }),
        ),
        (
            |doc, _| doc["nodes"][2]["children"] = json!([1]),
            |e| matches!(e, GltfError::Node { index: 1, problem: NodeProblem::TwoParents, .. }),
        ),
        (
            |doc, _| doc["scenes"][0]["nodes"] = json!([0, 1, 2]),
            |e| matches!(e, GltfError::Scene { problem: SceneProblem::RootHasParent, .. }),
        ),
        (
            |doc, _| doc["scenes"][0]["nodes"] = json!([0, 0, 2]),
            |e| matches!(e, GltfError::Scene { problem: SceneProblem::DuplicateRoot, .. }),
        ),
        (
            |doc, _| doc["nodes"][0]["matrix"] = json!(Mat4::IDENTITY.to_cols_array()),
            |e| matches!(e, GltfError::Node { index: 0, problem: NodeProblem::MatrixAndTrs, .. }),
        ),
        (
            |doc, _| {
                let mut matrix = Mat4::IDENTITY.to_cols_array();
                matrix[3] = 1.0;
                remove(&mut doc["nodes"][0], "translation");
                doc["nodes"][0]["matrix"] = json!(matrix);
            },
            |e| matches!(e, GltfError::Node { index: 0, problem: NodeProblem::BadMatrix, .. }),
        ),
        (
            |doc, _| doc["nodes"][1]["scale"] = json!([1.0, 0.0, 1.0]),
            |e| matches!(e, GltfError::Node { index: 1, problem: NodeProblem::ZeroScale, .. }),
        ),
        (
            |doc, _| {
                doc["nodes"][0]["scale"] = json!([1.0, 3.0, 1.0]);
                doc["nodes"][1]["rotation"] = json!([0.0, 0.0, FRAC_PI_8.sin(), FRAC_PI_8.cos()]);
            },
            |e| matches!(e, GltfError::Node { index: 1, problem: NodeProblem::Shear, .. }),
        ),
        (
            |doc, _| doc["cameras"][0]["perspective"]["yfov"] = json!(0.0),
            |e| matches!(e, GltfError::Camera { index: 0, problem: CameraProblem::BadFov, .. }),
        ),
        (
            |doc, _| doc["extensionsRequired"] = json!(["KHR_draco_mesh_compression"]),
            |e| matches!(e, GltfError::RequiredExtension { name, .. } if name == "KHR_draco_mesh_compression"),
        ),
        (
            |doc, _| doc["asset"]["version"] = json!("1.0"),
            |e| matches!(e, GltfError::UnsupportedVersion { version, .. } if version == "1.0"),
        ),
        (
            |doc, _| {
                doc["materials"][0]["pbrMetallicRoughness"] =
                    json!({ "baseColorTexture": { "index": 9 } });
            },
            |e| {
                matches!(
                    e,
                    GltfError::Material { index: 0, problem: MaterialProblem::BadTexture, .. }
                )
            },
        ),
        (
            |doc, _| {
                doc["textures"] = json!([{ "source": 4 }]);
                doc["materials"][0]["pbrMetallicRoughness"] =
                    json!({ "baseColorTexture": { "index": 0 } });
            },
            |e| {
                matches!(
                    e,
                    GltfError::Material { index: 0, problem: MaterialProblem::BadTexture, .. }
                )
            },
        ),
        (
            |doc, _| {
                doc["images"] = json!([{ "uri": "a.png" }]);
                doc["textures"] = json!([{ "source": 0 }]);
                doc["materials"][0]["normalTexture"] = json!({ "index": 0, "texCoord": 1 });
            },
            |e| {
                matches!(
                    e,
                    GltfError::Material { index: 0, problem: MaterialProblem::TexCoord, .. }
                )
            },
        ),
        (
            |doc, _| {
                doc["materials"][0]["pbrMetallicRoughness"] =
                    json!({ "baseColorFactor": [1.5, 1.0, 1.0, 1.0] });
            },
            |e| matches!(e, GltfError::Material { index: 0, problem: MaterialProblem::Factor, .. }),
        ),
        (
            |doc, _| doc["materials"][0]["alphaCutoff"] = json!(-0.1),
            |e| matches!(e, GltfError::Material { index: 0, problem: MaterialProblem::Factor, .. }),
        ),
        (
            |doc, _| doc["materials"][0]["alphaMode"] = json!("GLASS"),
            |e| {
                matches!(
                    e,
                    GltfError::Material { index: 0, problem: MaterialProblem::AlphaMode, .. }
                )
            },
        ),
        (
            |doc, _| {
                doc["buffers"][0]["uri"] = json!("data:application/octet-stream;base64,AAAA");
            },
            |e| matches!(e, GltfError::Buffer { problem: BufferProblem::Uri(PathRule::Url), .. }),
        ),
        (
            |doc, _| doc["buffers"][0]["uri"] = json!("../model.bin"),
            |e| {
                matches!(e, GltfError::Buffer { problem: BufferProblem::Uri(PathRule::Parent), .. })
            },
        ),
        (
            |doc, _| doc["buffers"][0]["uri"] = json!("a%2"),
            |e| matches!(e, GltfError::Buffer { problem: BufferProblem::BadPercentEncoding, .. }),
        ),
    ];
    let dir = TempDir::new();
    for (index, (mutate, expected)) in cases.into_iter().enumerate() {
        let error = read_mutated(&dir.0.join(format!("case{index}")), mutate)
            .expect_err("an invalid model was accepted");
        assert!(expected(&error), "case {index}: {error:?}");
    }
}

#[test]
fn read_gltf_rejects_nesting_past_limit() {
    let dir = TempDir::new();
    let mut json = base_document();
    json["scenes"] = json!([{ "nodes": [0] }]);
    json["nodes"] = chain(MAX_DEPTH);
    let path = write_model(&dir.0.join("deepest"), &json, &base_bin());
    let folder = canonical(&dir.0);
    read_gltf(&path, &folder).expect("a chain at the depth limit was rejected");
    json["nodes"] = chain(MAX_DEPTH + 1);
    let path = write_model(&dir.0.join("too_deep"), &json, &base_bin());
    let error = read_gltf(&path, &folder).expect_err("a chain past the depth limit was accepted");
    assert!(matches!(error, GltfError::Limit { limit: Limit::Depth, .. }), "{error:?}");
}

#[test]
fn read_gltf_rejects_counts_past_limits() {
    let cases: [(Mutation, Limit); 2] = [
        (
            |doc, _| {
                (0..4).for_each(|index| doc["accessors"][index]["count"] = json!(MAX_VERTICES + 1));
            },
            Limit::Vertices,
        ),
        (|doc, _| doc["accessors"][4]["count"] = json!(MAX_INDICES + 3), Limit::Indices),
    ];
    let dir = TempDir::new();
    for (index, (mutate, limit)) in cases.into_iter().enumerate() {
        let mut json = base_document();
        let mut bin = base_bin();
        mutate(&mut json, &mut bin);
        json["buffers"][0]["uri"] = json!("missing.bin");
        let case = dir.0.join(format!("case{index}"));
        let path = write_model(&case, &json, &bin);
        let error = read_gltf(&path, &canonical(&case)).expect_err("an over-limit model loaded");
        assert!(
            matches!(error, GltfError::Limit { limit: found, .. } if found == limit),
            "case {index}: {error:?}"
        );
    }
}

#[test]
fn read_gltf_rejects_large_json() {
    let dir = TempDir::new();
    let folder = canonical(&dir.0);
    let large = dir.0.join("large.gltf");
    fs::write(&large, vec![b' '; (MAX_JSON_BYTES + 1) as usize]).expect("writing failed");
    assert!(matches!(read_gltf(&large, &folder), Err(GltfError::TooLarge { .. })));
    let glb = dir.0.join("binary.gltf");
    fs::write(&glb, b"glTF\x02\0\0\0").expect("writing failed");
    assert!(matches!(read_gltf(&glb, &folder), Err(GltfError::Glb { .. })));
}

#[test]
fn read_gltf_rejects_file_outside_folder() {
    let dir = TempDir::new();
    let path = write_model(&dir.0.join("model"), &base_document(), &base_bin());
    let other = dir.0.join("other");
    fs::create_dir_all(&other).expect("creating the folder failed");
    let error = read_gltf(&path, &canonical(&other)).expect_err("a model outside was accepted");
    assert!(matches!(error, GltfError::OutsideFolder { .. }), "{error:?}");
}

#[test]
fn read_gltf_marks_mirrored_instance() {
    let dir = TempDir::new();
    let model = read_mutated(&dir.0, |doc, _| doc["nodes"][1]["scale"] = json!([-1.0, 1.0, 1.0]))
        .expect("reading the model failed");
    assert!(model.instances.iter().all(|instance| instance.mirrored), "{:?}", model.instances);
}

#[test]
fn read_gltf_ignores_unused_attributes_and_extensions() {
    let dir = TempDir::new();
    let model = read_mutated(&dir.0, |doc, _| {
        let attributes = &mut doc["meshes"][0]["primitives"][0]["attributes"];
        attributes["COLOR_0"] = json!(1);
        attributes["TEXCOORD_1"] = json!(3);
        doc["extensionsUsed"] = json!(["KHR_lights_punctual"]);
        doc["extras"] = json!({ "author": "test" });
        push(
            &mut doc["cameras"],
            json!({
                "type": "orthographic",
                "orthographic": { "xmag": 1.0, "ymag": 1.0, "zfar": 10.0, "znear": 0.1 }
            }),
        );
        push(&mut doc["nodes"], json!({ "camera": 1 }));
        doc["scenes"][0]["nodes"] = json!([0, 2, 3]);
    })
    .expect("reading the model failed");
    assert_eq!(model.instances.len(), 1);
    assert_eq!(model.cameras.iter().map(|camera| camera.node).collect::<Vec<_>>(), vec![2]);
}

#[test]
fn read_gltf_reads_percent_encoded_uri() {
    let dir = TempDir::new();
    let mut json = base_document();
    json["buffers"][0]["uri"] = json!("a%20b.bin");
    let path = write_model(&dir.0, &json, &base_bin());
    fs::rename(dir.0.join("model.bin"), dir.0.join("a b.bin")).expect("renaming failed");
    let model = read_gltf(&path, &canonical(&dir.0)).expect("reading the model failed");
    assert_eq!(model.meshes.len(), 1);
}

#[test]
fn read_gltf_reads_materials() {
    let dir = TempDir::new();
    fs::write(dir.0.join("a.png"), []).expect("writing a.png failed");
    fs::write(dir.0.join("photo.jpg"), []).expect("writing photo.jpg failed");
    let mut doc = base_document();
    doc["images"] = json!([
        { "uri": "a.png" },
        { "uri": "missing.png" },
        { "uri": "photo.jpg" },
        { "uri": "data:image/png;base64,AAAA" },
        { "bufferView": 0, "mimeType": "image/png" },
    ]);
    doc["textures"] = json!([
        { "source": 0 },
        { "source": 1 },
        { "source": 2 },
        { "source": 3 },
        { "source": 4 },
    ]);
    doc["materials"] = json!([
        {
            "name": "full",
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.8, 0.6, 0.4, 0.9],
                "metallicFactor": 0.25,
                "roughnessFactor": 0.0,
                "baseColorTexture": { "index": 0 },
                "metallicRoughnessTexture": { "index": 0 },
            },
            "normalTexture": { "index": 0, "scale": 0.5 },
            "emissiveFactor": [0.1, 0.2, 1.0000001],
            "alphaMode": "MASK",
            "alphaCutoff": 0.3,
            "doubleSided": true,
        },
        {},
    ]);
    let path = write_model(&dir.0, &doc, &base_bin());
    let model = read_gltf(&path, &canonical(&dir.0)).expect("reading the model failed");
    assert_eq!(
        model.images,
        vec![
            Image::File(canonical(&dir.0.join("a.png"))),
            Image::Unusable { problem: ImageProblem::Missing },
            Image::Unusable { problem: ImageProblem::NotPng },
            Image::Unusable { problem: ImageProblem::Uri(PathRule::Url) },
            Image::Unusable { problem: ImageProblem::Embedded },
        ]
    );
    assert_eq!(
        model.materials,
        vec![
            Material {
                name: Some("full".to_owned()),
                base_color_factor: [0.8, 0.6, 0.4, 0.9],
                metallic_factor: 0.25,
                roughness_factor: MIN_ROUGHNESS,
                emissive_factor: [0.1, 0.2, 1.0],
                normal_scale: 0.5,
                alpha_mode: AlphaMode::Mask { cutoff: 0.3 },
                double_sided: true,
                base_color: Some(0),
                normal: Some(0),
                metallic_roughness: Some(0),
            },
            Material {
                name: None,
                base_color_factor: [1.0, 1.0, 1.0, 1.0],
                metallic_factor: 1.0,
                roughness_factor: 1.0,
                emissive_factor: [0.0, 0.0, 0.0],
                normal_scale: 1.0,
                alpha_mode: AlphaMode::Opaque,
                double_sided: false,
                base_color: None,
                normal: None,
                metallic_roughness: None,
            },
        ]
    );
}

#[test]
fn gltf_file_open_skips_buffer_reads() {
    let dir = TempDir::new();
    let mut bin = base_bin();
    bin.truncate(10);
    let path = write_model(&dir.0, &base_document(), &bin);
    let file = GltfFile::open(&path, &canonical(&dir.0)).expect("opening the model failed");
    assert!(matches!(
        file.read_model(),
        Err(GltfError::Buffer { problem: BufferProblem::Short, .. })
    ));
}
