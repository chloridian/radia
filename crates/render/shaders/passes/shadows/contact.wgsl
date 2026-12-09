struct ContactShadowParams {
    light_coordinate: vec4f,
    inv_depth_texture_size: vec2f,
    wave_offset: vec2i,
    surface_thickness: f32,
    bilinear_threshold: f32,
    shadow_contrast: f32,
    near_depth_value: f32,
    far_depth_value: f32,
    width: u32,
    height: u32,
    sample_count: u32,
    opacity: f32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

struct WavefrontExtents {
    xy_delta: vec2f,
    pixel_xy: vec2f,
    pixel_distance: f32,
    x_axis_major: bool,
}

const WAVE_SIZE: u32 = 64u;
const MAX_SAMPLE_COUNT: u32 = 188u;
const HARD_SHADOW_SAMPLES: u32 = 4u;
const FADE_OUT_SAMPLES: u32 = 8u;
const READ_COUNT: u32 = MAX_SAMPLE_COUNT / WAVE_SIZE + 2u;

@group(0) @binding(0) var<uniform> params: ContactShadowParams;
@group(0) @binding(1) var depth_tex: texture_depth_2d;
@group(0) @binding(2) var dst_mask: texture_storage_2d<r32float, write>;

var<workgroup> depth_data: array<f32, READ_COUNT * WAVE_SIZE>;
var<workgroup> group_has_shaded_pixel: atomic<u32>;

fn is_inside(coord: vec2i) -> bool {
    return all(coord >= vec2i(0)) && all(coord < vec2i(i32(params.width), i32(params.height)));
}

fn load_depth_border(coord: vec2i) -> f32 {
    if !is_inside(coord) {
        return params.far_depth_value;
    }
    return textureLoad(depth_tex, coord, 0);
}

fn store_unshadowed(coord: vec2i) {
    if is_inside(coord) {
        textureStore(dst_mask, coord, vec4f(1.0, 0.0, 0.0, 0.0));
    }
}

fn load_depth_quad(index: u32) -> vec4f {
    return vec4f(
        depth_data[index],
        depth_data[index + 1u],
        depth_data[index + 2u],
        depth_data[index + 3u],
    );
}

fn rotate_lanes(value: vec4f, rotation: u32) -> vec4f {
    switch rotation {
        case 1u: {
            return value.wxyz;
        }
        case 2u: {
            return value.zwxy;
        }
        case 3u: {
            return value.yzwx;
        }
        default: {
            return value;
        }
    }
}

fn compute_wavefront_extents(wg: vec3i, tid: u32) -> WavefrontExtents {
    let xy = wg.yz * i32(WAVE_SIZE) + params.wave_offset;

    let light_xy = floor(params.light_coordinate.xy) + vec2f(0.5);
    let light_xy_fraction = params.light_coordinate.xy - light_xy;
    let reverse_direction = params.light_coordinate.w > 0.0;

    let sign_xy = sign(xy);
    let horizontal = abs(xy.x + sign_xy.y) < abs(xy.y - sign_xy.x);

    let axis = select(vec2i(0, -sign_xy.x), vec2i(sign_xy.y, 0), horizontal);

    let stepped_xy = axis * wg.x + xy;
    let xy_f = vec2f(stepped_xy);

    let x_axis_major = abs(xy_f.x) > abs(xy_f.y);
    let major_axis = select(xy_f.y, xy_f.x, x_axis_major);

    let major_axis_start = abs(major_axis);
    let major_axis_end = major_axis_start - f32(WAVE_SIZE);

    var ma_light_frac = select(light_xy_fraction.y, light_xy_fraction.x, x_axis_major);
    ma_light_frac = select(ma_light_frac, -ma_light_frac, major_axis > 0.0);

    let start_xy = xy_f + light_xy;
    let end_xy = mix(
        params.light_coordinate.xy,
        start_xy,
        (major_axis_end + ma_light_frac) / (major_axis_start + ma_light_frac),
    );

    let xy_delta = start_xy - end_xy;

    let thread_step = f32(tid ^ select(WAVE_SIZE - 1u, 0u, reverse_direction));
    let pixel_xy = mix(start_xy, end_xy, thread_step / f32(WAVE_SIZE));
    let pixel_distance = major_axis_start - thread_step + ma_light_frac;

    return WavefrontExtents(xy_delta, pixel_xy, pixel_distance, x_axis_major);
}

@compute @workgroup_size(64, 1, 1)
fn cs_contact_shadows(
    @builtin(workgroup_id) wg: vec3u,
    @builtin(local_invocation_index) tid: u32,
) {
    let ext = compute_wavefront_extents(vec3i(wg), tid);
    let xy_delta = ext.xy_delta;
    var pixel_xy = ext.pixel_xy;
    let pixel_distance = ext.pixel_distance;
    let x_axis_major = ext.x_axis_major;

    var sampling_depth: array<f32, READ_COUNT>;
    var shadowing_depth: array<f32, READ_COUNT>;
    var depth_thickness_scale: array<f32, READ_COUNT>;
    var sample_distance: array<f32, READ_COUNT>;

    let direction = -params.light_coordinate.w;
    let z_sign = select(1.0, -1.0, params.near_depth_value > params.far_depth_value);

    let write_xy = floor(pixel_xy);
    let sample_count =
        clamp(params.sample_count, HARD_SHADOW_SAMPLES + FADE_OUT_SAMPLES + 1u, MAX_SAMPLE_COUNT);
    let read_count = sample_count / WAVE_SIZE + 2u;

    for (var i = 0u; i < read_count; i = i + 1u) {
        let read_coord = vec2i(floor(pixel_xy));
        let minor_axis = select(pixel_xy.x, pixel_xy.y, x_axis_major);
        let bilinear = fract(minor_axis) - 0.5;
        let bias = select(-1, 1, bilinear > 0.0);
        let offset_xy = select(vec2i(bias, 0), vec2i(0, bias), x_axis_major);

        let depth_x = load_depth_border(read_coord);
        let depth_y = load_depth_border(read_coord + offset_xy);

        depth_thickness_scale[i] = abs(params.far_depth_value - depth_x);

        let depth_opposite = load_depth_border(read_coord - offset_xy);
        let step_toward = depth_y - depth_x;
        let step_away = depth_opposite - depth_x;
        let surface_step = min(abs(step_toward), abs(step_away));
        let use_point_filter = step_toward * step_away > 0.0
            && surface_step > depth_thickness_scale[i] * params.bilinear_threshold;

        sampling_depth[i] = depth_x;
        let shadow_depth = depth_x + surface_step * z_sign;
        shadowing_depth[i] = select(shadow_depth, depth_x, use_point_filter);

        sample_distance[i] = pixel_distance + f32(WAVE_SIZE * i) * direction;

        pixel_xy += xy_delta * direction;
    }

    let write_coord = vec2i(write_xy);
    let skip_pixel = sampling_depth[0] <= params.far_depth_value
        || sampling_depth[0] >= params.near_depth_value
        || depth_thickness_scale[0] <= 1e-7;
    if !skip_pixel {
        atomicStore(&group_has_shaded_pixel, 1u);
    }
    if workgroupUniformLoad(&group_has_shaded_pixel) == 0u {
        store_unshadowed(write_coord);
        return;
    }

    for (var i = 0u; i < read_count; i = i + 1u) {
        var stored_depth = (shadowing_depth[i] - params.light_coordinate.z) / sample_distance[i];
        if i != 0u {
            stored_depth = select(1e10, stored_depth, sample_distance[i] > 0.0);
        }
        let idx = i * WAVE_SIZE + tid;
        depth_data[idx] = stored_depth;
    }

    workgroupBarrier();

    if skip_pixel {
        store_unshadowed(write_coord);
        return;
    }

    var start_depth = (sampling_depth[0] - params.light_coordinate.z) / sample_distance[0];
    let sample_index = tid + 1u;
    let fade_start = sample_count - FADE_OUT_SAMPLES;

    var shadow_value = vec4f(1.0);
    var hard_shadow = 1.0;

    let depth_scale = min(sample_distance[0] + direction, 1.0 / params.surface_thickness)
        * sample_distance[0]
        / depth_thickness_scale[0];

    start_depth = start_depth * depth_scale - z_sign;

    for (var i = 0u; i < HARD_SHADOW_SAMPLES; i = i + 1u) {
        let depth_delta = abs(start_depth - depth_data[sample_index + i] * depth_scale);
        hard_shadow = min(hard_shadow, depth_delta);
    }

    for (var i = HARD_SHADOW_SAMPLES; i < fade_start; i = i + 4u) {
        let depth_delta = abs(vec4f(start_depth) - load_depth_quad(sample_index + i) * depth_scale);
        let in_range = vec4u(i) + vec4u(0u, 1u, 2u, 3u) < vec4u(fade_start);
        shadow_value = min(shadow_value, select(vec4f(1.0), depth_delta, in_range));
    }

    var fade_value = vec4f(1.0);
    for (var j = 0u; j < FADE_OUT_SAMPLES; j = j + 4u) {
        let depth_delta =
            abs(vec4f(start_depth) - load_depth_quad(sample_index + fade_start + j) * depth_scale);
        let fade_out = vec4f(f32(j + 1u), f32(j + 2u), f32(j + 3u), f32(j + 4u))
            / f32(FADE_OUT_SAMPLES + 1u)
            * 0.75;
        fade_value = min(fade_value, depth_delta + fade_out);
    }
    shadow_value = min(shadow_value, rotate_lanes(fade_value, fade_start & 3u));

    shadow_value =
        saturate(shadow_value * params.shadow_contrast + vec4f(1.0 - params.shadow_contrast));
    hard_shadow = saturate(hard_shadow * params.shadow_contrast + (1.0 - params.shadow_contrast));

    let result = min(hard_shadow, dot(shadow_value, vec4f(0.25)));
    textureStore(dst_mask, write_coord, vec4f(mix(1.0, result, params.opacity), 0.0, 0.0, 0.0));
}
