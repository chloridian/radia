const PI: f32 = 3.14159265358979;
const PREFILTER_SAMPLES: u32 = 64u;
const MAX_RADIANCE: f32 = 65000.0;

struct PrefilterParams {
    roughness: f32,
    mip_size: u32,
    _pad0: u32,
    _pad1: u32,
}

@group(0) @binding(0) var<uniform> params: PrefilterParams;
@group(0) @binding(1) var src_env: texture_cube<f32>;
@group(0) @binding(2) var env_sampler: sampler;
@group(0) @binding(3) var dst_mip: texture_storage_2d_array<rgba16float, write>;

fn cube_face_direction(face: u32, uv: vec2f) -> vec3f {
    let u = uv.x;
    let v = uv.y;
    switch face {
        case 0u: { return normalize(vec3f( 1.0, -v, -u)); }
        case 1u: { return normalize(vec3f(-1.0, -v,  u)); }
        case 2u: { return normalize(vec3f(   u,  1.0,  v)); }
        case 3u: { return normalize(vec3f(   u, -1.0, -v)); }
        case 4u: { return normalize(vec3f(   u, -v,  1.0)); }
        default: { return normalize(vec3f(  -u, -v, -1.0)); }
    }
}

fn radical_inverse_vdc(bits: u32) -> f32 {
    return f32(reverseBits(bits)) * 2.3283064365386963e-10;
}

@compute @workgroup_size(8, 8, 1)
fn cs_ibl_prefilter(@builtin(global_invocation_id) gid: vec3u) {
    if gid.x >= params.mip_size || gid.y >= params.mip_size || gid.z >= 6u {
        return;
    }

    let uv = (vec2f(gid.xy) + vec2f(0.5)) / f32(params.mip_size) * 2.0 - vec2f(1.0);
    let n = cube_face_direction(gid.z, uv);
    let v = n;
    let up = select(vec3f(1.0, 0.0, 0.0), vec3f(0.0, 0.0, 1.0), abs(n.z) < 0.999);
    let tangent = normalize(cross(up, n));
    let bitangent = cross(n, tangent);

    let alpha = params.roughness * params.roughness;
    let a2 = alpha * alpha;

    var prefiltered = vec3f(0.0);
    var total_weight = 0.0;

    for (var i = 0u; i < PREFILTER_SAMPLES; i += 1u) {
        let xi = vec2f(f32(i) / f32(PREFILTER_SAMPLES), radical_inverse_vdc(i));
        let phi = 2.0 * PI * xi.x;
        let cos_theta = sqrt(saturate((1.0 - xi.y) / (1.0 + (a2 - 1.0) * xi.y)));
        let sin_theta = sqrt(saturate(1.0 - cos_theta * cos_theta));
        let h_tangent = vec3f(cos(phi) * sin_theta, sin(phi) * sin_theta, cos_theta);
        let h = normalize(tangent * h_tangent.x + bitangent * h_tangent.y + n * h_tangent.z);
        let l = normalize(2.0 * dot(v, h) * h - v);

        let n_dot_l = dot(n, l);
        if n_dot_l > 0.0 {
            let sample_radiance = textureSampleLevel(src_env, env_sampler, l, 0.0).rgb;
            prefiltered += sample_radiance * n_dot_l;
            total_weight += n_dot_l;
        }
    }

    let fallback = textureSampleLevel(src_env, env_sampler, n, 0.0).rgb;
    let color = clamp(
        select(fallback, prefiltered / total_weight, total_weight > 1e-6),
        vec3f(0.0),
        vec3f(MAX_RADIANCE),
    );
    textureStore(dst_mip, vec2i(gid.xy), i32(gid.z), vec4f(color, 1.0));
}
