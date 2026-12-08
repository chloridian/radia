const XE_GTAO_PI: f32 = 3.14159265358979323846;
const XE_GTAO_PI_HALF: f32 = 1.57079632679489661923;
const XE_HILBERT_WIDTH: u32 = 64u;
const SKY_DEPTH_THRESHOLD: f32 = 65500.0;
const SLICE_COUNT: f32 = 3.0;
const STEPS_PER_SLICE: f32 = 3.0;
const PIXEL_TOO_CLOSE_THRESHOLD: f32 = 1.3;
const FP32_DEPTH_BIAS_SCALE: f32 = 0.99999;
const GOLDEN_RATIO_CONJUGATE: f32 = 0.6180339887498948482;
const R2_ALPHA: vec2f = vec2f(0.75487766624669276, 0.56984029099805327);
const MIN_VIEW_NORMAL_DOT: f32 = 0.05;

@group(0) @binding(1) var view_depth: texture_2d<f32>;
@group(0) @binding(2) var point_sampler: sampler;
@group(0) @binding(3) var dst_ao: texture_storage_2d<r32float, write>;
@group(0) @binding(4) var dst_edges: texture_storage_2d<r32uint, write>;
@group(0) @binding(5) var depth_normals: texture_2d<f32>;

fn safe_normalize(v: vec3f, fallback: vec3f) -> vec3f {
    let len_sq = dot(v, v);
    if len_sq > 1e-20 {
        return v * inverseSqrt(len_sq);
    }
    return fallback;
}

// Intel XeGTAO uses positive-Z forward view space (+X right, +Y up, +Z forward) internally.
fn xe_gtao_compute_viewspace_position(screen_pos: vec2f, viewspace_depth: f32) -> vec3f {
    return vec3f(
        (params.ndc_to_view_mul * screen_pos + params.ndc_to_view_add) * viewspace_depth,
        viewspace_depth,
    );
}

fn xe_gtao_calculate_edges(
    center_z: f32,
    left_z: f32,
    right_z: f32,
    top_z: f32,
    bottom_z: f32,
) -> vec4f {
    var edges_lrtb = vec4f(left_z, right_z, top_z, bottom_z) - vec4f(center_z);
    let slope_lr = (edges_lrtb.y - edges_lrtb.x) * 0.5;
    let slope_tb = (edges_lrtb.w - edges_lrtb.z) * 0.5;
    let edges_lrtb_slope_adjusted = edges_lrtb + vec4f(slope_lr, -slope_lr, slope_tb, -slope_tb);
    edges_lrtb = min(abs(edges_lrtb), abs(edges_lrtb_slope_adjusted));
    return saturate(vec4f(1.25) - edges_lrtb / max(center_z * 0.011, 1e-6));
}

fn xe_gtao_pack_edges(edges_lrtb: vec4f) -> u32 {
    let q = vec4u(round(saturate(edges_lrtb) * 2.9));
    return (q.x << 6u) | (q.y << 4u) | (q.z << 2u) | q.w;
}

fn xe_gtao_calculate_normal(
    edges_lrtb: vec4f,
    pix_center_pos: vec3f,
    pix_l_pos: vec3f,
    pix_r_pos: vec3f,
    pix_t_pos: vec3f,
    pix_b_pos: vec3f,
    fallback: vec3f,
) -> vec3f {
    let accepted_normals = saturate(
        vec4f(
            edges_lrtb.x * edges_lrtb.z,
            edges_lrtb.z * edges_lrtb.y,
            edges_lrtb.y * edges_lrtb.w,
            edges_lrtb.w * edges_lrtb.x,
        ) + 0.01,
    );

    let l_dir = normalize(pix_l_pos - pix_center_pos);
    let r_dir = normalize(pix_r_pos - pix_center_pos);
    let t_dir = normalize(pix_t_pos - pix_center_pos);
    let b_dir = normalize(pix_b_pos - pix_center_pos);

    let pixel_normal = accepted_normals.x * cross(l_dir, t_dir)
        + accepted_normals.y * cross(t_dir, r_dir)
        + accepted_normals.z * cross(r_dir, b_dir)
        + accepted_normals.w * cross(b_dir, l_dir);
    return safe_normalize(pixel_normal, fallback);
}

