struct ContactShadowParams {
    light_projection: vec4f,
    inv_depth_texture_size: vec2f,
    near: f32,
    surface_thickness: f32,
    bilinear_threshold: f32,
    shadow_contrast: f32,
    wave_offset: vec2i,
    light_xy: vec2i,
    width: u32,
    height: u32,
    steps: u32,
    temporal_frame: u32,
    dispatch_mode: u32,
    _pad: u32,
}

const WAVE_SIZE: u32 = 64u;
const EXTRA_SAMPLES: u32 = 16u;
const MAX_DISTANCE: f32 = 35.0;

@group(0) @binding(0) var<uniform> params: ContactShadowParams;
@group(0) @binding(1) var depth_tex: texture_depth_2d;
@group(0) @binding(2) var dst_mask: texture_storage_2d<r32float, write>;

var<workgroup> depth_cache: array<f32, 80>;

fn scanline_pixel(wg: vec2u, step_index: i32) -> vec2i {
    let step_f = f32(step_index);
    if params.dispatch_mode == 0u {
        let x_start = params.wave_offset.x + i32(wg.x) * i32(WAVE_SIZE);
        let y0 = params.wave_offset.y + i32(wg.y);
        let dist = max(params.light_xy.x - x_start, 1);
        let slope = clamp(f32(params.light_xy.y - y0) / f32(dist), -2.0, 2.0);
        return vec2i(x_start + step_index, y0 + i32(round(slope * step_f)));
    }
    if params.dispatch_mode == 1u {
        let x_start = params.wave_offset.x - i32(wg.x) * i32(WAVE_SIZE);
        let y0 = params.wave_offset.y + i32(wg.y);
        let dist = max(x_start - params.light_xy.x, 0);
        let slope = select(0.0, clamp(f32(params.light_xy.y - y0) / f32(max(dist, 1)), -2.0, 2.0), dist > 0);
        return vec2i(x_start - step_index, y0 + i32(round(slope * step_f)));
    }
    if params.dispatch_mode == 2u {
        let y_start = params.wave_offset.y + i32(wg.x) * i32(WAVE_SIZE);
        let x0 = params.wave_offset.x + i32(wg.y);
        let dist = max(params.light_xy.y - y_start, 1);
        let slope = clamp(f32(params.light_xy.x - x0) / f32(dist), -2.0, 2.0);
        return vec2i(x0 + i32(round(slope * step_f)), y_start + step_index);
    }
    let y_start = params.wave_offset.y - i32(wg.x) * i32(WAVE_SIZE);
    let x0 = params.wave_offset.x + i32(wg.y);
    let dist = max(y_start - params.light_xy.y, 1);
    let slope = clamp(f32(params.light_xy.x - x0) / f32(dist), -2.0, 2.0);
    return vec2i(x0 + i32(round(slope * step_f)), y_start - step_index);
}

fn in_wedge(coord: vec2i) -> bool {
    let dx = params.light_xy.x - coord.x;
    let dy = params.light_xy.y - coord.y;
    if params.dispatch_mode == 0u {
        return dx > 0 && abs(dy) <= dx;
    }
    if params.dispatch_mode == 1u {
        return dx <= 0 && abs(dy) <= -dx;
    }
    if params.dispatch_mode == 2u {
        return dy > 0 && abs(dx) < dy;
    }
    return dy < 0 && abs(dx) < -dy;
}

fn load_depth_safe(coord: vec2i) -> f32 {
    if coord.x < 0 || coord.y < 0 || coord.x >= i32(params.width) || coord.y >= i32(params.height) {
        return 0.0;
    }
    return textureLoad(depth_tex, coord, 0);
}

