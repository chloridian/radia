use std::{
    f32::consts::{PI, TAU},
    path::PathBuf,
};

use assets::{CompiledModel, Mesh, Model, Primitive, compile_model};
use divan::{Bencher, black_box};

const GRID: u32 = 1024;

fn grid_model() -> Model {
    let mut primitive = Primitive {
        positions: Vec::new(),
        normals: Vec::new(),
        tangents: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        material: Some(0),
    };
    let last = (GRID - 1) as f32;
    for row in 0..GRID {
        for column in 0..GRID {
            let (u, v) = (column as f32 / last, row as f32 / last);
            let (theta, phi) = (PI * v, TAU * u);
            let (sin_phi, cos_phi) = phi.sin_cos();
            primitive.positions.push([u, 0.1 * theta.sin() * phi.cos(), v]);
            primitive.normals.push([theta.sin() * cos_phi, theta.sin() * sin_phi, theta.cos()]);
            primitive.tangents.push([
                -sin_phi,
                cos_phi,
                0.0,
                if row % 2 == 0 { 1.0 } else { -1.0 },
            ]);
            primitive.uvs.push([u, v]);
        }
    }
    for row in 0..GRID - 1 {
        for column in 0..GRID - 1 {
            let corner = row * GRID + column;
            primitive.indices.extend([
                corner,
                corner + GRID,
                corner + 1,
                corner + 1,
                corner + GRID,
                corner + GRID + 1,
            ]);
        }
    }
    Model {
        path: PathBuf::from("grid.gltf"),
        meshes: vec![Mesh {
            name: Some("grid".to_owned()),
            primitives: vec![primitive],
            min: [0.0, -0.1, 0.0],
            max: [1.0, 0.1, 1.0],
        }],
        instances: Vec::new(),
        cameras: Vec::new(),
        materials: Vec::new(),
        images: Vec::new(),
    }
}

fn compiled_grid() -> CompiledModel {
    compile_model(grid_model()).expect("grid normals are unit length")
}

#[divan::bench]
fn compile(bencher: Bencher) {
    let model = grid_model();
    bencher.with_inputs(|| model.clone()).bench_values(compile_model);
}

#[divan::bench]
fn to_bytes(bencher: Bencher) {
    let compiled = compiled_grid();
    bencher.bench(|| black_box(&compiled).to_bytes());
}

#[divan::bench]
fn from_bytes(bencher: Bencher) {
    let bytes = compiled_grid().to_bytes().expect("grid fits the payload format");
    CompiledModel::from_bytes(&bytes).expect("grid payload reads back");
    bencher.bench(|| CompiledModel::from_bytes(black_box(&bytes)));
}
