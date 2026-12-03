struct Frame {
    view_projection: mat4x4f,
    camera_position: vec3f,
    exposure: f32,
    to_light: vec3f,
    debug_view: u32,
    light: vec3f,
    tone_mapper: u32,
    ambient: vec3f,
    reserved: f32,
}

const VIEW_LIT: u32 = 0u;
const VIEW_BASE_COLOR: u32 = 1u;
const VIEW_NORMAL: u32 = 2u;
const VIEW_ROUGHNESS: u32 = 3u;
const VIEW_METALLIC: u32 = 4u;
const VIEW_DEPTH: u32 = 5u;
const VIEW_BRIGHTNESS: u32 = 6u;
const VIEW_WIREFRAME: u32 = 7u;

const TONE_MAP_AGX: u32 = 0u;
const TONE_MAP_PBR_NEUTRAL: u32 = 1u;

const HALF_MAX: f32 = 65504.0;
const MIN_NORMALIZE_LENGTH_SQ: f32 = 1e-20;
const REC709_LUMA: vec3f = vec3f(0.2126, 0.7152, 0.0722);

@group(0) @binding(0) var<uniform> frame: Frame;

fn limit_half(color: vec3f) -> vec3f {
    return clamp(color, vec3f(0.0), vec3f(HALF_MAX));
}

fn safe_normalize(v: vec3f, fallback: vec3f) -> vec3f {
    let length_squared = dot(v, v);
    if length_squared > MIN_NORMALIZE_LENGTH_SQ {
        return v * inverseSqrt(length_squared);
    }
    return fallback;
}

fn luminance(color: vec3f) -> f32 {
    return dot(color, REC709_LUMA);
}
