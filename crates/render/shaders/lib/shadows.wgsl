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
    max_cascades: u32,
    _pad0: u32,
    _pad1: u32,
}

const CASCADE_COLORS: array<vec3f, 4> = array<vec3f, 4>(
    vec3f(1.0, 0.2, 0.2),
    vec3f(0.2, 0.9, 0.2),
    vec3f(0.2, 0.4, 1.0),
    vec3f(1.0, 0.9, 0.2),
);
const CASCADE_OUTSIDE_COLOR: vec3f = vec3f(0.5, 0.5, 0.5);

fn select_cascade(cascade_splits: vec4f, cascade_count: u32, view_depth: f32) -> u32 {
    for (var cascade = 0u; cascade + 1u < cascade_count; cascade++) {
        if view_depth < cascade_splits[cascade] {
            return cascade;
        }
    }
    return cascade_count - 1u;
}

fn cascade_blend_weight(
    cascade_splits: vec4f,
    cascade_count: u32,
    blend_fraction: f32,
    view_depth: f32,
    cascade: u32,
) -> f32 {
    if cascade + 1u >= cascade_count {
        return 0.0;
    }
    var split_near = 0.0;
    if cascade > 0u {
        split_near = cascade_splits[cascade - 1u];
    }
    let split_far = cascade_splits[cascade];
    let band = (split_far - split_near) * blend_fraction;
    if band <= 0.0 {
        return 0.0;
    }
    return saturate((view_depth - (split_far - band)) / band);
}

fn cascade_debug_color(
    cascade_splits: vec4f,
    cascade_count: u32,
    blend_fraction: f32,
    enabled: u32,
    shadow: f32,
    view_depth: f32,
) -> vec3f {
    let shade_factor = 0.35 + 0.65 * shadow;
    if enabled == 0u || view_depth <= 0.0 || view_depth >= cascade_splits[3] {
        return CASCADE_OUTSIDE_COLOR * shade_factor;
    }
    let cascade = select_cascade(cascade_splits, cascade_count, view_depth);
    let colors = CASCADE_COLORS;
    var tint = colors[cascade];
    let blend = cascade_blend_weight(cascade_splits, cascade_count, blend_fraction, view_depth, cascade);
    if blend > 0.0 {
        tint = mix(tint, colors[cascade + 1u], blend);
    }
    return tint * shade_factor;
}
