pub mod culling;
pub mod shadows;

use std::f32::consts::{PI, TAU};

use assets::TangentFrame;
use glam::Vec3;
use render::{Mesh, VertexAttributes};

pub(super) fn sphere(segments: u32, rings: u32) -> Option<Mesh> {
    let mut positions = Vec::new();
    let mut attributes = Vec::new();
    for ring in 0..=rings {
        let polar = PI * ring as f32 / rings as f32;
        for segment in 0..=segments {
            let azimuth = TAU * segment as f32 / segments as f32;
            let point =
                Vec3::new(polar.sin() * azimuth.cos(), polar.cos(), -polar.sin() * azimuth.sin());
            let tangent = Vec3::new(-azimuth.sin(), 0.0, -azimuth.cos());
            let v_direction =
                Vec3::new(polar.cos() * azimuth.cos(), -polar.sin(), -polar.cos() * azimuth.sin());
            let uv = [segment as f32 / segments as f32, ring as f32 / rings as f32];
            positions.push(point.to_array());
            attributes.push(VertexAttributes { frame: frame(point, tangent, v_direction)?, uv });
        }
    }
    let row = segments + 1;
    let mut indices = Vec::new();
    for ring in 0..rings {
        for segment in 0..segments {
            let a = ring * row + segment;
            let b = a + row;
            indices.extend_from_slice(&[a, b, b + 1, a, b + 1, a + 1]);
        }
    }
    Some(Mesh { positions, attributes, indices })
}

pub(super) fn cube() -> Option<Mesh> {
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
    Some(mesh)
}

pub(super) fn plane() -> Option<Mesh> {
    let mut mesh = Mesh::default();
    quad(&mut mesh, Vec3::ZERO, Vec3::Y, Vec3::Z * 0.5, Vec3::X * 0.5)?;
    Some(mesh)
}

fn index(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn frame(normal: Vec3, tangent: Vec3, v_direction: Vec3) -> Option<u32> {
    let handedness = if normal.cross(tangent).dot(v_direction) < 0.0 { -1.0 } else { 1.0 };
    TangentFrame::encode(normal.to_array(), [tangent.x, tangent.y, tangent.z, handedness])
        .map(TangentFrame::bits)
}

fn quad(mesh: &mut Mesh, center: Vec3, normal: Vec3, u: Vec3, v: Vec3) -> Option<()> {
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
    Some(())
}