fn prepass_viewspace_normal(encoded: vec3f, view_vec: vec3f) -> vec3f {
    let world_normal = safe_normalize(encoded * 2.0 - 1.0, vec3f(0.0, 1.0, 0.0));
    let normal = safe_normalize(
        vec3f(
            dot(params.view_row0.xyz, world_normal),
            dot(params.view_row1.xyz, world_normal),
            dot(params.view_row2.xyz, world_normal),
        ),
        view_vec,
    );
    let n_dot_v = dot(normal, view_vec);
    if n_dot_v < MIN_VIEW_NORMAL_DOT {
        return safe_normalize(normal + view_vec * (MIN_VIEW_NORMAL_DOT - n_dot_v), view_vec);
    }
    return normal;
}

fn reconstructed_viewspace_normal(
    screen_pos: vec2f,
    center_z: f32,
    neighbour_z_lrtb: vec4f,
    edges_lrtb: vec4f,
    view_vec: vec3f,
) -> vec3f {
    let pixel_size = params.viewport_pixel_size;
    return xe_gtao_calculate_normal(
        edges_lrtb,
        xe_gtao_compute_viewspace_position(screen_pos, center_z),
        xe_gtao_compute_viewspace_position(screen_pos - vec2f(pixel_size.x, 0.0), neighbour_z_lrtb.x),
        xe_gtao_compute_viewspace_position(screen_pos + vec2f(pixel_size.x, 0.0), neighbour_z_lrtb.y),
        xe_gtao_compute_viewspace_position(screen_pos - vec2f(0.0, pixel_size.y), neighbour_z_lrtb.z),
        xe_gtao_compute_viewspace_position(screen_pos + vec2f(0.0, pixel_size.y), neighbour_z_lrtb.w),
        view_vec,
    );
}

fn xe_gtao_fast_sqrt(x: f32) -> f32 {
    return bitcast<f32>(0x1fbd1df5i + (bitcast<i32>(x) >> 1u));
}

fn xe_gtao_fast_acos(in_x: f32) -> f32 {
    let x = min(abs(in_x), 1.0);
    var res = -0.156583 * x + 1.570796;
    res *= xe_gtao_fast_sqrt(max(1.0 - x, 0.0));
    return select(3.141593 - res, res, in_x >= 0.0);
}

fn hilbert_index(pos: vec2u) -> u32 {
    var x = pos.x & (XE_HILBERT_WIDTH - 1u);
    var y = pos.y & (XE_HILBERT_WIDTH - 1u);
    var index = 0u;
    for (var cur_level = XE_HILBERT_WIDTH / 2u; cur_level > 0u; cur_level >>= 1u) {
        let region_x = u32((x & cur_level) > 0u);
        let region_y = u32((y & cur_level) > 0u);
        index += cur_level * cur_level * ((3u * region_x) ^ region_y);
        if region_y == 0u {
            if region_x == 1u {
                x = (XE_HILBERT_WIDTH - 1u) - x;
                y = (XE_HILBERT_WIDTH - 1u) - y;
            }
            let temp = x;
            x = y;
            y = temp;
        }
    }
    return index;
}

fn spatio_temporal_noise(pix_coord: vec2u) -> vec2f {
    let index = hilbert_index(pix_coord) + 288u * (params.noise_index & 63u);
    return fract(vec2f(0.5) + f32(index) * R2_ALPHA);
}

fn xe_gtao_output_working_term(pix_coord: vec2u, visibility: f32) {
    let scaled = saturate(visibility / XE_GTAO_OCCLUSION_TERM_SCALE);
    textureStore(dst_ao, vec2i(pix_coord), vec4f(scaled, 0.0, 0.0, 0.0));
}

