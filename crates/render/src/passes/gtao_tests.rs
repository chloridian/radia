use std::{array, mem, sync::mpsc};

use futures_executor::block_on;
use glam::{Quat, Vec3};

use super::*;
use crate::{
    device::TEXTURE_SLOTS,
    passes::taa::{
        HistoryClamp, LINEAR_DEPTH_FORMAT, ScalarTaaParams, ScalarTaaViews, TAA_HISTORY_FORMAT,
        TAA_WORKGROUP_SIZE, TemporalBlend,
    },
    pipelines::{self, DEPTH, VELOCITY},
    settings::AoTemporalSettings,
    shader::Sources,
};

fn medium_ao() -> AoSettings {
    AoSettings {
        enabled: true,
        slices: 3,
        steps_per_slice: 3,
        radius: 0.7285,
        falloff_range: 0.615,
        power: 2.2,
        sample_distribution_power: 2.0,
        thin_occluder_compensation: 0.0,
        depth_mip_offset: 3.3,
        denoise_blur_beta: 1.2,
        temporal: AoTemporalSettings { alpha: 0.05 },
    }
}

fn hilbert_index(mut x: u32, mut y: u32) -> u32 {
    x &= 63;
    y &= 63;
    let mut index = 0u32;
    let mut s = 32u32;
    while s > 0 {
        let rx = u32::from((x & s) != 0);
        let ry = u32::from((y & s) != 0);
        index += s * s * ((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x = 63 - x;
                y = 63 - y;
            }
            mem::swap(&mut x, &mut y);
        }
        s >>= 1;
    }
    index
}

fn spatio_temporal_noise(x: u32, y: u32, noise_index: u32) -> [f32; 2] {
    let idx = (hilbert_index(x, y) + 288 * (noise_index & 63)) as f32;
    [(0.5 + 0.754_877_7 * idx).fract(), (0.5 + 0.569_840_3 * idx).fract()]
}

#[test]
fn gtao_uniforms_carry_ao_settings_and_projection() {
    assert_eq!(size_of::<GtaoUniforms>() % 16, 0);
    assert_eq!(size_of::<GtaoUniforms>(), 160);

    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    let settings = AoSettings {
        enabled: true,
        slices: 5,
        steps_per_slice: 7,
        radius: 1.25,
        falloff_range: 0.4,
        power: 1.7,
        sample_distribution_power: 2.5,
        thin_occluder_compensation: 0.3,
        depth_mip_offset: 6.5,
        denoise_blur_beta: 2.2,
        temporal: AoTemporalSettings { alpha: 0.2 },
    };
    let uniforms = GtaoUniforms::new(&camera, 1920, 1080, 0, &settings);
    assert_eq!(uniforms.viewport_size, [1920, 1080]);
    assert!((uniforms.viewport_pixel_size[0] - 1.0 / 1920.0).abs() < 1e-8);
    assert!((uniforms.viewport_pixel_size[1] - 1.0 / 1080.0).abs() < 1e-8);
    assert_eq!(uniforms.max_mip, 4);
    assert_eq!(uniforms.depth_unpack_consts, [-Camera::NEAR, 0.0]);
    assert_eq!(uniforms.radius, 1.25);
    assert_eq!(uniforms.falloff_range, 0.4);
    assert_eq!(uniforms.power, 1.7);
    assert_eq!(uniforms.denoise_blur_beta, 2.2);
    assert_eq!(uniforms.sample_distribution_power, 2.5);
    assert_eq!(uniforms.thin_occluder_compensation, 0.3);
    assert_eq!(uniforms.depth_mip_offset, 6.5);
    assert_eq!(uniforms.slice_count, 5);
    assert_eq!(uniforms.steps_per_slice, 7);
    assert_eq!(uniforms.noise_index, 0);

    let sample_z = 3.0_f32;
    let screen_depth = Camera::NEAR / sample_z;
    let unpacked =
        uniforms.depth_unpack_consts[0] / (uniforms.depth_unpack_consts[1] - screen_depth);
    assert!((unpacked - sample_z).abs() < 1e-5, "unpacked = {unpacked}");

    let center_x = 0.5 * uniforms.ndc_to_view_mul[0] + uniforms.ndc_to_view_add[0];
    let center_y = 0.5 * uniforms.ndc_to_view_mul[1] + uniforms.ndc_to_view_add[1];
    assert!(center_x.abs() < 1e-6, "center_x = {center_x}");
    assert!(center_y.abs() < 1e-6, "center_y = {center_y}");

    let tan_y = (30.0_f32.to_radians()).tan();
    let tan_x = tan_y * (1920.0 / 1080.0);
    assert!((uniforms.camera_tan_half_fov[0] - tan_x).abs() < 1e-5);
    assert!((uniforms.camera_tan_half_fov[1] - tan_y).abs() < 1e-5);
    let tr_x = 1.0 * uniforms.ndc_to_view_mul[0] + uniforms.ndc_to_view_add[0];
    let tr_y = 0.0 * uniforms.ndc_to_view_mul[1] + uniforms.ndc_to_view_add[1];
    assert!((tr_x - tan_x).abs() < 1e-5, "tr_x = {tr_x}, expected {tan_x}");
    assert!((tr_y - tan_y).abs() < 1e-5, "tr_y = {tr_y}, expected {tan_y}");

    let expected_px_x = uniforms.ndc_to_view_mul[0] * uniforms.viewport_pixel_size[0];
    let expected_px_y = uniforms.ndc_to_view_mul[1] * uniforms.viewport_pixel_size[1];
    assert!((uniforms.ndc_to_view_mul_x_pixel_size[0] - expected_px_x).abs() < 1e-8);
    assert!((uniforms.ndc_to_view_mul_x_pixel_size[1] - expected_px_y).abs() < 1e-8);
}

