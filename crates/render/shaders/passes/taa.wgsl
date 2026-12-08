struct ScalarTaaParams {
    inv_view_projection: mat4x4f,
    prev_view_projection: mat4x4f,
    width: u32,
    height: u32,
    reset: u32,
    blend_alpha: f32,
    near: f32,
    disocclusion_threshold: f32,
    variance_gamma: f32,
    history_clamp: u32,
}

const HISTORY_CLAMP_VARIANCE: u32 = 0u;
const HISTORY_CLAMP_MIN_MAX: u32 = 1u;
const MIN_MAX_MOTION_SCALE: f32 = 100.0;
const MIN_MAX_STILL_NUDGE: f32 = 2.625;
const MIN_MAX_MOVING_NUDGE: f32 = 0.25;

@group(0) @binding(0) var<uniform> params: ScalarTaaParams;
@group(0) @binding(1) var current_value: texture_2d<f32>;
@group(0) @binding(2) var depth_tex: texture_depth_2d;
@group(0) @binding(3) var prev_value: texture_2d<f32>;
@group(0) @binding(4) var prev_depth: texture_2d<f32>;
@group(0) @binding(5) var dst_value: texture_storage_2d<r32float, write>;
@group(0) @binding(6) var dst_depth: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_scalar_taa(@builtin(global_invocation_id) gid: vec3u) {
    if gid.x >= params.width || gid.y >= params.height {
        return;
    }

    let coord = vec2i(gid.xy);
    let z = textureLoad(depth_tex, coord, 0);
    if z <= 0.0 {
        textureStore(dst_value, coord, vec4f(1.0, 0.0, 0.0, 0.0));
        textureStore(dst_depth, coord, vec4f(0.0, 0.0, 0.0, 0.0));
        return;
    }

    let linear_depth = params.near / z;
    textureStore(dst_depth, coord, vec4f(linear_depth, 0.0, 0.0, 0.0));

    let current = textureLoad(current_value, coord, 0).r;
    if params.reset != 0u {
        textureStore(dst_value, coord, vec4f(current, 0.0, 0.0, 0.0));
        return;
    }

    let dims = vec2f(f32(params.width), f32(params.height));
    let uv = (vec2f(gid.xy) + vec2f(0.5)) / dims;
    let ndc = vec2f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let world_h = params.inv_view_projection * vec4f(ndc, z, 1.0);
    let world_pos = world_h.xyz / world_h.w;
    let prev_clip = params.prev_view_projection * vec4f(world_pos, 1.0);
    if prev_clip.w <= 0.0 {
        textureStore(dst_value, coord, vec4f(current, 0.0, 0.0, 0.0));
        return;
    }

    let prev_ndc = prev_clip.xy / prev_clip.w;
    let prev_uv = vec2f(prev_ndc.x * 0.5 + 0.5, 0.5 - prev_ndc.y * 0.5);
    if prev_uv.x < 0.0 || prev_uv.x > 1.0 || prev_uv.y < 0.0 || prev_uv.y > 1.0 {
        textureStore(dst_value, coord, vec4f(current, 0.0, 0.0, 0.0));
        return;
    }

    let max_coord = vec2i(i32(params.width) - 1, i32(params.height) - 1);
    let texel = prev_uv * dims - vec2f(0.5);
    let base_f = floor(texel);
    let base = vec2i(base_f);
    let frac = texel - base_f;

    let reproj_linear = prev_clip.w;
    let depth_denom = max(reproj_linear, 0.1);
    let coords = array<vec2i, 4>(
        clamp(base + vec2i(0, 0), vec2i(0), max_coord),
        clamp(base + vec2i(1, 0), vec2i(0), max_coord),
        clamp(base + vec2i(0, 1), vec2i(0), max_coord),
        clamp(base + vec2i(1, 1), vec2i(0), max_coord),
    );
    let weights = array<f32, 4>(
        (1.0 - frac.x) * (1.0 - frac.y),
        frac.x * (1.0 - frac.y),
        (1.0 - frac.x) * frac.y,
        frac.x * frac.y,
    );

    var history_sum = 0.0;
    var weight_sum = 0.0;
    for (var i = 0u; i < 4u; i = i + 1u) {
        let tap_depth = textureLoad(prev_depth, coords[i], 0).r;
        if tap_depth > 0.0
            && abs(reproj_linear - tap_depth) / depth_denom <= params.disocclusion_threshold
        {
            history_sum += textureLoad(prev_value, coords[i], 0).r * weights[i];
            weight_sum += weights[i];
        }
    }

    if weight_sum <= 1e-5 {
        textureStore(dst_value, coord, vec4f(current, 0.0, 0.0, 0.0));
        return;
    }

    let history = history_sum / weight_sum;

    var history_clamped: f32;
    switch params.history_clamp {
        case HISTORY_CLAMP_MIN_MAX: {
            let motion = saturate(length(prev_uv - uv) * MIN_MAX_MOTION_SCALE);
            history_clamped = min_max_clamp(history, current, coord, max_coord, motion);
        }
        case HISTORY_CLAMP_VARIANCE, default: {
            history_clamped = variance_clamp(history, coord, max_coord);
        }
    }
    let resolved = saturate(mix(history_clamped, current, params.blend_alpha));
    textureStore(dst_value, coord, vec4f(resolved, 0.0, 0.0, 0.0));
}

fn variance_clamp(history: f32, coord: vec2i, max_coord: vec2i) -> f32 {
    var m1 = 0.0;
    var m2 = 0.0;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let sample_coord = clamp(coord + vec2i(dx, dy), vec2i(0), max_coord);
            let s = textureLoad(current_value, sample_coord, 0).r;
            m1 += s;
            m2 += s * s;
        }
    }
    let mu = m1 / 9.0;
    let variance = max(m2 / 9.0 - mu * mu, 0.0);
    let sigma = sqrt(variance);
    let clamp_extent = params.variance_gamma * sigma;
    return clamp(history, mu - clamp_extent, mu + clamp_extent);
}

fn min_max_clamp(
    history: f32,
    current: f32,
    coord: vec2i,
    max_coord: vec2i,
    motion: f32,
) -> f32 {
    var low = current;
    var high = current;
    var sum = 0.0;
    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let sample_coord = clamp(coord + vec2i(dx, dy), vec2i(0), max_coord);
            let s = textureLoad(current_value, sample_coord, 0).r;
            low = min(low, s);
            high = max(high, s);
            sum += s;
        }
    }
    let nudge = mix(MIN_MAX_STILL_NUDGE, MIN_MAX_MOVING_NUDGE, motion) * abs(sum / 9.0 - current);
    return clamp(history, low - nudge, high + nudge);
}