@compute @workgroup_size(8, 8, 1)
fn cs_gtao_main(@builtin(global_invocation_id) gid: vec3u) {
    if gid.x >= params.viewport_size.x || gid.y >= params.viewport_size.y {
        return;
    }

    let pix_coord = gid.xy;
    let normalized_screen_pos = (vec2f(pix_coord) + vec2f(0.5)) * params.viewport_pixel_size;
    let gather_uv = vec2f(pix_coord) * params.viewport_pixel_size;

    let values_ul = textureGather(0, view_depth, point_sampler, gather_uv);
    let values_br = textureGather(0, view_depth, point_sampler, gather_uv, vec2i(1, 1));

    var viewspace_z = values_ul.y;
    let pix_lz = values_ul.x;
    let pix_tz = values_ul.z;
    let pix_rz = values_br.z;
    let pix_bz = values_br.x;

    let edges_lrtb = xe_gtao_calculate_edges(viewspace_z, pix_lz, pix_rz, pix_tz, pix_bz);
    textureStore(dst_edges, vec2i(pix_coord), vec4u(xe_gtao_pack_edges(edges_lrtb), 0u, 0u, 0u));

    if viewspace_z >= SKY_DEPTH_THRESHOLD {
        xe_gtao_output_working_term(pix_coord, 1.0);
        return;
    }

    let raw_viewspace_z = viewspace_z;
    viewspace_z *= FP32_DEPTH_BIAS_SCALE;
    let pix_center_pos = xe_gtao_compute_viewspace_position(normalized_screen_pos, viewspace_z);
    let view_vec = normalize(-pix_center_pos);

    let encoded_normal = textureLoad(depth_normals, vec2i(pix_coord), 0);
    var viewspace_normal: vec3f;
    if encoded_normal.a >= 0.5 {
        viewspace_normal = prepass_viewspace_normal(encoded_normal.rgb, view_vec);
    } else {
        viewspace_normal = reconstructed_viewspace_normal(
            normalized_screen_pos,
            raw_viewspace_z,
            vec4f(pix_lz, pix_rz, pix_tz, pix_bz),
            edges_lrtb,
            view_vec,
        );
    }

    let effect_radius = params.effect_radius * params.radius_multiplier;
    let sample_distribution_power = params.sample_distribution_power;
    let thin_occluder_compensation = params.thin_occluder_compensation;
    let falloff_range = params.effect_falloff_range * effect_radius;
    let falloff_from = effect_radius * (1.0 - params.effect_falloff_range);
    let falloff_mul = -1.0 / falloff_range;
    let falloff_add = falloff_from / falloff_range + 1.0;

    let pixel_dir_rb_viewspace_size_at_center_z =
        vec2f(viewspace_z) * params.ndc_to_view_mul_x_pixel_size;
    let screenspace_radius = effect_radius / pixel_dir_rb_viewspace_size_at_center_z.x;

    var visibility = saturate((10.0 - screenspace_radius) / 100.0) * 0.5;
    let min_s = PIXEL_TOO_CLOSE_THRESHOLD / screenspace_radius;

    let local_noise = spatio_temporal_noise(pix_coord);
    let noise_slice = local_noise.x;
    let noise_sample = local_noise.y;
    let max_mip_f = f32(params.max_mip);

    for (var slice = 0.0; slice < SLICE_COUNT; slice += 1.0) {
        let slice_k = (slice + noise_slice) / SLICE_COUNT;
        let phi = slice_k * XE_GTAO_PI;
        let cos_phi = cos(phi);
        let sin_phi = sin(phi);
        let omega = vec2f(cos_phi, -sin_phi) * screenspace_radius;

        let direction_vec = vec3f(cos_phi, sin_phi, 0.0);
        let ortho_direction_vec = direction_vec - dot(direction_vec, view_vec) * view_vec;
        let axis_vec = normalize(cross(ortho_direction_vec, view_vec));
        let projected_normal_vec = viewspace_normal - axis_vec * dot(viewspace_normal, axis_vec);

        let sign_norm = sign(dot(ortho_direction_vec, projected_normal_vec));
        var projected_normal_vec_length = length(projected_normal_vec);
        let cos_norm = saturate(
            dot(projected_normal_vec, view_vec) / max(projected_normal_vec_length, 1e-6),
        );
        let n = sign_norm * xe_gtao_fast_acos(cos_norm);

        let low_horizon_cos0 = cos(n + XE_GTAO_PI_HALF);
        let low_horizon_cos1 = cos(n - XE_GTAO_PI_HALF);
        var horizon_cos0 = low_horizon_cos0;
        var horizon_cos1 = low_horizon_cos1;

        for (var step = 0.0; step < STEPS_PER_SLICE; step += 1.0) {
            let step_base_noise = (slice + step * STEPS_PER_SLICE) * GOLDEN_RATIO_CONJUGATE;
            let step_noise = fract(noise_sample + step_base_noise);

            var s = (step + step_noise) / STEPS_PER_SLICE;
            s = pow(s, sample_distribution_power);
            s += min_s;

            var sample_offset = s * omega;
            let sample_offset_length = length(sample_offset);
            let mip_level = clamp(
                log2(sample_offset_length) - params.depth_mip_sampling_offset,
                0.0,
                max_mip_f,
            );

            sample_offset = round(sample_offset) * params.viewport_pixel_size;

            let sample_screen_pos0 = normalized_screen_pos + sample_offset;
            let sz0 = textureSampleLevel(view_depth, point_sampler, sample_screen_pos0, mip_level).r;
            let sample_pos0 = xe_gtao_compute_viewspace_position(sample_screen_pos0, sz0);

            let sample_screen_pos1 = normalized_screen_pos - sample_offset;
            let sz1 = textureSampleLevel(view_depth, point_sampler, sample_screen_pos1, mip_level).r;
            let sample_pos1 = xe_gtao_compute_viewspace_position(sample_screen_pos1, sz1);

            let sample_delta0 = sample_pos0 - pix_center_pos;
            let sample_delta1 = sample_pos1 - pix_center_pos;
            let sample_dist0 = length(sample_delta0);
            let sample_dist1 = length(sample_delta1);

            let sample_horizon_vec0 = sample_delta0 / max(sample_dist0, 1e-6);
            let sample_horizon_vec1 = sample_delta1 / max(sample_dist1, 1e-6);

            let falloff_base0 = length(
                vec3f(
                    sample_delta0.x,
                    sample_delta0.y,
                    sample_delta0.z * (1.0 + thin_occluder_compensation),
                ),
            );
            let falloff_base1 = length(
                vec3f(
                    sample_delta1.x,
                    sample_delta1.y,
                    sample_delta1.z * (1.0 + thin_occluder_compensation),
                ),
            );
            let weight0 = saturate(falloff_base0 * falloff_mul + falloff_add);
            let weight1 = saturate(falloff_base1 * falloff_mul + falloff_add);

            var shc0 = dot(sample_horizon_vec0, view_vec);
            var shc1 = dot(sample_horizon_vec1, view_vec);

            shc0 = mix(low_horizon_cos0, shc0, weight0);
            shc1 = mix(low_horizon_cos1, shc1, weight1);

            horizon_cos0 = max(horizon_cos0, shc0);
            horizon_cos1 = max(horizon_cos1, shc1);
        }

        projected_normal_vec_length = mix(projected_normal_vec_length, 1.0, 0.05);

        let h0 = -xe_gtao_fast_acos(horizon_cos1);
        let h1 = xe_gtao_fast_acos(horizon_cos0);
        let sin_n = sin(n);
        let iarc0 = (cos_norm + 2.0 * h0 * sin_n - cos(2.0 * h0 - n)) / 4.0;
        let iarc1 = (cos_norm + 2.0 * h1 * sin_n - cos(2.0 * h1 - n)) / 4.0;
        visibility += projected_normal_vec_length * (iarc0 + iarc1);
    }

    visibility /= SLICE_COUNT;
    visibility = pow(max(visibility, 0.0), params.final_value_power);
    visibility = max(0.03, visibility);
    xe_gtao_output_working_term(pix_coord, visibility);
}
