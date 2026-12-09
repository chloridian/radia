use std::{f32::consts::PI, path::Path};

use glam::{Mat4, Quat, Vec3, Vec4};

use super::{
    CameraProblem, GltfError, Limit, MAX_DEPTH, MAX_DISTANCE, NodeProblem, SceneProblem,
    document::{Document, Node},
};
use crate::model::{Camera, Instance, Mesh};

const MIN_LENGTH: f32 = 1e-6;
const MAX_SHEAR: f32 = 1e-4;
const DEFAULT_ROTATION: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub(super) struct Placed {
    pub(super) instances: Vec<Instance>,
    pub(super) cameras: Vec<Camera>,
}

pub(super) fn place(
    path: &Path,
    document: &Document,
    meshes: &[Mesh],
) -> Result<Placed, GltfError> {
    let node_error = |index, problem| GltfError::Node { path: path.to_owned(), index, problem };
    let parents = parents(path, document)?;
    let roots = roots(path, document, &parents)?;
    let mut placed = Placed { instances: Vec::new(), cameras: Vec::new() };
    let mut stack: Vec<(usize, Mat4, usize)> =
        roots.iter().rev().map(|&root| (root, Mat4::IDENTITY, 1)).collect();
    while let Some((index, parent_world, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(GltfError::Limit { path: path.to_owned(), limit: Limit::Depth });
        }
        let problem = |problem| node_error(index, problem);
        let node = document.nodes.get(index).ok_or_else(|| problem(NodeProblem::OutOfRange))?;
        let world = parent_world * local_matrix(node).map_err(problem)?;
        check_world(&world).map_err(problem)?;
        if let Some(mesh) = node.mesh {
            let bounds = meshes.get(mesh).ok_or_else(|| problem(NodeProblem::BadMesh))?;
            if reaches_too_far(&world, bounds) {
                return Err(problem(NodeProblem::TooFar));
            }
            let mirrored = world.determinant() < 0.0;
            placed.instances.push(Instance {
                mesh,
                node: index,
                name: node.name.clone(),
                world,
                mirrored,
            });
        }
        if let Some(camera) = node.camera {
            place_camera(path, document, index, node, camera, &world, &mut placed.cameras)?;
        }
        stack.extend(node.children.iter().rev().map(|&child| (child, world, depth + 1)));
    }
    Ok(placed)
}

fn parents(path: &Path, document: &Document) -> Result<Vec<Option<usize>>, GltfError> {
    let node_error = |index, problem| GltfError::Node { path: path.to_owned(), index, problem };
    let mut parents = vec![None; document.nodes.len()];
    for (index, node) in document.nodes.iter().enumerate() {
        for &child in &node.children {
            let parent =
                parents.get_mut(child).ok_or_else(|| node_error(index, NodeProblem::OutOfRange))?;
            if parent.is_some() {
                return Err(node_error(child, NodeProblem::TwoParents));
            }
            *parent = Some(index);
        }
        if node.mesh.is_some_and(|mesh| mesh >= document.meshes.len()) {
            return Err(node_error(index, NodeProblem::BadMesh));
        }
        if node.camera.is_some_and(|camera| camera >= document.cameras.len()) {
            return Err(node_error(index, NodeProblem::BadCamera));
        }
    }
    Ok(parents)
}

fn roots(
    path: &Path,
    document: &Document,
    parents: &[Option<usize>],
) -> Result<Vec<usize>, GltfError> {
    let scene_error = |problem| GltfError::Scene { path: path.to_owned(), problem };
    let roots = match (document.scene, document.scenes.first()) {
        (Some(scene), _) => document
            .scenes
            .get(scene)
            .ok_or_else(|| scene_error(SceneProblem::OutOfRange))?
            .nodes
            .clone(),
        (None, Some(scene)) => scene.nodes.clone(),
        (None, None) => parents
            .iter()
            .enumerate()
            .filter(|(_, parent)| parent.is_none())
            .map(|(index, _)| index)
            .collect(),
    };
    let mut seen = vec![false; parents.len()];
    for &root in &roots {
        let out_of_range = || GltfError::Node {
            path: path.to_owned(),
            index: root,
            problem: NodeProblem::OutOfRange,
        };
        let parent = parents.get(root).ok_or_else(out_of_range)?;
        if parent.is_some() {
            return Err(scene_error(SceneProblem::RootHasParent));
        }
        let seen = seen.get_mut(root).ok_or_else(out_of_range)?;
        if *seen {
            return Err(scene_error(SceneProblem::DuplicateRoot));
        }
        *seen = true;
    }
    Ok(roots)
}

