use bytemuck::{Pod, Zeroable};
use glam::{
    Mat4, Vec3,
    camera::rh::{proj::directx, view},
};

use crate::{
    camera::Camera,
    culling::{INDIRECT_ARGS_SIZE, MAX_OBJECTS, extract_frustum_planes},
};

pub(crate) const SHADOW_CASCADES: usize = 4;
pub(crate) const SHADOW_RESOLUTION: u32 = 2048;
pub(crate) const SHADOW_MAX_DISTANCE: f32 = 160.0;
pub(crate) const SHADOW_SPLIT_LAMBDA: f32 = 0.75;
pub(crate) const SHADOW_BLEND_FRACTION: f32 = 0.10;
pub(crate) const SUN_ANGULAR_RADIUS: f32 = 0.012;
pub(crate) const SHADOW_CASTER_PADDING: f32 = 150.0;
pub(crate) const SHADOW_INDIRECT_LIST_COUNT: usize = SHADOW_CASCADES * 2;
pub(crate) const SHADOW_DRAW_COUNTS_BYTES: u64 =
    (SHADOW_INDIRECT_LIST_COUNT * size_of::<u32>()) as u64;
pub(crate) const CONTACT_SHADOW_STEPS: u32 = 24;
pub(crate) const CONTACT_SHADOW_WORKGROUP_SIZE: u32 = 8;

const VERTICAL_SUN_THRESHOLD: f32 = 0.99;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowUniforms {
    pub(crate) view_projections: [[[f32; 4]; 4]; SHADOW_CASCADES],
    pub(crate) cascade_splits: [f32; SHADOW_CASCADES],
    pub(crate) texel_sizes: [f32; SHADOW_CASCADES],
    pub(crate) depth_ranges: [f32; SHADOW_CASCADES],
    pub(crate) camera_forward: [f32; 3],
    pub(crate) enabled: u32,
    pub(crate) resolution: u32,
    pub(crate) sun_angular_radius: f32,
    pub(crate) blend_fraction: f32,
    pub(crate) contact_enabled: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ContactShadowParams {
    pub(crate) inv_view_projection: [[f32; 4]; 4],
    pub(crate) view_projection: [[f32; 4]; 4],
    pub(crate) to_light: [f32; 3],
    pub(crate) near: f32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) steps: u32,
    pub(crate) _pad: u32,
}

