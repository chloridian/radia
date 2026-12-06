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
}

const SHADOW_GOLDEN_ANGLE: f32 = 2.399963229728653;
const SHADOW_BLOCKER_TAPS: u32 = 16u;
const SHADOW_PCF_TAPS: u32 = 16u;
const SHADOW_BLOCKER_RADIUS_TEXELS: f32 = 8.0;
const SHADOW_NORMAL_BIAS_TEXELS: f32 = 1.5;
const SHADOW_DEPTH_BIAS: f32 = 0.0005;
const SHADOW_MIN_FILTER_TEXELS: f32 = 1.0;
const SHADOW_MAX_FILTER_TEXELS: f32 = 10.0;

const CASCADE_COLORS: array<vec3f, 4> = array<vec3f, 4>(
    vec3f(1.0, 0.2, 0.2),
    vec3f(0.2, 0.9, 0.2),
    vec3f(0.2, 0.4, 1.0),
    vec3f(1.0, 0.9, 0.2),
);
const CASCADE_OUTSIDE_COLOR: vec3f = vec3f(0.5, 0.5, 0.5);

@group(3) @binding(0) var<uniform> shadows: ShadowUniforms;
@group(3) @binding(1) var shadow_map: texture_depth_2d_array;
@group(3) @binding(2) var shadow_sampler: sampler_comparison;
@group(3) @binding(3) var contact_shadow_map: texture_2d<f32>;

fn interleaved_gradient_noise(pixel_pos: vec2f) -> f32 {
    return fract(52.9829189 * fract(dot(pixel_pos, vec2f(0.06711056, 0.00583715))));
}

fn vogel_disk_sample(index: u32, count: u32, phi: f32) -> vec2f {
    let r = sqrt((f32(index) + 0.5) / f32(count));
    let theta = f32(index) * SHADOW_GOLDEN_ANGLE + phi;
    return vec2f(cos(theta), sin(theta)) * r;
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

fn sample_cascade_pcss(
    world_pos: vec3f,
    geometric_normal: vec3f,
    cascade: u32,
    pixel_pos: vec2f,
) -> f32 {
    let texel_size = shadows.texel_sizes[cascade];
    let biased_world = world_pos + geometric_normal * (texel_size * SHADOW_NORMAL_BIAS_TEXELS);
    let clip = shadows.view_projections[cascade] * vec4f(biased_world, 1.0);
    let ndc = clip.xyz / clip.w;
    let uv = vec2f(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    let receiver_z = ndc.z;
    if uv.x < 0.0 || uv.x > 1.0 || uv.y < 0.0 || uv.y > 1.0 || receiver_z <= 0.0 || receiver_z >= 1.0 {
        return 1.0;
    }

    let resolution = f32(shadows.resolution);
    let inv_res = 1.0 / resolution;
    let max_coord = vec2i(i32(shadows.resolution) - 1);
    let layer = i32(cascade);
    let phi = interleaved_gradient_noise(pixel_pos) * (2.0 * PI);
    let compare_z = receiver_z - SHADOW_DEPTH_BIAS;

    var blocker_sum = 0.0;
    var blockers = 0u;
    for (var i = 0u; i < SHADOW_BLOCKER_TAPS; i = i + 1u) {
        let offset = vogel_disk_sample(i, SHADOW_BLOCKER_TAPS, phi) * (SHADOW_BLOCKER_RADIUS_TEXELS * inv_res);
        let texel = clamp(vec2i(floor((uv + offset) * resolution)), vec2i(0), max_coord);
        let depth = textureLoad(shadow_map, texel, layer, 0);
        if depth < compare_z {
            blocker_sum += depth;
            blockers += 1u;
        }
    }

    if blockers == 0u {
        return 1.0;
    }
    if blockers == SHADOW_BLOCKER_TAPS {
        return 0.0;
    }

    let avg_blocker_z = blocker_sum / f32(blockers);
    let blocker_dist_m = max(receiver_z - avg_blocker_z, 0.0) * shadows.depth_ranges[cascade];
    let filter_texels = clamp(
        (blocker_dist_m * shadows.sun_angular_radius) / texel_size,
        SHADOW_MIN_FILTER_TEXELS,
        SHADOW_MAX_FILTER_TEXELS,
    );

    var visibility = 0.0;
    for (var i = 0u; i < SHADOW_PCF_TAPS; i = i + 1u) {
        let offset = vogel_disk_sample(i, SHADOW_PCF_TAPS, phi) * (filter_texels * inv_res);
        visibility += textureSampleCompareLevel(
            shadow_map,
            shadow_sampler,
            uv + offset,
            layer,
            compare_z,
        );
    }
    return visibility / f32(SHADOW_PCF_TAPS);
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
    let primary = sample_cascade_pcss(world_pos, geometric_normal, cascade, pixel_pos);
    let blend = cascade_blend_weight(view_depth, cascade);
    var csm_shadow = primary;
    if blend > 0.0 {
        let secondary = sample_cascade_pcss(world_pos, geometric_normal, cascade + 1u, pixel_pos);
        csm_shadow = mix(primary, secondary, blend);
    }
    if shadows.contact_enabled != 0u {
        let contact = textureLoad(contact_shadow_map, vec2i(pixel_pos), 0).r;
        return min(csm_shadow, contact);
    }
    return csm_shadow;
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
