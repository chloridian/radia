use bytemuck::{Pod, Zeroable};
use glam::{Affine3A, Mat4, Vec3, Vec4, Vec4Swizzles, camera::rh::proj::directx};

use crate::camera::Camera;

pub const MAX_OBJECTS: usize = 65_536;
pub(crate) const VISIBILITY_WORDS: usize = MAX_OBJECTS.div_ceil(32);
pub(crate) const VISIBILITY_BYTES: u64 = (VISIBILITY_WORDS * size_of::<u32>()) as u64;
pub(crate) const INDIRECT_LIST_COUNT: usize = 6;
pub(crate) const INDIRECT_ARGS_SIZE: u64 = size_of::<DrawIndexedIndirectArgs>() as u64;
pub(crate) const DRAW_COUNTS_BYTES: u64 = (INDIRECT_LIST_COUNT * size_of::<u32>()) as u64;
pub(crate) const CULL_WORKGROUP_SIZE: u32 = 64;
pub(crate) const HIZ_WORKGROUP_SIZE: u32 = 8;

pub(crate) const FLAG_MIRRORED: u32 = 1 << 0;
pub(crate) const FLAG_GROUND: u32 = 1 << 1;
pub(crate) const FLAG_RESIDENT: u32 = 1 << 2;
pub(crate) const FLAG_DYNAMIC: u32 = 1 << 3;

pub(crate) const CULL_SHOW_GROUND: u32 = 1 << 0;
pub(crate) const CULL_MULTI_DRAW_COUNT: u32 = 1 << 1;
pub(crate) const CULL_PHASE_2: u32 = 1 << 2;
pub(crate) const CULL_HIZ_ENABLED: u32 = 1 << 3;

const MIN_PLANE_NORMAL_LEN: f32 = 1e-12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum IndirectList {
    P1Normal = 0,
    P1Mirrored = 1,
    P2Normal = 2,
    P2Mirrored = 3,
    OpaqueNormal = 4,
    OpaqueMirrored = 5,
}

impl IndirectList {
    pub(crate) const fn count_offset(self) -> u64 {
        (self as u64) * size_of::<u32>() as u64
    }

