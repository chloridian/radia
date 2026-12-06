struct ShadowUniforms {
    view_projections: array<mat4x4f, 4>,
    cascade_splits: vec4f,
    texel_sizes: vec4f,
    depth_ranges: vec4f,
    camera_forward: vec3f,
    enabled: u32,
    resolution: u32,
    sun_angular_radius: f32,
    blend_fraction: f32,
    contact_enabled: u32,
    temporal_frame: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

const CASCADE_COLORS: array<vec3f, 4> = array<vec3f, 4>(
    vec3f(1.0, 0.2, 0.2),
    vec3f(0.2, 0.9, 0.2),
    vec3f(0.2, 0.4, 1.0),
    vec3f(1.0, 0.9, 0.2),
);
const CASCADE_OUTSIDE_COLOR: vec3f = vec3f(0.5, 0.5, 0.5);
const SHADOW_GOLDEN_ANGLE: f32 = 2.399963229728653;
const SHADOW_BLOCKER_TAPS: u32 = 8u;
const SHADOW_PCSS_TAPS: u32 = 16u;

@group(3) @binding(0) var<uniform> shadows: ShadowUniforms;
@group(3) @binding(1) var shadow_map: texture_depth_2d_array;
@group(3) @binding(2) var shadow_sampler: sampler_comparison;
@group(3) @binding(3) var contact_shadow_map: texture_2d<f32>;

fn interleaved_gradient_noise(pixel_pos: vec2f) -> f32 {
    let p = pixel_pos + vec2f(5.588238 * f32(shadows.temporal_frame));
    return fract(52.9829189 * fract(dot(p, vec2f(0.06711056, 0.00583715))));
}

fn select_cascade(view_depth: f32) -> u32 {
    if view_depth < shadows.cascade_splits[0] {
        return 0u;
    }
    if view_depth < shadows.cascade_splits[1] {
        return 1u;
    }
    if view_depth < shadows.cascade_splits[2] {
        return 2u;
    }
    return 3u;
}

fn cascade_blend_weight(view_depth: f32, cascade: u32) -> f32 {
    if cascade >= 3u {
        return 0.0;
    }
    var split_near = 0.0;
    if cascade > 0u {
        split_near = shadows.cascade_splits[cascade - 1u];
    }
    let split_far = shadows.cascade_splits[cascade];
    let band = (split_far - split_near) * shadows.blend_fraction;
    if band <= 0.0 {
        return 0.0;
    }
    return saturate((view_depth - (split_far - band)) / band);
}

fn vogel_disk_sample(index: u32, count: u32, phi: f32) -> vec2f {
    let r = sqrt((f32(index) + 0.5) / f32(count));
    let theta = f32(index) * SHADOW_GOLDEN_ANGLE + phi;
    return vec2f(cos(theta), sin(theta)) * r;
}

fn sample_pcf_7x7(uv: vec2f, layer: i32, compare_z: f32) -> f32 {
    let res = f32(shadows.resolution);
    let inv_res = 1.0 / res;
    let texel = uv * res - vec2f(0.5);
    let base = floor(texel);
    let s = texel - base;
    let base_uv = (base + vec2f(0.5)) * inv_res;

    let wx = vec4f(3.0 - 2.0 * s.x, 7.0 - 2.0 * s.x, 5.0 + 2.0 * s.x, 1.0 + 2.0 * s.x);
    let wy = vec4f(3.0 - 2.0 * s.y, 7.0 - 2.0 * s.y, 5.0 + 2.0 * s.y, 1.0 + 2.0 * s.y);
    let ox = vec4f(
        -3.0 + (2.0 - s.x) / wx.x,
        -1.0 + (4.0 - s.x) / wx.y,
        1.0 + (2.0 + s.x) / wx.z,
        3.0 + s.x / wx.w,
    );
    let oy = vec4f(
        -3.0 + (2.0 - s.y) / wy.x,
        -1.0 + (4.0 - s.y) / wy.y,
        1.0 + (2.0 + s.y) / wy.z,
        3.0 + s.y / wy.w,
    );

    var visibility = 0.0;
    for (var iy = 0u; iy < 4u; iy = iy + 1u) {
        for (var ix = 0u; ix < 4u; ix = ix + 1u) {
            visibility += (wx[ix] * wy[iy]) * textureSampleCompareLevel(
                shadow_map,
                shadow_sampler,
                base_uv + vec2f(ox[ix], oy[iy]) * inv_res,
                layer,
                compare_z,
            );
        }
    }
    return visibility * (1.0 / 256.0);
}

fn sample_pcf_5x5(uv: vec2f, layer: i32, compare_z: f32) -> f32 {
    let res = f32(shadows.resolution);
    let inv_res = 1.0 / res;
    let texel = uv * res - vec2f(0.5);
    let base = floor(texel);
    let s = texel - base;
    let base_uv = (base + vec2f(0.5)) * inv_res;

    let wx = vec3f(3.0 - 2.0 * s.x, 5.0, 1.0 + 2.0 * s.x);
    let wy = vec3f(3.0 - 2.0 * s.y, 5.0, 1.0 + 2.0 * s.y);
    let ox = vec3f(-2.0 + (2.0 - s.x) / wx.x, (2.0 + s.x) / 5.0, 2.0 + s.x / wx.z);
    let oy = vec3f(-2.0 + (2.0 - s.y) / wy.x, (2.0 + s.y) / 5.0, 2.0 + s.y / wy.z);

    var visibility = 0.0;
    for (var iy = 0u; iy < 3u; iy = iy + 1u) {
        for (var ix = 0u; ix < 3u; ix = ix + 1u) {
            visibility += (wx[ix] * wy[iy]) * textureSampleCompareLevel(
                shadow_map,
                shadow_sampler,
                base_uv + vec2f(ox[ix], oy[iy]) * inv_res,
                layer,
                compare_z,
            );
        }
    }
    return visibility * (1.0 / 81.0);
}

fn sample_pcf_3x3(uv: vec2f, layer: i32, compare_z: f32) -> f32 {
    let res = f32(shadows.resolution);
    let inv_res = 1.0 / res;
    let texel = uv * res - vec2f(0.5);
    let base = floor(texel);
    let s = texel - base;
    let base_uv = (base + vec2f(0.5)) * inv_res;

    let wx = vec2f(3.0 - 2.0 * s.x, 1.0 + 2.0 * s.x);
    let wy = vec2f(3.0 - 2.0 * s.y, 1.0 + 2.0 * s.y);
    let ox = vec2f(-1.0 + (2.0 - s.x) / wx.x, 1.0 + s.x / wx.y);
    let oy = vec2f(-1.0 + (2.0 - s.y) / wy.x, 1.0 + s.y / wy.y);

    var visibility = 0.0;
    for (var iy = 0u; iy < 2u; iy = iy + 1u) {
        for (var ix = 0u; ix < 2u; ix = ix + 1u) {
            visibility += (wx[ix] * wy[iy]) * textureSampleCompareLevel(
                shadow_map,
                shadow_sampler,
                base_uv + vec2f(ox[ix], oy[iy]) * inv_res,
                layer,
                compare_z,
            );
        }
    }
    return visibility * (1.0 / 16.0);
}

fn sample_pcss_cascade(
    uv: vec2f,
    layer: i32,
    receiver_z: f32,
    compare_z: f32,
    texel_size: f32,
    depth_range: f32,
    pixel_pos: vec2f,
    cascade: u32,
) -> f32 {
    let res = f32(shadows.resolution);
    let inv_res = 1.0 / res;
    let max_texel = i32(shadows.resolution) - 1;
    let search_texels = clamp(0.16 / max(texel_size, 1e-4), 2.0, 10.0);
    let phi = interleaved_gradient_noise(pixel_pos) * (2.0 * PI);

    var blocker_sum = 0.0;
    var blocker_count = 0u;
    for (var i = 0u; i < SHADOW_BLOCKER_TAPS; i = i + 1u) {
        let offset_texels = vogel_disk_sample(i, SHADOW_BLOCKER_TAPS, phi) * search_texels;
        let sample_coord = clamp(vec2i(floor(uv * res + offset_texels)), vec2i(0), vec2i(max_texel));
        let occluder_z = textureLoad(shadow_map, sample_coord, layer, 0);
        if occluder_z < compare_z {
            blocker_sum += occluder_z;
            blocker_count += 1u;
        }
    }
    if blocker_count == 0u {
        return 1.0;
    }

    let avg_blocker_z = blocker_sum / f32(blocker_count);
    let blocker_dist_world = max(receiver_z - avg_blocker_z, 0.0) * depth_range;
    let penumbra_world = blocker_dist_world * shadows.sun_angular_radius;
    let penumbra_texels = clamp(penumbra_world / max(texel_size, 1e-4), 1.5, 14.0);

    var base_pcf = 1.0;
    if cascade == 0u {
        base_pcf = sample_pcf_7x7(uv, layer, compare_z);
    } else {
        base_pcf = sample_pcf_5x5(uv, layer, compare_z);
    }
    if penumbra_texels <= 2.5 {
        return base_pcf;
    }

    let filter_radius = penumbra_texels * inv_res;
    let pcf_phi = phi + 1.13;
    var wide_pcf = 0.0;
    for (var i = 0u; i < SHADOW_PCSS_TAPS; i = i + 1u) {
        let offset = vogel_disk_sample(i, SHADOW_PCSS_TAPS, pcf_phi) * filter_radius;
        wide_pcf += textureSampleCompareLevel(
            shadow_map,
            shadow_sampler,
            uv + offset,
            layer,
            compare_z,
        );
    }
    wide_pcf *= (1.0 / f32(SHADOW_PCSS_TAPS));
    return mix(base_pcf, wide_pcf, smoothstep(2.5, 4.0, penumbra_texels));
}

fn sample_cascade(
    world_pos: vec3f,
    geometric_normal: vec3f,
    cascade: u32,
    pixel_pos: vec2f,
) -> f32 {
    let texel_size = shadows.texel_sizes[cascade];
    let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
    let n_dot_l = saturate(dot(geometric_normal, to_light));
    let slope_factor = sqrt(saturate(1.0 - n_dot_l * n_dot_l));
    let normal_bias = texel_size * (0.25 + 1.5 * slope_factor);
    let biased_world = world_pos + geometric_normal * normal_bias;
    let clip = shadows.view_projections[cascade] * vec4f(biased_world, 1.0);
    let ndc = clip.xyz / clip.w;
    let uv = vec2f(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let receiver_z = ndc.z;
    if uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 || receiver_z <= 0.0 || receiver_z >= 1.0 {
        return 1.0;
    }

    let layer = i32(cascade);
    let depth_range = max(shadows.depth_ranges[cascade], 1.0);
    let depth_bias = (texel_size * 0.35) / depth_range;
    let compare_z = receiver_z - depth_bias;

    if cascade < 2u {
        return sample_pcss_cascade(
            uv,
            layer,
            receiver_z,
            compare_z,
            texel_size,
            depth_range,
            pixel_pos,
            cascade,
        );
    }
    return sample_pcf_3x3(uv, layer, compare_z);
}

fn sample_sun_shadow(
    world_pos: vec3f,
    geometric_normal: vec3f,
    view_depth: f32,
    pixel_pos: vec2f,
) -> f32 {
    if shadows.enabled == 0u || view_depth <= 0.0 || view_depth >= shadows.cascade_splits[3] {
        return 1.0;
    }
    let cascade = select_cascade(view_depth);
    let blend = cascade_blend_weight(view_depth, cascade);
    var shadow = sample_cascade(world_pos, geometric_normal, cascade, pixel_pos);
    if blend > 0.0 && cascade < 3u {
        let next_shadow = sample_cascade(world_pos, geometric_normal, cascade + 1u, pixel_pos);
        shadow = mix(shadow, next_shadow, blend);
    }
    if shadows.contact_enabled != 0u {
        let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
        let n_dot_l = saturate(dot(geometric_normal, to_light));
        let dist_weight = 1.0 - smoothstep(8.0, 18.0, view_depth);
        let ndotl_weight = smoothstep(0.0, 0.18, n_dot_l);
        let contact_weight = dist_weight * ndotl_weight;
        let raw_contact = textureLoad(contact_shadow_map, vec2i(pixel_pos), 0).r;
        let contact = mix(1.0, raw_contact, contact_weight);
        shadow = min(shadow, contact);
    }
    let max_dist = shadows.cascade_splits[3];
    let dist_fade = smoothstep(max_dist * 0.85, max_dist, view_depth);
    return mix(shadow, 1.0, dist_fade);
}

fn cascade_debug_color(
    world_pos: vec3f,
    geometric_normal: vec3f,
    view_depth: f32,
    pixel_pos: vec2f,
) -> vec3f {
    let shadow = sample_sun_shadow(world_pos, geometric_normal, view_depth, pixel_pos);
    let shade_factor = 0.35 + 0.65 * shadow;
    if shadows.enabled == 0u || view_depth <= 0.0 || view_depth >= shadows.cascade_splits[3] {
        return CASCADE_OUTSIDE_COLOR * shade_factor;
    }
    let cascade = select_cascade(view_depth);
    let colors = CASCADE_COLORS;
    var tint = colors[cascade];
    let blend = cascade_blend_weight(view_depth, cascade);
    if blend > 0.0 {
        tint = mix(tint, colors[cascade + 1u], blend);
    }
    return tint * shade_factor;
}

fn contact_shadow_debug(pixel_pos: vec2f) -> f32 {
    if shadows.contact_enabled != 0u {
        return textureLoad(contact_shadow_map, vec2i(pixel_pos), 0).r;
    }
    return 1.0;
}
