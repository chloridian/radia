use glam::{Quat, Vec3};

use super::*;

#[test]
fn ao_pyramid_mips_and_budget_scale_with_resolution() {
    assert_eq!(ao_mip_count(1920, 1080), 4);
    assert_eq!(ao_mip_size(1920, 1080, 0), (1920, 1080));
    assert_eq!(ao_mip_size(1920, 1080, 1), (960, 540));
    assert_eq!(ao_mip_size(1920, 1080, 2), (480, 270));
    assert_eq!(ao_mip_size(1920, 1080, 3), (240, 135));

    let bytes_1080p = ao_targets_bytes(1920, 1080);
    assert!(bytes_1080p > 18_000_000 && bytes_1080p < 20_000_000, "bytes_1080p = {bytes_1080p}");
}

#[test]
fn ao_uniforms_and_upsample_params_are_16_byte_aligned() {
    assert_eq!(size_of::<AoUniforms>() % 16, 0);
    assert_eq!(size_of::<AoUniforms>(), 96);
    assert_eq!(size_of::<AoUpsampleParams>() % 16, 0);
    assert_eq!(size_of::<AoUpsampleParams>(), 32);

    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    let settings =
        AoSettings { enabled: true, rays: 24, radius: 0.75, power: 1.6, temporal_alpha: 0.08 };
    let uniforms = AoUniforms::new(&camera, 1920, 1080, 7, &settings);
    assert_eq!(uniforms.target_size, [1920, 1080]);
    assert_eq!(uniforms.rays, 24);
    assert_eq!(uniforms.max_mip, 3);
    assert_eq!(uniforms.frame_index, 7);

    let upsample = AoUpsampleParams::new(1920, 1080, true, &settings);
    assert_eq!(upsample.size, [1920, 1080]);
    assert_eq!(upsample.temporal_alpha, 0.08);
    assert_eq!(upsample.reset, 1);
}

#[test]
fn ao_history_resets_on_camera_jump_resize_and_reenable() {
    let base = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 1.0 };
    let small_move = Camera { position: Vec3::new(0.25, 0.0, 0.0), ..base };
    let big_move = Camera { position: Vec3::new(2.5, 0.0, 0.0), ..base };
    let big_turn = Camera { rotation: Quat::from_rotation_y(1.0), ..base };

    let steady = AoResetState {
        history_recreated: false,
        history_needs_reset: false,
        prev_active: true,
        prev_camera: Some(&base),
        camera: &small_move,
    };
    assert!(!should_reset_ao_history(&steady));
    assert!(should_reset_ao_history(&AoResetState { history_recreated: true, ..steady }));
    assert!(should_reset_ao_history(&AoResetState { history_needs_reset: true, ..steady }));
    assert!(should_reset_ao_history(&AoResetState { prev_active: false, ..steady }));
    assert!(should_reset_ao_history(&AoResetState { prev_camera: None, ..steady }));
    assert!(should_reset_ao_history(&AoResetState { camera: &big_move, ..steady }));
    assert!(should_reset_ao_history(&AoResetState { camera: &big_turn, ..steady }));
}

#[test]
fn ao_uniforms_clamp_ray_counts_to_supported_range() {
    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    for rays in [16, 24, 32] {
        let settings = AoSettings { rays, ..AoSettings::default() };
        let uniforms = AoUniforms::new(&camera, 1920, 1080, 0, &settings);
        assert_eq!(uniforms.rays, rays);
    }
    let clamped_low =
        AoUniforms::new(&camera, 1920, 1080, 0, &AoSettings { rays: 1, ..AoSettings::default() });
    let clamped_high =
        AoUniforms::new(&camera, 1920, 1080, 0, &AoSettings { rays: 99, ..AoSettings::default() });
    assert_eq!(clamped_low.rays, 8);
    assert_eq!(clamped_high.rays, 32);
}
