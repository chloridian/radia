struct GtaoUniforms {
    viewport_size: vec2u,
    viewport_pixel_size: vec2f,

    depth_unpack_consts: vec2f,
    camera_tan_half_fov: vec2f,

    ndc_to_view_mul: vec2f,
    ndc_to_view_add: vec2f,

    ndc_to_view_mul_x_pixel_size: vec2f,
    effect_radius: f32,
    effect_falloff_range: f32,

    radius_multiplier: f32,
    max_mip: u32,
    final_value_power: f32,
    denoise_blur_beta: f32,

    sample_distribution_power: f32,
    thin_occluder_compensation: f32,
    depth_mip_sampling_offset: f32,
    noise_index: u32,
}

const DEPTH_CLAMP_MAX: f32 = 65504.0;
const DEPTH_RANGE_SCALE_FACTOR: f32 = 0.75;

@group(0) @binding(0) var<uniform> params: GtaoUniforms;
@group(0) @binding(1) var src_depth: texture_depth_2d;
@group(0) @binding(2) var point_sampler: sampler;
@group(0) @binding(3) var out_depth0: texture_storage_2d<r32float, write>;
@group(0) @binding(4) var out_depth1: texture_storage_2d<r32float, write>;
@group(0) @binding(5) var out_depth2: texture_storage_2d<r32float, write>;
@group(0) @binding(6) var out_depth3: texture_storage_2d<r32float, write>;
@group(0) @binding(7) var src_mip3: texture_2d<f32>;
@group(0) @binding(8) var out_depth4: texture_storage_2d<r32float, write>;

var<workgroup> g_scratch_depths: array<array<f32, 8>, 8>;

fn xe_gtao_screen_space_to_view_space_depth(screen_depth: f32) -> f32 {
    let denom = params.depth_unpack_consts.y - screen_depth;
    // Infinite reversed-Z maps sky to screen_depth == 0; avoid (-near) / +0.0 == -inf.
    if abs(denom) < 1e-7 {
        return DEPTH_CLAMP_MAX;
    }
    return params.depth_unpack_consts.x / denom;
}

fn xe_gtao_clamp_depth(depth: f32) -> f32 {
    return clamp(depth, 0.0, DEPTH_CLAMP_MAX);
}

fn xe_gtao_depth_mip_filter(depth0: f32, depth1: f32, depth2: f32, depth3: f32) -> f32 {
    let max_depth = max(max(depth0, depth1), max(depth2, depth3));

    let effect_radius = DEPTH_RANGE_SCALE_FACTOR * params.effect_radius * params.radius_multiplier;
    let falloff_range = params.effect_falloff_range * effect_radius;
    let falloff_from = effect_radius * (1.0 - params.effect_falloff_range);
    let falloff_mul = -1.0 / falloff_range;
    let falloff_add = falloff_from / falloff_range + 1.0;

    let weight0 = saturate((max_depth - depth0) * falloff_mul + falloff_add);
    let weight1 = saturate((max_depth - depth1) * falloff_mul + falloff_add);
    let weight2 = saturate((max_depth - depth2) * falloff_mul + falloff_add);
    let weight3 = saturate((max_depth - depth3) * falloff_mul + falloff_add);

    let weight_sum = weight0 + weight1 + weight2 + weight3;
    return (weight0 * depth0 + weight1 * depth1 + weight2 * depth2 + weight3 * depth3) / weight_sum;
}

