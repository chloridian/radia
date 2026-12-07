pub(crate) mod culling;
pub(crate) mod gtao;
pub(crate) mod ibl;
pub(crate) mod shadows;
pub(crate) mod sky;

use crate::camera::Camera;

const CAMERA_JUMP_DISTANCE_SQ: f32 = 4.0;
const CAMERA_JUMP_ROTATION_DOT: f32 = 0.95;

#[must_use]
pub(crate) fn camera_jumped(prev: &Camera, curr: &Camera) -> bool {
    let moved_sq = (curr.position - prev.position).length_squared();
    let rotation_dot = curr.rotation.dot(prev.rotation).abs();
    moved_sq > CAMERA_JUMP_DISTANCE_SQ || rotation_dot < CAMERA_JUMP_ROTATION_DOT
}

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec3};

    use super::*;

    #[test]
    fn camera_jumped_detects_large_translation_and_rotation() {
        let base = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 1.0 };
        let small_move = Camera { position: Vec3::new(0.5, 0.0, 0.0), ..base };
        let big_move = Camera { position: Vec3::new(2.5, 0.0, 0.0), ..base };
        let big_turn = Camera { rotation: Quat::from_rotation_y(1.0), ..base };
        let flipped_sign = Camera { rotation: -base.rotation, ..base };
        assert!(!camera_jumped(&base, &small_move));
        assert!(!camera_jumped(&base, &flipped_sign));
        assert!(camera_jumped(&base, &big_move));
        assert!(camera_jumped(&base, &big_turn));
    }
}
