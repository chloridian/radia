use assets::{Camera, MapStart};
use glam::Vec3;
use tracing::debug;

use crate::navigation::Navigation;

pub const MAX_VIEWS: usize = 64;
pub const MIN_VIEW_FOV_DEGREES: f32 = 30.0;
pub const MAX_VIEW_FOV_DEGREES: f32 = 100.0;

#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub name: String,
    pub position: Vec3,
    pub forward: Vec3,
    pub fov_degrees: Option<f32>,
}

impl View {
    pub fn navigation(&self) -> Navigation {
        Navigation::looking_at(self.position, self.position + self.forward)
    }
}

pub fn fallback_view() -> View {
    View {
        name: "Start".to_owned(),
        position: Vec3::new(0.0, 1.7, 5.0),
        forward: Vec3::NEG_Z,
        fov_degrees: None,
    }
}

pub fn from_map_start(start: MapStart) -> View {
    let position = Vec3::from_array(start.position);
    let target = Vec3::from_array(start.look_at);
    View {
        name: "Start".to_owned(),
        position,
        forward: (target - position).normalize_or(Vec3::NEG_Z),
        fov_degrees: None,
    }
}

pub fn from_camera(camera: &Camera) -> Option<View> {
    let position = camera.world.w_axis.truncate();
    let raw_forward = camera.world.transform_vector3(Vec3::NEG_Z);
    if !position.is_finite() || !raw_forward.is_finite() || !camera.yfov.is_finite() {
        debug!(
            camera = %camera.name,
            node = camera.node,
            "skipped camera with non-finite transform or field of view"
        );
        return None;
    }
    let Some(forward) = raw_forward.try_normalize() else {
        debug!(camera = %camera.name, node = camera.node, "skipped camera with zero forward");
        return None;
    };
    let fov_degrees = clamp_fov_degrees(camera.yfov.to_degrees());
    Some(View { name: camera.name.clone(), position, forward, fov_degrees: Some(fov_degrees) })
}

pub fn clamp_fov_degrees(degrees: f32) -> f32 {
    degrees.clamp(MIN_VIEW_FOV_DEGREES, MAX_VIEW_FOV_DEGREES)
}

pub fn unique_name(existing: &[View], name: &str) -> String {
    if !existing.iter().any(|view| view.name == name) {
        return name.to_owned();
    }
    for suffix in 2..=MAX_VIEWS {
        let candidate = format!("{name} {suffix}");
        if !existing.iter().any(|view| view.name == candidate) {
            return candidate;
        }
    }
    format!("{name} {}", MAX_VIEWS + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fov_degrees_is_clamped_to_supported_range() {
        let cases = [(10.0, MIN_VIEW_FOV_DEGREES), (60.0, 60.0), (150.0, MAX_VIEW_FOV_DEGREES)];
        for (input, expected) in cases {
            assert_eq!(clamp_fov_degrees(input), expected, "input {input}");
        }
    }
}