fn local_matrix(node: &Node) -> Result<Mat4, NodeProblem> {
    if let Some(matrix) = node.matrix {
        if node.translation.is_some() || node.rotation.is_some() || node.scale.is_some() {
            return Err(NodeProblem::MatrixAndTrs);
        }
        let matrix = Mat4::from_cols_array(&matrix);
        if !matrix.is_finite() {
            return Err(NodeProblem::NotFinite);
        }
        if matrix.row(3) != Vec4::W {
            return Err(NodeProblem::BadMatrix);
        }
        return Ok(matrix);
    }
    let translation = Vec3::from_array(node.translation.unwrap_or_default());
    let rotation = Quat::from_array(node.rotation.unwrap_or(DEFAULT_ROTATION));
    let scale = Vec3::from_array(node.scale.unwrap_or([1.0; 3]));
    let length = rotation.length();
    let finite = translation.is_finite() && scale.is_finite() && length.is_finite();
    if !finite || length < MIN_LENGTH {
        return Err(NodeProblem::NotFinite);
    }
    Ok(Mat4::from_scale_rotation_translation(scale, rotation / length, translation))
}

fn check_world(world: &Mat4) -> Result<(), NodeProblem> {
    if !world.is_finite() {
        return Err(NodeProblem::NotFinite);
    }
    let mut axes = [world.x_axis.truncate(), world.y_axis.truncate(), world.z_axis.truncate()];
    for axis in &mut axes {
        let length = axis.length();
        if !length.is_finite() {
            return Err(NodeProblem::NotFinite);
        }
        if length < MIN_LENGTH {
            return Err(NodeProblem::ZeroScale);
        }
        *axis /= length;
    }
    let [x, y, z] = axes;
    if [x.dot(y), x.dot(z), y.dot(z)].iter().any(|dot| dot.abs() > MAX_SHEAR) {
        return Err(NodeProblem::Shear);
    }
    Ok(())
}

fn reaches_too_far(world: &Mat4, mesh: &Mesh) -> bool {
    let [min, max] = [mesh.min, mesh.max].map(Vec3::from_array);
    (0..8_u8).any(|corner| {
        let pick = |bit: u8, low: f32, high: f32| if corner & bit == 0 { low } else { high };
        let point = Vec3::new(pick(1, min.x, max.x), pick(2, min.y, max.y), pick(4, min.z, max.z));
        let distance = world.transform_point3(point).length();
        !distance.is_finite() || distance > MAX_DISTANCE
    })
}

fn place_camera(
    path: &Path,
    document: &Document,
    index: usize,
    node: &Node,
    camera: usize,
    world: &Mat4,
    cameras: &mut Vec<Camera>,
) -> Result<(), GltfError> {
    let Some(source) = document.cameras.get(camera) else {
        return Err(GltfError::Node {
            path: path.to_owned(),
            index,
            problem: NodeProblem::BadCamera,
        });
    };
    let Some(perspective) = source.perspective.as_ref().filter(|_| source.kind == "perspective")
    else {
        return Ok(());
    };
    let yfov = perspective.yfov;
    if !(yfov.is_finite() && yfov > 0.0 && yfov < PI) {
        return Err(GltfError::Camera {
            path: path.to_owned(),
            index: camera,
            problem: CameraProblem::BadFov,
        });
    }
    let (_, rotation, translation) = world.to_scale_rotation_translation();
    cameras.push(Camera {
        node: index,
        name: node.name.clone().unwrap_or_else(|| format!("camera {index}")),
        world: Mat4::from_rotation_translation(rotation, translation),
        yfov,
    });
    Ok(())
}