impl ContactShadowParams {
    #[must_use]
    pub(crate) fn new(
        camera: &Camera,
        aspect: f32,
        to_light: Vec3,
        width: u32,
        height: u32,
    ) -> Self {
        let view_projection = camera.view_projection(aspect);
        Self {
            inv_view_projection: view_projection.inverse().to_cols_array_2d(),
            view_projection: view_projection.to_cols_array_2d(),
            to_light: to_light.normalize_or(Vec3::Y).to_array(),
            near: Camera::NEAR,
            width,
            height,
            steps: CONTACT_SHADOW_STEPS,
            _pad: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowCascadeUniform {
    pub(crate) view_projection: [[f32; 4]; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowCullParams {
    pub(crate) planes: [[[f32; 4]; 6]; SHADOW_CASCADES],
    pub(crate) texel_sizes: [f32; SHADOW_CASCADES],
    pub(crate) object_count: u32,
    pub(crate) list_stride: u32,
    pub(crate) flags: u32,
    pub(crate) _pad: u32,
}

pub(crate) struct ShadowFrame {
    pub(crate) uniforms: ShadowUniforms,
    pub(crate) cascades: [ShadowCascadeUniform; SHADOW_CASCADES],
    pub(crate) planes: [[[f32; 4]; 6]; SHADOW_CASCADES],
}

#[must_use]
pub(crate) fn compute_split_distances() -> [f32; SHADOW_CASCADES] {
    let near = Camera::NEAR;
    let far = SHADOW_MAX_DISTANCE;
    let mut splits = [0.0; SHADOW_CASCADES];
    for (index, slot) in splits.iter_mut().enumerate() {
        let p = (index + 1) as f32 / SHADOW_CASCADES as f32;
        let log_split = near * (far / near).powf(p);
        let uniform_split = near + (far - near) * p;
        *slot = SHADOW_SPLIT_LAMBDA * log_split + (1.0 - SHADOW_SPLIT_LAMBDA) * uniform_split;
    }
    splits
}

#[must_use]
pub(crate) fn compute_cascades(
    camera: &Camera,
    aspect: f32,
    to_sun: Vec3,
    enabled: bool,
    contact_enabled: bool,
) -> ShadowFrame {
    let forward = (camera.rotation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
    let splits = compute_split_distances();
    if !enabled {
        let identity = Mat4::IDENTITY.to_cols_array_2d();
        return ShadowFrame {
            uniforms: ShadowUniforms {
                view_projections: [identity; SHADOW_CASCADES],
                cascade_splits: splits,
                texel_sizes: [1.0; SHADOW_CASCADES],
                depth_ranges: [1.0; SHADOW_CASCADES],
                camera_forward: forward.to_array(),
                enabled: 0,
                resolution: SHADOW_RESOLUTION,
                sun_angular_radius: SUN_ANGULAR_RADIUS,
                blend_fraction: SHADOW_BLEND_FRACTION,
                contact_enabled: 0,
            },
            cascades: [ShadowCascadeUniform { view_projection: identity }; SHADOW_CASCADES],
            planes: [[[0.0; 4]; 6]; SHADOW_CASCADES],
        };
    }

    let sun_dir = to_sun.normalize_or(Vec3::Y);
    let up = if sun_dir.y.abs() > VERTICAL_SUN_THRESHOLD { Vec3::Z } else { Vec3::Y };
    let light_right = up.cross(sun_dir).normalize();
    let light_up = sun_dir.cross(light_right);
    let tan_half_fov = (camera.fov_y * 0.5).tan();

    let mut view_projections = [[[0.0; 4]; 4]; SHADOW_CASCADES];
    let mut texel_sizes = [0.0; SHADOW_CASCADES];
    let mut depth_ranges = [0.0; SHADOW_CASCADES];
    let mut cascades = [ShadowCascadeUniform { view_projection: [[0.0; 4]; 4] }; SHADOW_CASCADES];
    let mut planes = [[[0.0; 4]; 6]; SHADOW_CASCADES];

    for c in 0..SHADOW_CASCADES {
        let split_near = if c == 0 { Camera::NEAR } else { splits[c - 1] };
        let split_far = splits[c];

        // Compute the enclosing sphere radius in camera-local space so texel size
        // is invariant to camera rotation and translation.
        let z_mid = 0.5 * (split_near + split_far);
        let dz = 0.5 * (split_far - split_near);
        let half_h_far = split_far * tan_half_fov;
        let half_w_far = half_h_far * aspect;
        let radius = (half_w_far * half_w_far + half_h_far * half_h_far + dz * dz).sqrt();

        let world_center = camera.position + forward * z_mid;
        let texel_size = (2.0 * radius) / SHADOW_RESOLUTION as f32;

        let ls_x = light_right.dot(world_center);
        let ls_y = light_up.dot(world_center);
        let ls_z = sun_dir.dot(world_center);
        let snapped_x = (ls_x / texel_size).round() * texel_size;
        let snapped_y = (ls_y / texel_size).round() * texel_size;
        let snapped_center = light_right * snapped_x + light_up * snapped_y + sun_dir * ls_z;

        let eye = snapped_center + sun_dir * (radius + SHADOW_CASTER_PADDING);
        let depth_range = 2.0 * radius + SHADOW_CASTER_PADDING;
        let light_view = view::look_to_mat4(eye, -sun_dir, up);
        let light_proj = directx::orthographic(-radius, radius, -radius, radius, 0.0, depth_range);
        let view_proj = light_proj * light_view;
        let cols = view_proj.to_cols_array_2d();

        view_projections[c] = cols;
        texel_sizes[c] = texel_size;
        depth_ranges[c] = depth_range;
        cascades[c] = ShadowCascadeUniform { view_projection: cols };
        planes[c] = extract_frustum_planes(view_proj);
    }

    ShadowFrame {
        uniforms: ShadowUniforms {
            view_projections,
            cascade_splits: splits,
            texel_sizes,
            depth_ranges,
            camera_forward: forward.to_array(),
            enabled: 1,
            resolution: SHADOW_RESOLUTION,
            sun_angular_radius: SUN_ANGULAR_RADIUS,
            blend_fraction: SHADOW_BLEND_FRACTION,
            contact_enabled: u32::from(contact_enabled),
        },
        cascades,
        planes,
    }
}

#[must_use]
pub(crate) fn shadow_indirect_buffer_bytes(object_capacity: usize) -> Option<u64> {
    if object_capacity > MAX_OBJECTS {
        return None;
    }
    u64::try_from(object_capacity)
        .ok()?
        .checked_mul(SHADOW_INDIRECT_LIST_COUNT as u64)?
        .checked_mul(INDIRECT_ARGS_SIZE)
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_3, FRAC_PI_4};

    use glam::{Quat, Vec4};

    use super::*;

    #[test]
    fn split_distances_are_strictly_increasing_and_span_range() {
        let splits = compute_split_distances();
        assert!(splits[0] > Camera::NEAR);
        for pair in splits.windows(2) {
            assert!(pair[1] > pair[0], "splits not strictly increasing: {splits:?}");
        }
        assert!((splits[SHADOW_CASCADES - 1] - SHADOW_MAX_DISTANCE).abs() < 1e-4);
    }

    #[test]
    fn texel_snapping_is_stable_and_rotation_invariant() {
        let sun = Vec3::new(0.4, 1.0, 0.3).normalize();
        let aspect = 16.0 / 9.0;
        let base_camera =
            Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let rotated_camera = Camera {
            position: Vec3::new(12.3, -4.5, 6.7),
            rotation: Quat::from_euler(glam::EulerRot::YXZ, 1.1, -0.4, 0.2),
            fov_y: FRAC_PI_3,
        };
        let base = compute_cascades(&base_camera, aspect, sun, true, true);
        let rotated = compute_cascades(&rotated_camera, aspect, sun, true, true);

        for c in 0..SHADOW_CASCADES {
            assert_eq!(base.uniforms.texel_sizes[c], rotated.uniforms.texel_sizes[c]);
            assert_eq!(base.uniforms.depth_ranges[c], rotated.uniforms.depth_ranges[c]);
        }

        // Translating the camera shifts a fixed world point by exact integer texels.
        let shifted_camera = Camera {
            position: Vec3::new(3.17, 1.42, -2.89),
            rotation: Quat::IDENTITY,
            fov_y: FRAC_PI_3,
        };
        let shifted = compute_cascades(&shifted_camera, aspect, sun, true, true);
        let world_point = Vec4::new(1.5, 0.25, -4.0, 1.0);
        let res = SHADOW_RESOLUTION as f32;
        for c in 0..SHADOW_CASCADES {
            let vp_a = Mat4::from_cols_array_2d(&base.uniforms.view_projections[c]);
            let vp_b = Mat4::from_cols_array_2d(&shifted.uniforms.view_projections[c]);
            let uv_a = (vp_a * world_point).truncate() * 0.5;
            let uv_b = (vp_b * world_point).truncate() * 0.5;
            let delta_texels_x = (uv_b.x - uv_a.x) * res;
            let delta_texels_y = (uv_b.y - uv_a.y) * res;
            assert!(
                (delta_texels_x - delta_texels_x.round()).abs() < 1e-3,
                "cascade {c} x texel drift: {delta_texels_x}"
            );
            assert!(
                (delta_texels_y - delta_texels_y.round()).abs() < 1e-3,
                "cascade {c} y texel drift: {delta_texels_y}"
            );
        }
    }

    #[test]
    fn near_vertical_sun_produces_finite_matrices() {
        let camera = Camera {
            position: Vec3::new(1.0, 2.0, 3.0),
            rotation: Quat::IDENTITY,
            fov_y: FRAC_PI_4,
        };
        for sun in [Vec3::Y, Vec3::NEG_Y, Vec3::new(0.0, 0.9999, 0.0001).normalize()] {
            let frame = compute_cascades(&camera, 16.0 / 9.0, sun, true, true);
            for vp in frame.uniforms.view_projections {
                assert!(vp.iter().flatten().all(|value| value.is_finite()), "non-finite for {sun}");
            }
            for cascade_planes in frame.planes {
                assert!(
                    cascade_planes.iter().flatten().all(|value| value.is_finite()),
                    "non-finite planes for {sun}"
                );
            }
        }
    }

    #[test]
    fn cascade_depth_maps_to_unit_interval() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_2 };
        let sun = Vec3::new(0.4, 1.0, 0.3).normalize();
        let frame = compute_cascades(&camera, 1.0, sun, true, true);
        let vp0 = Mat4::from_cols_array_2d(&frame.uniforms.view_projections[0]);
        let sample = Vec4::new(0.0, 0.0, -1.0, 1.0);
        let ndc = vp0 * sample;
        assert!(ndc.z > 0.0 && ndc.z < 1.0, "expected ndc.z in (0, 1), got {}", ndc.z);
    }

    #[test]
    fn gpu_structs_are_16_byte_aligned() {
        assert_eq!(size_of::<ShadowUniforms>() % 16, 0);
        assert_eq!(size_of::<ShadowCascadeUniform>() % 16, 0);
        assert_eq!(size_of::<ShadowCullParams>() % 16, 0);
        assert_eq!(size_of::<ContactShadowParams>() % 16, 0);
        assert_eq!(size_of::<ContactShadowParams>(), 160);
    }

    #[test]
    fn contact_enabled_tracks_shadow_and_contact_toggles() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let sun = Vec3::new(0.4, 1.0, 0.3).normalize();
        let cases =
            [(true, true, 1, 1), (true, false, 1, 0), (false, true, 0, 0), (false, false, 0, 0)];
        for (shadows, contact, expected_enabled, expected_contact) in cases {
            let frame = compute_cascades(&camera, 16.0 / 9.0, sun, shadows, contact);
            assert_eq!(frame.uniforms.enabled, expected_enabled);
            assert_eq!(frame.uniforms.contact_enabled, expected_contact);
        }
    }
}
