const PI: f32 = 3.14159265358979;
const BRDF_SAMPLES: u32 = 256u;
const BRDF_EPSILON: f32 = 1e-7;
const MIN_N_DOT_V: f32 = 1e-4;
const MIN_ROUGHNESS: f32 = 0.045;

@group(0) @binding(0) var brdf_lut: texture_storage_2d<rgba16float, write>;

fn radical_inverse_vdc(bits: u32) -> f32 {
    return f32(reverseBits(bits)) * 2.3283064365386963e-10;
}

fn smith_visibility(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let alpha_squared = alpha * alpha;
    let view = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - alpha_squared) + alpha_squared);
    let light = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - alpha_squared) + alpha_squared);
    return 0.5 / max(view + light, BRDF_EPSILON);
}

@compute @workgroup_size(8, 8, 1)
fn cs_ibl_brdf_lut(@builtin(global_invocation_id) gid: vec3u) {
    let dims = textureDimensions(brdf_lut);
    if gid.x >= dims.x || gid.y >= dims.y {
        return;
    }

    let n_dot_v = max((f32(gid.x) + 0.5) / f32(dims.x), MIN_N_DOT_V);
    let roughness = max((f32(gid.y) + 0.5) / f32(dims.y), MIN_ROUGHNESS);
    let alpha = roughness * roughness;
    let a2 = alpha * alpha;

    let v = vec3f(sqrt(saturate(1.0 - n_dot_v * n_dot_v)), 0.0, n_dot_v);

    var scale = 0.0;
    var bias = 0.0;

    for (var i = 0u; i < BRDF_SAMPLES; i += 1u) {
        let xi = vec2f(f32(i) / f32(BRDF_SAMPLES), radical_inverse_vdc(i));
        let phi = 2.0 * PI * xi.x;
        let cos_theta = sqrt(saturate((1.0 - xi.y) / (1.0 + (a2 - 1.0) * xi.y)));
        let sin_theta = sqrt(saturate(1.0 - cos_theta * cos_theta));
        let h = vec3f(cos(phi) * sin_theta, sin(phi) * sin_theta, cos_theta);
        let l = normalize(2.0 * dot(v, h) * h - v);

        let n_dot_l = l.z;
        if n_dot_l > 0.0 {
            let n_dot_h = max(h.z, 1e-6);
            let v_dot_h = max(dot(v, h), 1e-6);
            let vis = smith_visibility(n_dot_v, n_dot_l, alpha);
            let g_vis = 4.0 * vis * n_dot_l * v_dot_h / n_dot_h;
            let fc = pow(1.0 - v_dot_h, 5.0);
            scale += (1.0 - fc) * g_vis;
            bias += fc * g_vis;
        }
    }

    let inv_samples = 1.0 / f32(BRDF_SAMPLES);
    textureStore(brdf_lut, vec2i(gid.xy), vec4f(scale * inv_samples, bias * inv_samples, 0.0, 1.0));
}
