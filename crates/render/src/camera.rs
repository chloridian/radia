use glam::{Mat4, Quat, Vec3, camera::rh::proj::directx};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub position: Vec3,
    pub rotation: Quat,
    pub fov_y: f32,
}

impl Camera {
    pub const NEAR: f32 = 0.05;

    pub(crate) fn view_projection(&self, aspect: f32) -> Mat4 {
        let view = Mat4::from_rotation_translation(self.rotation, self.position).inverse();
        directx::perspective_infinite_reverse(self.fov_y, aspect, Self::NEAR) * view
    }
}
