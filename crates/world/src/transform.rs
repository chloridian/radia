use glam::{Affine3A, Quat, Vec3, Vec4};
use thiserror::Error;

pub const MAX_DISTANCE: f32 = 10_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TransformError {
    #[error("the transform has a value that isn't finite")]
    NonFinite,
    #[error("the transform's rotation has zero length")]
    ZeroRotation,
    #[error("the transform has zero scale on an axis")]
    ZeroScale,
    #[error("the transform is sheared by a non-uniformly scaled parent")]
    Sheared,
    #[error("the position is more than {MAX_DISTANCE} m from the origin")]
    TooFar,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    position: Vec3,
    rotation: Quat,
    scale: Vec3,
}

impl Transform {
    pub fn new(position: Vec3, rotation: Quat, scale: Vec3) -> Result<Self, TransformError> {
        if !position.is_finite() || !rotation.is_finite() || !scale.is_finite() {
            return Err(TransformError::NonFinite);
        }
        let rotation = Vec4::from(rotation)
            .try_normalize()
            .map(Quat::from_vec4)
            .ok_or(TransformError::ZeroRotation)?;
        if scale.cmpeq(Vec3::ZERO).any() {
            return Err(TransformError::ZeroScale);
        }
        if position.length() > MAX_DISTANCE {
            return Err(TransformError::TooFar);
        }
        let transform = Self { position, rotation, scale };
        let matrix = transform.matrix();
        let determinant = matrix.matrix3.determinant();
        if !matrix.is_finite() || !determinant.is_finite() {
            return Err(TransformError::NonFinite);
        }
        if determinant == 0.0 {
            return Err(TransformError::ZeroScale);
        }
        Ok(transform)
    }

    #[must_use]
    pub fn position(&self) -> Vec3 {
        self.position
    }

    #[must_use]
    pub fn rotation(&self) -> Quat {
        self.rotation
    }

    #[must_use]
    pub fn scale(&self) -> Vec3 {
        self.scale
    }

    #[must_use]
    pub fn matrix(&self) -> Affine3A {
        Affine3A::from_scale_rotation_translation(self.scale, self.rotation, self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_transforms_are_rejected() {
        let cases = [
            (Vec3::new(f32::NAN, 0.0, 0.0), Quat::IDENTITY, Vec3::ONE, TransformError::NonFinite),
            (
                Vec3::ZERO,
                Quat::from_xyzw(0.0, 0.0, 0.0, f32::INFINITY),
                Vec3::ONE,
                TransformError::NonFinite,
            ),
            (
                Vec3::ZERO,
                Quat::from_xyzw(0.0, 0.0, 0.0, 0.0),
                Vec3::ONE,
                TransformError::ZeroRotation,
            ),
            (Vec3::ZERO, Quat::IDENTITY, Vec3::new(1.0, -0.0, 1.0), TransformError::ZeroScale),
            (Vec3::ZERO, Quat::IDENTITY, Vec3::splat(1e-20), TransformError::ZeroScale),
            (Vec3::ZERO, Quat::IDENTITY, Vec3::splat(1e20), TransformError::NonFinite),
            (Vec3::new(0.0, 0.0, 10_000.5), Quat::IDENTITY, Vec3::ONE, TransformError::TooFar),
        ];
        for (position, rotation, scale, expected) in cases {
            assert_eq!(Transform::new(position, rotation, scale), Err(expected));
        }
        let unnormalized =
            Transform::new(Vec3::ZERO, Quat::from_xyzw(0.0, 0.0, 0.0, 2.0), -Vec3::ONE)
                .expect("a valid transform was rejected");
        assert_eq!(unnormalized.rotation(), Quat::IDENTITY);
    }
}
