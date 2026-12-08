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
    let cases =
        [(1920, 1080, 11), (1600, 900, 11), (1024, 1024, 11), (512, 256, 10), (2, 2, 2), (1, 1, 1)];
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
    assert_eq!(Mat4::from_cols_array_2d(&p1.view_projection), camera.view_projection(16.0 / 9.0));
}
