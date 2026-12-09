use thiserror::Error;

use super::{
    CompiledMesh, CompiledModel, CompiledPrimitive, Mesh, Model, Primitive, TangentFrame,
    VertexAttributes,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum CompileError {
    #[error("mesh {mesh}, primitive {primitive} has a zero-length normal at vertex {vertex}")]
    ZeroNormal { mesh: usize, primitive: usize, vertex: usize },
}

pub fn compile_model(model: Model) -> Result<CompiledModel, CompileError> {
    let meshes = model
        .meshes
        .into_iter()
        .enumerate()
        .map(|(index, mesh)| compile_mesh(index, mesh))
        .collect::<Result<_, _>>()?;
    Ok(CompiledModel {
        meshes,
        instances: model.instances,
        cameras: model.cameras,
        material_count: model.materials.len(),
    })
}

fn compile_mesh(mesh_index: usize, mesh: Mesh) -> Result<CompiledMesh, CompileError> {
    let primitives = mesh
        .primitives
        .into_iter()
        .enumerate()
        .map(|(index, primitive)| compile_primitive(mesh_index, index, primitive))
        .collect::<Result<_, _>>()?;
    Ok(CompiledMesh { name: mesh.name, primitives, min: mesh.min, max: mesh.max })
}

fn compile_primitive(
    mesh: usize,
    primitive: usize,
    source: Primitive,
) -> Result<CompiledPrimitive, CompileError> {
    let attributes = source
        .normals
        .into_iter()
        .zip(source.tangents)
        .zip(source.uvs)
        .enumerate()
        .map(|(vertex, ((normal, tangent), uv))| {
            TangentFrame::encode(normal, tangent)
                .map(|frame| VertexAttributes { frame, uv })
                .ok_or(CompileError::ZeroNormal { mesh, primitive, vertex })
        })
        .collect::<Result<_, _>>()?;
    Ok(CompiledPrimitive {
        positions: source.positions,
        attributes,
        indices: source.indices,
        material: source.material,
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn compile_model_reports_zero_normal() {
        let primitive = Primitive {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0; 3]],
            tangents: vec![[1.0, 0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0; 2]; 3],
            indices: vec![0, 1, 2],
            material: None,
        };
        let model = Model {
            path: PathBuf::from("model.gltf"),
            meshes: vec![Mesh {
                name: None,
                primitives: vec![primitive],
                min: [0.0; 3],
                max: [0.0; 3],
            }],
            instances: Vec::new(),
            cameras: Vec::new(),
            materials: Vec::new(),
            images: Vec::new(),
        };
        assert_eq!(
            compile_model(model),
            Err(CompileError::ZeroNormal { mesh: 0, primitive: 0, vertex: 2 })
        );
    }
}
