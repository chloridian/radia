use glam::{Quat, Vec3};

use super::*;

#[test]
fn ao_target_sizes_halve_in_half_res_and_match_full_res() {
    assert_eq!(ao_target_size(1920, 1080, true), (960, 540));
    assert_eq!(ao_target_size(1920, 1080, false), (1920, 1080));
    assert_eq!(ao_target_size(1921, 1081, true), (961, 541));
    assert_eq!(ao_target_size(1, 1, true), (1, 1));

    assert_eq!(ao_mip_count(960, 540), 4);
    assert_eq!(ao_mip_size(960, 540, 0), (960, 540));
    assert_eq!(ao_mip_size(960, 540, 1), (480, 270));
    assert_eq!(ao_mip_size(960, 540, 2), (240, 135));
    assert_eq!(ao_mip_size(960, 540, 3), (120, 67));

    let half_bytes = ao_targets_bytes(1920, 1080, true);
    let full_bytes = ao_targets_bytes(1920, 1080, false);
    assert!(half_bytes < 5_000_000, "half_bytes = {half_bytes}");
    assert!(full_bytes > half_bytes * 3, "full_bytes = {full_bytes}, half_bytes = {half_bytes}");
}

#[test]
fn ao_uniforms_and_upsample_params_are_16_byte_aligned() {
    assert_eq!(size_of::<AoUniforms>() % 16, 0);
    assert_eq!(size_of::<AoUniforms>(), 112);
    assert_eq!(size_of::<AoUpsampleParams>() % 16, 0);
    assert_eq!(size_of::<AoUpsampleParams>(), 48);

    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    let settings = AoSettings {
        enabled: true,
        half_res: true,
        rays: 24,
        radius: 0.75,
        power: 1.6,
        temporal_alpha: 0.08,
    };
    let uniforms = AoUniforms::new(&camera, 1920, 1080, 7, &settings);
    assert_eq!(uniforms.full_size, [1920, 1080]);
    assert_eq!(uniforms.target_size, [960, 540]);
    assert_eq!(uniforms.rays, 24);
    assert_eq!(uniforms.max_mip, 3);
    assert_eq!(uniforms.frame_index, 7);
    assert_eq!(uniforms.half_res, 1);

    let upsample = AoUpsampleParams::new(1920, 1080, true, &settings);
    assert_eq!(upsample.full_size, [1920, 1080]);
    assert_eq!(upsample.trace_size, [960, 540]);
    assert_eq!(upsample.temporal_alpha, 0.08);
    assert_eq!(upsample.reset, 1);
    assert_eq!(upsample.half_res, 1);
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
fn ao_cvar_presets_set_half_res_and_ray_counts() {
    let cases = [
        (false, true, 16, [960, 540]),
        (true, true, 16, [960, 540]),
        (true, true, 24, [960, 540]),
        (true, false, 32, [1920, 1080]),
    ];
    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    for (enabled, half_res, rays, expected_size) in cases {
        let settings = AoSettings { enabled, half_res, rays, ..AoSettings::default() };
        let uniforms = AoUniforms::new(&camera, 1920, 1080, 0, &settings);
        let upsample = AoUpsampleParams::new(1920, 1080, false, &settings);
        assert_eq!(uniforms.target_size, expected_size);
        assert_eq!(upsample.trace_size, expected_size);
        assert_eq!(uniforms.rays, rays);
        assert_eq!(uniforms.half_res, u32::from(half_res));
        assert_eq!(upsample.half_res, u32::from(half_res));
    }
    let clamped_low =
        AoUniforms::new(&camera, 1920, 1080, 0, &AoSettings { rays: 1, ..AoSettings::default() });
    let clamped_high =
        AoUniforms::new(&camera, 1920, 1080, 0, &AoSettings { rays: 99, ..AoSettings::default() });
    assert_eq!(clamped_low.rays, 8);
    assert_eq!(clamped_high.rays, 32);
}
