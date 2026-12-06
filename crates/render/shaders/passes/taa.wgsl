struct TaaParams {
    width: u32,
    height: u32,
    reset: u32,
    blend_factor: f32,
}

const REC709_LUMA: vec3f = vec3f(0.2126, 0.7152, 0.0722);
const HALF_MAX: f32 = 65504.0;
const VARIANCE_GAMMA: f32 = 1.25;

@group(0) @binding(0) var<uniform> params: TaaParams;
@group(0) @binding(1) var current_color: texture_2d<f32>;
@group(0) @binding(2) var history_color: texture_2d<f32>;
@group(0) @binding(3) var velocity_tex: texture_2d<f32>;
@group(0) @binding(4) var depth_tex: texture_depth_2d;
@group(0) @binding(5) var history_sampler: sampler;
@group(0) @binding(6) var dst_color: texture_storage_2d<rgba16float, write>;

fn luma(color: vec3f) -> f32 {
    return dot(color, REC709_LUMA);
}

fn karis_forward(color: vec3f) -> vec3f {
    return color / (1.0 + max(luma(color), 0.0));
}

fn karis_inverse(color: vec3f) -> vec3f {
    return color / max(1.0 - luma(color), 1e-4);
}

fn rgb_to_ycocg(rgb: vec3f) -> vec3f {
    let y = 0.25 * rgb.r + 0.5 * rgb.g + 0.25 * rgb.b;
    let co = 0.5 * rgb.r - 0.5 * rgb.b;
    let cg = -0.25 * rgb.r + 0.5 * rgb.g - 0.25 * rgb.b;
    return vec3f(y, co, cg);
}

fn ycocg_to_rgb(ycocg: vec3f) -> vec3f {
    let tmp = ycocg.x - ycocg.z;
    return vec3f(tmp + ycocg.y, ycocg.x + ycocg.z, tmp - ycocg.y);
}

fn clip_aabb(aabb_min: vec3f, aabb_max: vec3f, center: vec3f, history: vec3f) -> vec3f {
    let half_extents = max(0.5 * (aabb_max - aabb_min), vec3f(1e-5));
    let offset = history - center;
    let unit = abs(offset / half_extents);
    let max_unit = max(unit.x, max(unit.y, unit.z));
    if max_unit > 1.0 {
        return center + offset / max_unit;
    }
    return history;
}

fn sample_history_catmull_rom(uv: vec2f, dims: vec2f) -> vec3f {
    let inv_dims = 1.0 / dims;
    let sample_pos = uv * dims;
    let tex_pos1 = floor(sample_pos - 0.5) + 0.5;
    let f = sample_pos - tex_pos1;
    let f2 = f * f;
    let f3 = f2 * f;

    let w0 = f2 - 0.5 * (f3 + f);
    let w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    let w3 = 0.5 * (f3 - f2);
    let w2 = 1.0 - w0 - w1 - w3;

    let w12 = w1 + w2;
    let offset12 = w2 / max(w12, vec2f(1e-5));

    let tex_pos0 = (tex_pos1 - 1.0) * inv_dims;
    let tex_pos3 = (tex_pos1 + 2.0) * inv_dims;
    let tex_pos12 = (tex_pos1 + offset12) * inv_dims;

    var result = vec3f(0.0);
    result += textureSampleLevel(history_color, history_sampler, vec2f(tex_pos12.x, tex_pos0.y), 0.0).rgb * (w12.x * w0.y);
    result += textureSampleLevel(history_color, history_sampler, vec2f(tex_pos0.x, tex_pos12.y), 0.0).rgb * (w0.x * w12.y);
    result += textureSampleLevel(history_color, history_sampler, vec2f(tex_pos12.x, tex_pos12.y), 0.0).rgb * (w12.x * w12.y);
    result += textureSampleLevel(history_color, history_sampler, vec2f(tex_pos3.x, tex_pos12.y), 0.0).rgb * (w3.x * w12.y);
    result += textureSampleLevel(history_color, history_sampler, vec2f(tex_pos12.x, tex_pos3.y), 0.0).rgb * (w12.x * w3.y);

    let weight_sum = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    return max(result / max(weight_sum, 1e-5), vec3f(0.0));
}

@compute @workgroup_size(8, 8, 1)
fn cs_taa(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= params.width || id.y >= params.height {
        return;
    }

    let coord = vec2i(id.xy);
    let current = clamp(textureLoad(current_color, coord, 0).rgb, vec3f(0.0), vec3f(HALF_MAX));
    if params.reset != 0u {
        textureStore(dst_color, coord, vec4f(current, 1.0));
        return;
    }

    let max_coord = vec2i(i32(params.width) - 1, i32(params.height) - 1);
    var best_depth = -1.0;
    var best_coord = coord;
    var m1 = vec3f(0.0);
    var m2 = vec3f(0.0);

    for (var dy = -1; dy <= 1; dy = dy + 1) {
        for (var dx = -1; dx <= 1; dx = dx + 1) {
            let sample_coord = clamp(coord + vec2i(dx, dy), vec2i(0), max_coord);
            let sample_depth = textureLoad(depth_tex, sample_coord, 0);
            if sample_depth > best_depth {
                best_depth = sample_depth;
                best_coord = sample_coord;
            }
            let sample_rgb = max(textureLoad(current_color, sample_coord, 0).rgb, vec3f(0.0));
            let sample_ycocg = rgb_to_ycocg(karis_forward(sample_rgb));
            m1 += sample_ycocg;
            m2 += sample_ycocg * sample_ycocg;
        }
    }

    let dims = vec2f(f32(params.width), f32(params.height));
    let uv = (vec2f(id.xy) + vec2f(0.5)) / dims;
    let velocity = textureLoad(velocity_tex, best_coord, 0).xy;
    let prev_uv = uv - velocity;
    if prev_uv.x < 0.0 || prev_uv.x > 1.0 || prev_uv.y < 0.0 || prev_uv.y > 1.0 {
        textureStore(dst_color, coord, vec4f(current, 1.0));
        return;
    }

    let history = sample_history_catmull_rom(prev_uv, dims);
    let mean = m1 / 9.0;
    let variance = max(m2 / 9.0 - mean * mean, vec3f(0.0));
    let stddev = sqrt(variance);
    let clip_min = mean - VARIANCE_GAMMA * stddev;
    let clip_max = mean + VARIANCE_GAMMA * stddev;

    let history_ycocg = rgb_to_ycocg(karis_forward(history));
    let clipped_history_ycocg = clip_aabb(clip_min, clip_max, mean, history_ycocg);
    let clipped_history = ycocg_to_rgb(clipped_history_ycocg);

    let blended = mix(clipped_history, karis_forward(current), params.blend_factor);
    let resolved = clamp(karis_inverse(blended), vec3f(0.0), vec3f(HALF_MAX));
    textureStore(dst_color, coord, vec4f(resolved, 1.0));
}
