const SRGB_LINEAR_THRESHOLD: f32 = 0.0031308;
const SRGB_LINEAR_SCALE: f32 = 12.92;
const SRGB_GAMMA: f32 = 2.4;
const SRGB_OFFSET: f32 = 0.055;

const AGX_INSET: mat3x3f = mat3x3f(
    0.842479062253094, 0.0423282422610123, 0.0423756549057051,
    0.0784335999999992, 0.878468636469772, 0.0784336,
    0.0792237451477643, 0.0791661274605434, 0.879142973793104,
);
const AGX_OUTSET: mat3x3f = mat3x3f(
    1.19687900512017, -0.0528968517574562, -0.0529716355144438,
    -0.0980208811401368, 1.15190312990417, -0.0980434501171241,
    -0.0990297440797205, -0.0989611768448433, 1.15107367264116,
);
const AGX_MIN_EV: f32 = -12.47393;
const AGX_MAX_EV: f32 = 4.026069;
const AGX_MIN_LOG_INPUT: f32 = 1e-10;
const AGX_GAMMA: f32 = 2.2;

const PBR_NEUTRAL_START_COMPRESSION: f32 = 0.76;
const PBR_NEUTRAL_DESATURATION: f32 = 0.15;
const PBR_NEUTRAL_PEAK_OFFSET: f32 = 0.04;
const PBR_NEUTRAL_TOE_THRESHOLD: f32 = 0.08;
const PBR_NEUTRAL_TOE_CURVE: f32 = 6.25;

const FALSE_COLOR_MIN_LUMINANCE: f32 = 1e-4;
const FALSE_COLOR_LOG_OFFSET: f32 = 2.0;
const FALSE_COLOR_LOG_SPAN: f32 = 8.0;
const FALSE_COLOR_STOPS: array<vec3f, 5> = array<vec3f, 5>(
    vec3f(0.0, 0.0, 1.0),
    vec3f(0.0, 1.0, 1.0),
    vec3f(0.0, 1.0, 0.0),
    vec3f(1.0, 1.0, 0.0),
    vec3f(1.0, 0.0, 0.0),
);

const DITHER_LEVELS: f32 = 255.0;

@group(1) @binding(0) var source: texture_2d<f32>;

fn srgb_encode(color: vec3f) -> vec3f {
    let low = color * SRGB_LINEAR_SCALE;
    let high = (1.0 + SRGB_OFFSET) * pow(color, vec3f(1.0 / SRGB_GAMMA)) - SRGB_OFFSET;
    return select(high, low, color <= vec3f(SRGB_LINEAR_THRESHOLD));
}

fn agx_contrast(x: vec3f) -> vec3f {
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232;
}

fn agx(color: vec3f) -> vec3f {
    var working = AGX_INSET * max(color, vec3f(0.0));
    working = clamp(log2(max(working, vec3f(AGX_MIN_LOG_INPUT))), vec3f(AGX_MIN_EV), vec3f(AGX_MAX_EV));
    working = agx_contrast((working - AGX_MIN_EV) / (AGX_MAX_EV - AGX_MIN_EV));
    working = AGX_OUTSET * working;
    return pow(max(working, vec3f(0.0)), vec3f(AGX_GAMMA));
}

fn pbr_neutral(input: vec3f) -> vec3f {
    var color = max(input, vec3f(0.0));
    let min_channel = min(color.r, min(color.g, color.b));
    let offset = select(
        PBR_NEUTRAL_PEAK_OFFSET,
        min_channel - PBR_NEUTRAL_TOE_CURVE * min_channel * min_channel,
        min_channel < PBR_NEUTRAL_TOE_THRESHOLD,
    );
    color -= offset;
    let peak = max(color.r, max(color.g, color.b));
    if peak < PBR_NEUTRAL_START_COMPRESSION {
        return color;
    }
    let headroom = 1.0 - PBR_NEUTRAL_START_COMPRESSION;
    let new_peak = 1.0 - headroom * headroom / (peak + headroom - PBR_NEUTRAL_START_COMPRESSION);
    color *= new_peak / peak;
    let desaturate = 1.0 - 1.0 / (PBR_NEUTRAL_DESATURATION * (peak - new_peak) + 1.0);
    return mix(color, vec3f(new_peak), desaturate);
}

fn false_color(value: f32) -> vec3f {
    let log10_luminance = log2(max(value, FALSE_COLOR_MIN_LUMINANCE)) / log2(10.0);
    let t = saturate((log10_luminance + FALSE_COLOR_LOG_OFFSET) / FALSE_COLOR_LOG_SPAN);
    let scaled = t * 4.0;
    let index = min(u32(scaled), 3u);
    let stops = FALSE_COLOR_STOPS;
    return mix(stops[index], stops[index + 1u], scaled - f32(index));
}

fn interleaved_gradient_noise(position: vec2f) -> f32 {
    return fract(52.9829189 * fract(dot(position, vec2f(0.06711056, 0.00583715))));
}

@fragment
fn fs_tone_map(in: FullscreenOut) -> @location(0) vec4f {
    let texel = textureLoad(source, vec2i(in.position.xy), 0);
    var encoded: vec3f;
    switch frame.debug_view {
        case VIEW_LIT: {
            var mapped: vec3f;
            if frame.tone_mapper == TONE_MAP_PBR_NEUTRAL {
                mapped = pbr_neutral(texel.rgb);
            } else {
                mapped = agx(texel.rgb);
            }
            encoded = srgb_encode(saturate(mapped));
        }
        case VIEW_BASE_COLOR: {
            encoded = srgb_encode(saturate(texel.rgb));
        }
        case VIEW_BRIGHTNESS: {
            encoded = srgb_encode(false_color(texel.r));
        }
        default: {
            encoded = saturate(texel.rgb);
        }
    }
    encoded += (interleaved_gradient_noise(floor(in.position.xy)) - 0.5) / DITHER_LEVELS;
    return vec4f(encoded, 1.0);
}