#[test]
fn xe_gtao_view_rows_map_world_normals_into_positive_z_forward_view_space() {
    let to_view = |rotation: Quat, normal: Vec3| {
        let rows = xe_gtao_view_rows(rotation);
        Vec3::new(
            Vec3::from_slice(&rows[0]).dot(normal),
            Vec3::from_slice(&rows[1]).dot(normal),
            Vec3::from_slice(&rows[2]).dot(normal),
        )
    };
    let identity = Quat::IDENTITY;
    assert!(to_view(identity, Vec3::X).abs_diff_eq(Vec3::X, 1e-6));
    assert!(to_view(identity, Vec3::Y).abs_diff_eq(Vec3::Y, 1e-6));
    assert!(to_view(identity, Vec3::Z).abs_diff_eq(Vec3::NEG_Z, 1e-6));

    let rotation = Quat::from_euler(glam::EulerRot::YXZ, 0.9, -0.3, 0.1);
    let forward = rotation * Vec3::NEG_Z;
    let facing = to_view(rotation, -forward);
    assert!(facing.abs_diff_eq(Vec3::NEG_Z, 1e-5), "facing = {facing}");

    let up = to_view(rotation, rotation * Vec3::Y);
    assert!(up.abs_diff_eq(Vec3::Y, 1e-5), "up = {up}");
    for row in xe_gtao_view_rows(rotation) {
        assert_eq!(row[3], 0.0);
        assert!((Vec3::from_slice(&row).length() - 1.0).abs() < 1e-5);
    }
}

#[test]
fn hilbert_curve_is_bijection_with_unit_steps_and_bounded_r2_noise() {
    let mut coords = vec![(0u32, 0u32); 64 * 64];
    let mut seen = vec![false; 64 * 64];
    for y in 0..64 {
        for x in 0..64 {
            let idx = hilbert_index(x, y) as usize;
            assert!(idx < 4096);
            assert!(!seen[idx], "duplicate hilbert index {idx} at ({x}, {y})");
            seen[idx] = true;
            coords[idx] = (x, y);

            let noise = spatio_temporal_noise(x, y, 0);
            assert!((0.0..1.0).contains(&noise[0]), "noise[0] out of range: {}", noise[0]);
            assert!((0.0..1.0).contains(&noise[1]), "noise[1] out of range: {}", noise[1]);
        }
    }
    for pair in coords.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let dist = x0.abs_diff(x1) + y0.abs_diff(y1);
        assert_eq!(dist, 1, "non-adjacent step from ({x0},{y0}) to ({x1},{y1})");
    }
}

#[test]
fn gtao_mip_count_and_budget_scale_with_resolution() {
    let cases = [(1, 1, 1), (4, 4, 3), (16, 16, 5), (1920, 1080, 5), (3840, 2160, 5)];
    for (width, height, expected_mips) in cases {
        assert_eq!(gtao_mip_count(width, height), expected_mips, "{width}x{height}");
    }
    assert_eq!(gtao_mip_size(1920, 1080, 0), (1920, 1080));
    assert_eq!(gtao_mip_size(1920, 1080, 1), (960, 540));
    assert_eq!(gtao_mip_size(1920, 1080, 4), (120, 67));

    let bytes_1080p = gtao_targets_bytes(1920, 1080);
    assert!(bytes_1080p > 35_000_000 && bytes_1080p < 37_000_000, "bytes_1080p = {bytes_1080p}");
}