    pub(crate) const fn draws_offset(self, list_stride: u32) -> u64 {
        (self as u64) * (list_stride as u64) * INDIRECT_ARGS_SIZE
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub(crate) struct DrawIndexedIndirectArgs {
    pub(crate) index_count: u32,
    pub(crate) instance_count: u32,
    pub(crate) first_index: u32,
    pub(crate) base_vertex: i32,
    pub(crate) first_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuMeshSpan {
    pub(crate) first_index: u32,
    pub(crate) index_count: u32,
    pub(crate) first_vertex: i32,
    pub(crate) resident: u32,
    pub(crate) bounds_center: [f32; 3],
    pub(crate) bounds_radius: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuCullObject {
    pub(crate) world_bounds: [f32; 4],
    pub(crate) instance_index: u32,
    pub(crate) mesh_index: u32,
    pub(crate) flags: u32,
    pub(crate) _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct CullParams {
    pub(crate) planes: [[f32; 4]; 6],
    pub(crate) view_projection: [[f32; 4]; 4],
    pub(crate) view: [[f32; 4]; 4],
    pub(crate) proj_00: f32,
    pub(crate) proj_11: f32,
    pub(crate) near: f32,
    pub(crate) hiz_width: u32,
    pub(crate) hiz_height: u32,
    pub(crate) hiz_mips: u32,
    pub(crate) object_count: u32,
    pub(crate) list_stride: u32,
    pub(crate) flags: u32,
    pub(crate) _pad: [u32; 3],
}

pub(crate) struct CullFrameInput<'c> {
    pub(crate) camera: &'c Camera,
    pub(crate) aspect: f32,
    pub(crate) hiz_width: u32,
    pub(crate) hiz_height: u32,
    pub(crate) hiz_mips: u32,
    pub(crate) object_count: u32,
    pub(crate) list_stride: u32,
    pub(crate) show_ground: bool,
    pub(crate) multi_draw_count: bool,
}

impl CullParams {
    pub(crate) fn pair(input: &CullFrameInput<'_>) -> (Self, Self) {
        let view =
            Mat4::from_rotation_translation(input.camera.rotation, input.camera.position).inverse();
        let projection =
            directx::perspective_infinite_reverse(input.camera.fov_y, input.aspect, Camera::NEAR);
        let view_projection = projection * view;
        let planes = extract_frustum_planes(view_projection);
        let mut base_flags = 0u32;
        if input.show_ground {
            base_flags |= CULL_SHOW_GROUND;
        }
        if input.multi_draw_count {
            base_flags |= CULL_MULTI_DRAW_COUNT;
        }
        let phase1 = Self {
            planes,
            view_projection: view_projection.to_cols_array_2d(),
            view: view.to_cols_array_2d(),
            proj_00: projection.x_axis.x,
            proj_11: projection.y_axis.y,
            near: Camera::NEAR,
            hiz_width: input.hiz_width,
            hiz_height: input.hiz_height,
            hiz_mips: input.hiz_mips,
            object_count: input.object_count,
            list_stride: input.list_stride,
            flags: base_flags,
            _pad: [0; 3],
        };
        let phase2 = Self { flags: base_flags | CULL_PHASE_2 | CULL_HIZ_ENABLED, ..phase1 };
        (phase1, phase2)
    }
}

#[must_use]
pub(crate) fn world_bounding_sphere(
    transform: &Affine3A,
    local_center: [f32; 3],
    local_radius: f32,
) -> [f32; 4] {
    let center = transform.transform_point3(Vec3::from_array(local_center));
    let matrix = transform.matrix3;
    let max_scale = matrix.x_axis.length().max(matrix.y_axis.length()).max(matrix.z_axis.length());
    [center.x, center.y, center.z, local_radius * max_scale]
}

#[must_use]
pub(crate) fn extract_frustum_planes(view_projection: Mat4) -> [[f32; 4]; 6] {
    let row0 = view_projection.row(0);
    let row1 = view_projection.row(1);
    let row2 = view_projection.row(2);
    let row3 = view_projection.row(3);
    [
        normalize_plane(row3 + row0),
        normalize_plane(row3 - row0),
        normalize_plane(row3 + row1),
        normalize_plane(row3 - row1),
        normalize_plane(row2),
        normalize_plane(row3 - row2),
    ]
}

#[cfg(test)]
#[must_use]
fn sphere_in_frustum(planes: &[[f32; 4]; 6], center: Vec3, radius: f32) -> bool {
    for plane in planes {
        let normal = Vec3::new(plane[0], plane[1], plane[2]);
        if normal.dot(center) + plane[3] < -radius {
            return false;
        }
    }
    true
}

#[must_use]
pub(crate) fn hiz_mip_count(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height).max(1);
    u32::BITS - max_dim.leading_zeros()
}

#[must_use]
pub(crate) fn hiz_mip_size(width: u32, height: u32, mip: u32) -> (u32, u32) {
    let shift = mip.min(u32::BITS - 1);
    ((width >> shift).max(1), (height >> shift).max(1))
}

#[must_use]
pub(crate) fn indirect_buffer_bytes(object_capacity: usize) -> Option<u64> {
    if object_capacity > MAX_OBJECTS {
        return None;
    }
    u64::try_from(object_capacity)
        .ok()?
        .checked_mul(INDIRECT_LIST_COUNT as u64)?
        .checked_mul(INDIRECT_ARGS_SIZE)
}

fn normalize_plane(plane: Vec4) -> [f32; 4] {
    let len = plane.xyz().length();
    if len > MIN_PLANE_NORMAL_LEN {
        (plane / len).to_array()
    } else {
        [0.0, 0.0, 0.0, if plane.w >= 0.0 { 1.0 } else { -1.0 }]
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use glam::{Mat4, Quat, Vec3, camera::rh::proj::directx};

    use super::*;

    #[test]
    fn structs_have_expected_gpu_sizes() {
        assert_eq!(size_of::<DrawIndexedIndirectArgs>(), 20);
        assert_eq!(size_of::<GpuMeshSpan>(), 32);
        assert_eq!(size_of::<GpuCullObject>(), 32);
        assert_eq!(size_of::<CullParams>() % 16, 0);
        assert_eq!(VISIBILITY_BYTES, 8192);
    }

    #[test]
    fn frustum_culling_handles_all_six_planes_and_boundaries() {
        let proj = directx::perspective(FRAC_PI_2, 1.0, 100.0, 1.0);
        let planes = extract_frustum_planes(proj);

        let cases = [
            ("inside center", Vec3::new(0.0, 0.0, -10.0), 1.0, true),
            ("outside left", Vec3::new(-15.0, 0.0, -10.0), 1.0, false),
            ("outside right", Vec3::new(15.0, 0.0, -10.0), 1.0, false),
            ("outside bottom", Vec3::new(0.0, -15.0, -10.0), 1.0, false),
            ("outside top", Vec3::new(0.0, 15.0, -10.0), 1.0, false),
            ("outside far", Vec3::new(0.0, 0.0, -105.0), 1.0, false),
            ("outside near", Vec3::new(0.0, 0.0, 1.0), 0.5, false),
            ("behind camera", Vec3::new(0.0, 0.0, 20.0), 2.0, false),
            ("straddling left", Vec3::new(-10.5, 0.0, -10.0), 1.0, true),
            ("straddling near", Vec3::new(0.0, 0.0, -0.5), 1.0, true),
            ("straddling far", Vec3::new(0.0, 0.0, -100.5), 1.0, true),
        ];

        for (label, center, radius, expected) in cases {
            assert_eq!(sphere_in_frustum(&planes, center, radius), expected, "{label}");
        }

        let infinite_proj = directx::perspective_infinite_reverse(FRAC_PI_2, 1.0, 0.05);
        let infinite_planes = extract_frustum_planes(infinite_proj);
        assert!(infinite_planes.iter().flatten().all(|v| v.is_finite()));
        assert!(sphere_in_frustum(&infinite_planes, Vec3::new(0.0, 0.0, -10_000.0), 1.0));
        assert!(!sphere_in_frustum(&infinite_planes, Vec3::new(0.0, 0.0, 5.0), 1.0));
    }

    #[test]
    fn world_bounding_sphere_transforms_center_and_scales_radius() {
        let translation = Affine3A::from_translation(Vec3::new(3.0, -4.0, 5.0));
        let sphere = world_bounding_sphere(&translation, [1.0, 2.0, -1.0], 2.5);
        assert_eq!(sphere, [4.0, -2.0, 4.0, 2.5]);

        let rotated = Affine3A::from_rotation_y(FRAC_PI_2);
        let sphere = world_bounding_sphere(&rotated, [1.0, 0.0, 0.0], 2.0);
        assert!((sphere[0] - 0.0).abs() < 1e-5);
        assert!((sphere[1] - 0.0).abs() < 1e-5);
        assert!((sphere[2] - (-1.0)).abs() < 1e-5);
        assert!((sphere[3] - 2.0).abs() < 1e-5);

        let non_uniform = Affine3A::from_scale_rotation_translation(
            Vec3::new(2.0, 5.0, 3.0),
            Quat::from_rotation_z(0.4),
            Vec3::new(1.0, 2.0, 3.0),
        );
        let sphere = world_bounding_sphere(&non_uniform, [0.0, 0.0, 0.0], 1.5);
        assert!((sphere[0] - 1.0).abs() < 1e-5);
        assert!((sphere[1] - 2.0).abs() < 1e-5);
        assert!((sphere[2] - 3.0).abs() < 1e-5);
        assert!((sphere[3] - 7.5).abs() < 1e-5);

        let negative = Affine3A::from_scale_rotation_translation(
            Vec3::new(-4.0, 2.0, -1.0),
            Quat::IDENTITY,
            Vec3::ZERO,
        );
        let sphere = world_bounding_sphere(&negative, [1.0, 0.0, 0.0], 2.0);
        assert!((sphere[0] - (-4.0)).abs() < 1e-5);
        assert!((sphere[3] - 8.0).abs() < 1e-5);
    }

    #[test]
    fn hiz_mip_count_and_dimensions_match_expected() {
        let cases = [
            (1920, 1080, 11),
            (1600, 900, 11),
            (1024, 1024, 11),
            (512, 256, 10),
            (2, 2, 2),
            (1, 1, 1),
        ];
        for (width, height, expected) in cases {
            let mips = hiz_mip_count(width, height);
            assert_eq!(mips, expected, "{width}x{height}");
            assert_eq!(hiz_mip_size(width, height, 0), (width, height));
            assert_eq!(hiz_mip_size(width, height, mips - 1), (1, 1));
        }
        assert_eq!(hiz_mip_size(1920, 1080, 1), (960, 540));
        assert_eq!(hiz_mip_size(1920, 1080, 4), (120, 67));
        assert_eq!(hiz_mip_size(1600, 900, 1), (800, 450));
        assert_eq!(hiz_mip_size(1600, 900, 2), (400, 225));
    }

    #[test]
    fn indirect_buffer_sizing_enforces_max_objects_cap() {
        assert_eq!(indirect_buffer_bytes(0), Some(0));
        assert_eq!(indirect_buffer_bytes(256), Some(256 * 6 * 20));
        assert_eq!(indirect_buffer_bytes(MAX_OBJECTS), Some(MAX_OBJECTS as u64 * 6 * 20));
        assert_eq!(indirect_buffer_bytes(MAX_OBJECTS + 1), None);
        assert_eq!(indirect_buffer_bytes(usize::MAX), None);
    }

    #[test]
    fn cull_params_pair_sets_phase_and_hiz_flags() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_2 };
        let (p1, p2) = CullParams::pair(&CullFrameInput {
            camera: &camera,
            aspect: 16.0 / 9.0,
            hiz_width: 1920,
            hiz_height: 1080,
            hiz_mips: 11,
            object_count: 100,
            list_stride: 256,
            show_ground: true,
            multi_draw_count: true,
        });
        assert_eq!(p1.flags, CULL_SHOW_GROUND | CULL_MULTI_DRAW_COUNT);
        assert_eq!(
            p2.flags,
            CULL_SHOW_GROUND | CULL_MULTI_DRAW_COUNT | CULL_PHASE_2 | CULL_HIZ_ENABLED
        );
        assert_eq!(
            Mat4::from_cols_array_2d(&p1.view_projection),
            camera.view_projection(16.0 / 9.0)
        );
    }
}
