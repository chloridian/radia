struct Frame {
    view_projection: mat4x4f,
    unjittered_view_projection: mat4x4f,
    prev_view_projection: mat4x4f,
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
const VIEW_SHADOW_CASCADES: u32 = 8u;
const VIEW_CONTACT_SHADOWS: u32 = 9u;
const VIEW_VELOCITY: u32 = 10u;

const TONE_MAP_AGX: u32 = 0u;
const TONE_MAP_PBR_NEUTRAL: u32 = 1u;

const PI: f32 = 3.14159265358979;
const HALF_MAX: f32 = 65504.0;
const MIN_NORMALIZE_LENGTH_SQ: f32 = 1e-20;
const REC709_LUMA: vec3f = vec3f(0.2126, 0.7152, 0.0722);
const FRAME_NORMAL_RANGE: f32 = 1023.0;
const FRAME_NORMAL_MASK: u32 = 2047u;
const FRAME_ANGLE_MASK: u32 = 511u;
const FRAME_ANGLE_STEPS: i32 = 512;
const FRAME_ANGLE_HALF: u32 = 256u;

struct TangentFrame {
    normal: vec3f,
    tangent: vec3f,
    handedness: f32,
}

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

fn decode_octahedral(encoded: vec2f) -> vec3f {
    var normal = vec3f(encoded, 1.0 - abs(encoded.x) - abs(encoded.y));
    let fold = max(-normal.z, 0.0);
    normal.x += select(fold, -fold, normal.x >= 0.0);
    normal.y += select(fold, -fold, normal.y >= 0.0);
    return safe_normalize(normal, vec3f(0.0, 0.0, 1.0));
}

fn decode_tangent_frame(bits: u32) -> TangentFrame {
    let qx = f32(bits & FRAME_NORMAL_MASK) - FRAME_NORMAL_RANGE;
    let qy = f32((bits >> 11u) & FRAME_NORMAL_MASK) - FRAME_NORMAL_RANGE;
    let code = (bits >> 22u) & FRAME_ANGLE_MASK;
    let normal = decode_octahedral(vec2f(qx, qy) / FRAME_NORMAL_RANGE);
    let s = select(-1.0, 1.0, abs(qx) + abs(qy) <= FRAME_NORMAL_RANGE);
    let a = -1.0 / (s + normal.z);
    let b = normal.x * normal.y * a;
    let b1 = vec3f(1.0 + s * normal.x * normal.x * a, s * b, -s * normal.x);
    let b2 = vec3f(b, s + normal.y * normal.y * a, -normal.y);
    let steps = select(i32(code), i32(code) - FRAME_ANGLE_STEPS, code >= FRAME_ANGLE_HALF);
    let angle = f32(steps) * (2.0 * PI / f32(FRAME_ANGLE_STEPS));
    let tangent = cos(angle) * b1 + sin(angle) * b2;
    let handedness = select(1.0, -1.0, (bits >> 31u) != 0u);
    return TangentFrame(normal, tangent, handedness);
}