#[test]
fn gtao_uniforms_cycles_noise_index_modulo_64() {
    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    for frame in 0..130u32 {
        let uniforms = GtaoUniforms::new(&camera, 1280, 720, frame, &medium_ao());
        assert_eq!(uniforms.noise_index, frame % 64, "frame {frame}");
    }
    assert_eq!(GtaoUniforms::new(&camera, 1280, 720, u32::MAX, &medium_ao()).noise_index, 63);
    let sample0 = spatio_temporal_noise(17, 29, 0);
    let sample1 = spatio_temporal_noise(17, 29, 1);
    let sample64 = spatio_temporal_noise(17, 29, 64);
    assert_ne!(sample0, sample1);
    assert_eq!(sample0, sample64);
}

#[test]
fn gtao_taa_resets_on_camera_jump_resize_and_reenable() {
    let base = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 1.0 };
    let small_move = Camera { position: Vec3::new(0.25, 0.0, 0.0), ..base };
    let flipped_sign = Camera { rotation: -base.rotation, ..base };
    let big_move = Camera { position: Vec3::new(2.5, 0.0, 0.0), ..base };
    let big_turn = Camera { rotation: Quat::from_rotation_y(1.0), ..base };

    let steady = GtaoTaaResetState {
        history_recreated: false,
        history_needs_reset: false,
        prev_active: true,
        prev_camera: Some(&base),
        camera: &small_move,
    };
    assert!(!should_reset_gtao_taa(&steady));
    assert!(!should_reset_gtao_taa(&GtaoTaaResetState { camera: &flipped_sign, ..steady }));

    assert!(should_reset_gtao_taa(&GtaoTaaResetState { history_recreated: true, ..steady }));
    assert!(should_reset_gtao_taa(&GtaoTaaResetState { history_needs_reset: true, ..steady }));
    assert!(should_reset_gtao_taa(&GtaoTaaResetState { prev_active: false, ..steady }));
    assert!(should_reset_gtao_taa(&GtaoTaaResetState { prev_camera: None, ..steady }));
    assert!(should_reset_gtao_taa(&GtaoTaaResetState { camera: &big_move, ..steady }));
    assert!(should_reset_gtao_taa(&GtaoTaaResetState { camera: &big_turn, ..steady }));
}