@compute @workgroup_size(8, 8, 1)
fn cs_prefilter_0_to_3(
    @builtin(global_invocation_id) dispatch_thread_id: vec3u,
    @builtin(local_invocation_id) group_thread_id: vec3u,
) {
    let base_coord = dispatch_thread_id.xy;
    let pix_coord = base_coord * 2u;

    let depths4 = textureGather(
        src_depth,
        point_sampler,
        vec2f(pix_coord) * params.viewport_pixel_size,
        vec2i(1, 1),
    );
    let depth0 = xe_gtao_clamp_depth(xe_gtao_screen_space_to_view_space_depth(depths4.w));
    let depth1 = xe_gtao_clamp_depth(xe_gtao_screen_space_to_view_space_depth(depths4.z));
    let depth2 = xe_gtao_clamp_depth(xe_gtao_screen_space_to_view_space_depth(depths4.x));
    let depth3 = xe_gtao_clamp_depth(xe_gtao_screen_space_to_view_space_depth(depths4.y));

    let mip0_size = params.viewport_size;
    if pix_coord.x < mip0_size.x && pix_coord.y < mip0_size.y {
        textureStore(out_depth0, vec2i(pix_coord), vec4f(depth0, 0.0, 0.0, 0.0));
    }
    if pix_coord.x + 1u < mip0_size.x && pix_coord.y < mip0_size.y {
        textureStore(out_depth0, vec2i(pix_coord + vec2u(1u, 0u)), vec4f(depth1, 0.0, 0.0, 0.0));
    }
    if pix_coord.x < mip0_size.x && pix_coord.y + 1u < mip0_size.y {
        textureStore(out_depth0, vec2i(pix_coord + vec2u(0u, 1u)), vec4f(depth2, 0.0, 0.0, 0.0));
    }
    if pix_coord.x + 1u < mip0_size.x && pix_coord.y + 1u < mip0_size.y {
        textureStore(out_depth0, vec2i(pix_coord + vec2u(1u, 1u)), vec4f(depth3, 0.0, 0.0, 0.0));
    }

    let dm1 = xe_gtao_depth_mip_filter(depth0, depth1, depth2, depth3);
    let mip1_size = max(mip0_size >> vec2u(1u), vec2u(1u));
    if params.max_mip >= 1u && base_coord.x < mip1_size.x && base_coord.y < mip1_size.y {
        textureStore(out_depth1, vec2i(base_coord), vec4f(dm1, 0.0, 0.0, 0.0));
    }
    g_scratch_depths[group_thread_id.x][group_thread_id.y] = dm1;

    workgroupBarrier();

    if all((group_thread_id.xy & vec2u(1u)) == vec2u(0u)) {
        let in_tl = g_scratch_depths[group_thread_id.x + 0u][group_thread_id.y + 0u];
        let in_tr = g_scratch_depths[group_thread_id.x + 1u][group_thread_id.y + 0u];
        let in_bl = g_scratch_depths[group_thread_id.x + 0u][group_thread_id.y + 1u];
        let in_br = g_scratch_depths[group_thread_id.x + 1u][group_thread_id.y + 1u];

        let dm2 = xe_gtao_depth_mip_filter(in_tl, in_tr, in_bl, in_br);
        let mip2_coord = base_coord >> vec2u(1u);
        let mip2_size = max(mip0_size >> vec2u(2u), vec2u(1u));
        if params.max_mip >= 2u && mip2_coord.x < mip2_size.x && mip2_coord.y < mip2_size.y {
            textureStore(out_depth2, vec2i(mip2_coord), vec4f(dm2, 0.0, 0.0, 0.0));
        }
        g_scratch_depths[group_thread_id.x][group_thread_id.y] = dm2;
    }

    workgroupBarrier();

    if all((group_thread_id.xy & vec2u(3u)) == vec2u(0u)) {
        let in_tl = g_scratch_depths[group_thread_id.x + 0u][group_thread_id.y + 0u];
        let in_tr = g_scratch_depths[group_thread_id.x + 2u][group_thread_id.y + 0u];
        let in_bl = g_scratch_depths[group_thread_id.x + 0u][group_thread_id.y + 2u];
        let in_br = g_scratch_depths[group_thread_id.x + 2u][group_thread_id.y + 2u];

        let dm3 = xe_gtao_depth_mip_filter(in_tl, in_tr, in_bl, in_br);
        let mip3_coord = base_coord >> vec2u(2u);
        let mip3_size = max(mip0_size >> vec2u(3u), vec2u(1u));
        if params.max_mip >= 3u && mip3_coord.x < mip3_size.x && mip3_coord.y < mip3_size.y {
            textureStore(out_depth3, vec2i(mip3_coord), vec4f(dm3, 0.0, 0.0, 0.0));
        }
    }
}

@compute @workgroup_size(8, 8, 1)
fn cs_prefilter_mip4(@builtin(global_invocation_id) gid: vec3u) {
    let mip4_size = max(params.viewport_size >> vec2u(4u), vec2u(1u));
    if gid.x >= mip4_size.x || gid.y >= mip4_size.y {
        return;
    }
    let mip3_size = max(params.viewport_size >> vec2u(3u), vec2u(1u));
    let max_coord = vec2i(mip3_size) - vec2i(1, 1);
    let base = vec2i(gid.xy) * 2;

    let d00 = textureLoad(src_mip3, min(base + vec2i(0, 0), max_coord), 0).r;
    let d10 = textureLoad(src_mip3, min(base + vec2i(1, 0), max_coord), 0).r;
    let d01 = textureLoad(src_mip3, min(base + vec2i(0, 1), max_coord), 0).r;
    let d11 = textureLoad(src_mip3, min(base + vec2i(1, 1), max_coord), 0).r;

    let dm4 = xe_gtao_depth_mip_filter(d00, d10, d01, d11);
    textureStore(out_depth4, vec2i(gid.xy), vec4f(dm4, 0.0, 0.0, 0.0));
}