@compute @workgroup_size(64, 1, 1)
fn cs_contact_shadows(
    @builtin(workgroup_id) wg: vec3u,
    @builtin(local_invocation_index) tid: u32,
) {
    let march_inward = params.light_projection.w >= 0.0;
    let march_dir = select(-1, 1, march_inward);
    let cache_base = select(EXTRA_SAMPLES, 0u, march_inward);

    let coord = scanline_pixel(wg.xy, i32(tid));
    depth_cache[cache_base + tid] = load_depth_safe(coord);

    if tid < EXTRA_SAMPLES {
        let extra_step = select(i32(tid) - i32(EXTRA_SAMPLES), i32(WAVE_SIZE + tid), march_inward);
        let extra_slot = select(tid, WAVE_SIZE + tid, march_inward);
        depth_cache[extra_slot] = load_depth_safe(scanline_pixel(wg.xy, extra_step));
    }

    workgroupBarrier();

    if coord.x < 0 || coord.y < 0 || coord.x >= i32(params.width) || coord.y >= i32(params.height) {
        return;
    }
    if !in_wedge(coord) {
        return;
    }

    let surface_z = depth_cache[cache_base + tid];
    if surface_z <= 0.0 {
        textureStore(dst_mask, coord, vec4f(1.0, 0.0, 0.0, 0.0));
        return;
    }

    let surface_linear = params.near / surface_z;
    if surface_linear >= MAX_DISTANCE {
        textureStore(dst_mask, coord, vec4f(1.0, 0.0, 0.0, 0.0));
        return;
    }

    let is_x_major = params.dispatch_mode < 2u;
    let origin_uv = (vec2f(coord) + vec2f(0.5)) * params.inv_depth_texture_size;
    let origin_ndc = vec2f(origin_uv.x * 2.0 - 1.0, 1.0 - origin_uv.y * 2.0);
    let light_major = select(params.light_projection.y, params.light_projection.x, is_x_major);
    let origin_major = select(origin_ndc.y, origin_ndc.x, is_x_major);
    let light_w = params.light_projection.w;
    let numer = light_major - origin_major * light_w;

    let steps = min(params.steps, EXTRA_SAMPLES);
    let inv_steps = 1.0 / f32(max(steps, 1u));
    let soft_frac = clamp(params.bilinear_threshold, 0.01, 0.49);

    var occlusion = 0.0;
    for (var k = 1u; k <= steps; k = k + 1u) {
        let sample_step = i32(tid) + march_dir * i32(k);
        let cache_idx = u32(i32(cache_base) + sample_step);
        let scene_z = depth_cache[cache_idx];
        if scene_z <= 0.0 {
            continue;
        }

        let sample_coord = scanline_pixel(wg.xy, sample_step);
        let sample_uv = (vec2f(sample_coord) + vec2f(0.5)) * params.inv_depth_texture_size;
        if sample_uv.x < 0.0 || sample_uv.x > 1.0 || sample_uv.y < 0.0 || sample_uv.y > 1.0 {
            break;
        }

        var ray_linear = surface_linear;
        if light_w != 0.0 {
            let sample_ndc = vec2f(sample_uv.x * 2.0 - 1.0, 1.0 - sample_uv.y * 2.0);
            let sample_major = select(sample_ndc.y, sample_ndc.x, is_x_major);
            let denom = light_major - sample_major * light_w;
            if numer * denom <= 0.0 || abs(denom) < 1e-6 {
                break;
            }
            ray_linear = surface_linear * (numer / denom);
        }
        if ray_linear <= params.near {
            break;
        }

        let scene_linear = params.near / scene_z;
        let delta = ray_linear - scene_linear;
        let bias = clamp(ray_linear * 0.0015, 0.003, 0.02);
        let thickness = clamp(ray_linear * params.surface_thickness, 0.012, 0.065);
        if delta > bias && delta < thickness {
            let entry = smoothstep(bias, bias + thickness * soft_frac, delta);
            let exit = 1.0 - smoothstep(thickness * (1.0 - soft_frac), thickness, delta);
            let end_fade = 1.0 - smoothstep(0.45, 1.0, f32(k) * inv_steps);
            let edge_dist = min(min(sample_uv.x, 1.0 - sample_uv.x), min(sample_uv.y, 1.0 - sample_uv.y));
            let edge_fade = smoothstep(0.0, 0.05, edge_dist);
            occlusion = max(occlusion, entry * exit * end_fade * edge_fade);
            if occlusion >= 0.99 {
                break;
            }
        }
    }

    let dist_fade = 1.0 - smoothstep(25.0, MAX_DISTANCE, surface_linear);
    let visibility = saturate(1.0 - occlusion * params.shadow_contrast * dist_fade);
    textureStore(dst_mask, coord, vec4f(visibility, 0.0, 0.0, 0.0));
}