#[test]
#[ignore = "needs a GPU"]
fn gtao_compute_pipeline_occludes_corner_and_preserves_flat_plane_and_sky() {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::VULKAN | wgpu::Backends::METAL;
    let instance = wgpu::Instance::new(descriptor);
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("no Vulkan or Metal GPU adapter found");
    let required_features = wgpu::Features::TEXTURE_BINDING_ARRAY
        | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
        | wgpu::Features::TEXTURE_COMPRESSION_BC
        | wgpu::Features::INDIRECT_FIRST_INSTANCE;
    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("gtao test"),
        required_features,
        required_limits: wgpu::Limits {
            max_binding_array_elements_per_shader_stage: TEXTURE_SLOTS,
            ..wgpu::Limits::default()
        },
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .expect("requesting a GPU device failed");

    let layouts = Layouts::new(&device);
    let sources = Sources::load().expect("loading shader sources failed");
    let pipelines = pipelines::build(&device, &layouts, false, &sources, None)
        .expect("building render and GTAO pipelines failed");

    const WIDTH: u32 = 64;
    const HEIGHT: u32 = 64;
    const FRAMES: u32 = 4;
    let camera =
        Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
    let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gtao test uniforms"),
        size: size_of::<GtaoUniforms>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let taa_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gtao test taa uniforms"),
        size: size_of::<ScalarTaaParams>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let point_sampler = create_point_clamp_sampler(&device);

    let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gtao test depth"),
        size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let seed_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("gtao test seed depth"),
        source: wgpu::ShaderSource::Wgsl(
            "
@vertex
fn vs(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4f {
let pos = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
return vec4f(pos[idx], 0.0, 1.0);
}
@fragment
fn fs(@builtin(position) pos: vec4f) -> @builtin(frag_depth) f32 {
if pos.y < 8.0 {
    return 0.0;
}
var d = 3.0;
if pos.x >= 32.0 {
    d = max(3.0 - (pos.x - 32.0) * 0.25, 2.3);
}
return 0.05 / d;
}
"
            .into(),
        ),
    });
    let seed_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("gtao test seed depth"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &seed_shader,
            entry_point: Some("vs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &seed_shader,
            entry_point: Some("fs"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[],
        }),
        multiview_mask: None,
        cache: None,
    });

    let mips = gtao_mip_count(WIDTH, HEIGHT);
    let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
    let view_depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gtao test view depth"),
        size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        mip_level_count: mips,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: GTAO_DEPTH_FORMAT,
        usage,
        view_formats: &[],
    });
    let ao_term = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gtao test ao"),
        size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: GTAO_AO_FORMAT,
        usage,
        view_formats: &[],
    });
    let ao_denoised = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gtao test denoised"),
        size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: GTAO_AO_FORMAT,
        usage,
        view_formats: &[],
    });
    let edges = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gtao test edges"),
        size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: GTAO_EDGES_FORMAT,
        usage,
        view_formats: &[],
    });
    let history_usage = usage | wgpu::TextureUsages::COPY_SRC;
    let make_history = |label, format| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: history_usage,
            view_formats: &[],
        })
    };
    let ao_history = [
        make_history("gtao test history 0", TAA_HISTORY_FORMAT),
        make_history("gtao test history 1", TAA_HISTORY_FORMAT),
    ];
    let depth_history = [
        make_history("gtao test depth history 0", LINEAR_DEPTH_FORMAT),
        make_history("gtao test depth history 1", LINEAR_DEPTH_FORMAT),
    ];
    let velocity = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gtao test velocity"),
        size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: VELOCITY,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let velocity_view = velocity.create_view(&wgpu::TextureViewDescriptor::default());
    let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("gtao test linear sampler"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..wgpu::SamplerDescriptor::default()
    });
    let ao_history_views: [wgpu::TextureView; 2] = array::from_fn(|index| {
        ao_history[index].create_view(&wgpu::TextureViewDescriptor::default())
    });
    let depth_history_views: [wgpu::TextureView; 2] = array::from_fn(|index| {
        depth_history[index].create_view(&wgpu::TextureViewDescriptor::default())
    });
    let mip_views: Vec<wgpu::TextureView> = (0..mips)
        .map(|level| {
            view_depth.create_view(&wgpu::TextureViewDescriptor {
                format: Some(GTAO_DEPTH_FORMAT),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_mip_level: level,
                mip_level_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        })
        .collect();
    let prefilter_0_to_3_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gtao test prefilter 0..3"),
        layout: &layouts.gtao_prefilter_0_to_3,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&depth_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&point_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&mip_views[0]),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&mip_views[1]),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(&mip_views[2]),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::TextureView(&mip_views[3]),
            },
        ],
    });
    let prefilter_mip4_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gtao test prefilter mip4"),
        layout: &layouts.gtao_prefilter_mip4,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::TextureView(&mip_views[3]),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: wgpu::BindingResource::TextureView(&mip_views[4]),
            },
        ],
    });
    let (mip4_w, mip4_h) = gtao_mip_size(WIDTH, HEIGHT, 4);
    let view_depth_full = view_depth.create_view(&wgpu::TextureViewDescriptor::default());
    let ao_term_view = ao_term.create_view(&wgpu::TextureViewDescriptor::default());
    let ao_denoised_view = ao_denoised.create_view(&wgpu::TextureViewDescriptor::default());
    let edges_view = edges.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_normals = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gtao test depth normals"),
        size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: pipelines::DEPTH_NORMALS,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let camera_facing_normal: u32 = 512 | (512 << 10) | (1023 << 20) | (3 << 30);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &depth_normals,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        bytemuck::cast_slice(&vec![camera_facing_normal; (WIDTH * HEIGHT) as usize]),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(WIDTH * 4),
            rows_per_image: Some(HEIGHT),
        },
        wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
    );
    let depth_normals_view = depth_normals.create_view(&wgpu::TextureViewDescriptor::default());
    let main_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gtao test main"),
        layout: &layouts.gtao_main,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&view_depth_full),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(&point_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&ao_term_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&edges_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(&depth_normals_view),
            },
        ],
    });
    let denoise_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gtao test denoise"),
        layout: &layouts.gtao_denoise,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&ao_term_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&edges_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(&point_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(&ao_denoised_view),
            },
        ],
    });
    let taa_groups: [wgpu::BindGroup; 2] = array::from_fn(|write_index| {
        let prev_index = 1 - write_index;
        ScalarTaaViews {
            current: &ao_denoised_view,
            depth: &depth_view,
            velocity: &velocity_view,
            prev_value: &ao_history_views[prev_index],
            prev_depth: &depth_history_views[prev_index],
            linear_sampler: &linear_sampler,
            curr_value: &ao_history_views[write_index],
            curr_depth: &depth_history_views[write_index],
        }
        .create_bind_group(
            &device,
            "gtao test taa",
            &layouts.scalar_taa,
            &taa_uniform_buffer,
        )
    });

    let readback_row_bytes = (WIDTH * 2).div_ceil(256) * 256;
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gtao test readback"),
        size: u64::from(readback_row_bytes * HEIGHT),
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    for frame in 0..FRAMES {
        let write_index = (frame as usize) % 2;
        let uniforms = GtaoUniforms::new(&camera, WIDTH, HEIGHT, frame, &medium_ao());
        let taa_params = ScalarTaaParams::new(
            WIDTH,
            HEIGHT,
            frame == 0,
            true,
            TemporalBlend { alpha: medium_ao().temporal.alpha, clamp: HistoryClamp::MinMax },
        );
        queue.write_buffer(&uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
        queue.write_buffer(&taa_uniform_buffer, 0, bytemuck::bytes_of(&taa_params));

        let mut encoder =
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gtao") });
        if frame == 0 {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gtao test seed depth"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&seed_pipeline);
            pass.draw(0..3, 0..1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipelines.gtao_prefilter_0_to_3);
            pass.set_bind_group(0, &prefilter_0_to_3_group, &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(GTAO_PREFILTER_TILE_SIZE),
                HEIGHT.div_ceil(GTAO_PREFILTER_TILE_SIZE),
                1,
            );
            pass.set_pipeline(&pipelines.gtao_prefilter_mip4);
            pass.set_bind_group(0, &prefilter_mip4_group, &[]);
            pass.dispatch_workgroups(
                mip4_w.div_ceil(GTAO_WORKGROUP_SIZE),
                mip4_h.div_ceil(GTAO_WORKGROUP_SIZE),
                1,
            );
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipelines.gtao_main);
            pass.set_bind_group(0, &main_group, &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(GTAO_WORKGROUP_SIZE),
                HEIGHT.div_ceil(GTAO_WORKGROUP_SIZE),
                1,
            );
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipelines.gtao_denoise_final);
            pass.set_bind_group(0, &denoise_group, &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(GTAO_DENOISE_TILE_WIDTH),
                HEIGHT.div_ceil(GTAO_WORKGROUP_SIZE),
                1,
            );
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipelines.scalar_taa);
            pass.set_bind_group(0, &taa_groups[write_index], &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(TAA_WORKGROUP_SIZE),
                HEIGHT.div_ceil(TAA_WORKGROUP_SIZE),
                1,
            );
        }
        if frame + 1 == FRAMES {
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: &ao_history[write_index],
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(readback_row_bytes),
                        rows_per_image: Some(HEIGHT),
                    },
                },
                wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
            );
        }
        queue.submit([encoder.finish()]);
    }

    let slice = readback.slice(..);
    let (sender, receiver) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        sender.send(result).expect("map receiver dropped");
    });
    device
        .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
        .expect("polling GPU device failed");
    receiver.recv().expect("map callback dropped").expect("mapping readback failed");

    let view = slice.get_mapped_range().expect("getting mapped range failed");
    let mut ao = Vec::with_capacity((WIDTH * HEIGHT) as usize);
    for y in 0..HEIGHT {
        let row_start = (y * readback_row_bytes) as usize;
        for x in 0..WIDTH {
            let offset = row_start + (x * 2) as usize;
            ao.push(f32::from(view[offset]) / 255.0);
        }
    }
    for (idx, &val) in ao.iter().enumerate() {
        assert!(val.is_finite() && (0.0..=1.0).contains(&val), "pixel {idx} invalid AO: {val}");
    }
    let sky_ao = ao[(2 * WIDTH + 10) as usize];
    let flat_ao = ao[(36 * WIDTH + 8) as usize];
    let corner_ao = ao[(36 * WIDTH + 31) as usize];
    assert!((sky_ao - 1.0).abs() < 1e-4, "sky AO should be 1.0, got {sky_ao}");
    assert!(flat_ao > 0.95, "flat plane AO should be near 1.0, got {flat_ao}");
    assert!(
        corner_ao < flat_ao - 0.1,
        "concave corner AO ({corner_ao}) should be noticeably occluded vs flat ({flat_ao})"
    );
}
