const BRDF_EPSILON: f32 = 1e-7;
const MIN_N_DOT_V: f32 = 1e-4;
const DIELECTRIC_F0: f32 = 0.04;
const MIN_ROUGHNESS: f32 = 0.045;

struct Surface {
    base_color: vec3f,
    metallic: f32,
    roughness: f32,
    normal: vec3f,
}

fn ggx_distribution(n_dot_h: f32, alpha: f32) -> f32 {
    let alpha_squared = alpha * alpha;
    let denom = n_dot_h * n_dot_h * (alpha_squared - 1.0) + 1.0;
    return alpha_squared / max(PI * denom * denom, BRDF_EPSILON);
}

fn smith_visibility(n_dot_v: f32, n_dot_l: f32, alpha: f32) -> f32 {
    let alpha_squared = alpha * alpha;
    let view = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - alpha_squared) + alpha_squared);
    let light = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - alpha_squared) + alpha_squared);
    return 0.5 / max(view + light, BRDF_EPSILON);
}

fn schlick_fresnel(f0: vec3f, v_dot_h: f32) -> vec3f {
    let weight = pow(1.0 - v_dot_h, 5.0);
    return f0 + (vec3f(1.0) - f0) * weight;
}

fn shade(surface: Surface, to_view: vec3f, shadow: f32) -> vec3f {
    let normal = surface.normal;
    let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
    let half_vector = safe_normalize(to_view + to_light, normal);
    let n_dot_l = saturate(dot(normal, to_light));
    let n_dot_v = max(dot(normal, to_view), MIN_N_DOT_V);
    let n_dot_h = saturate(dot(normal, half_vector));
    let v_dot_h = saturate(dot(to_view, half_vector));
    let alpha = surface.roughness * surface.roughness;
    let f0 = mix(vec3f(DIELECTRIC_F0), surface.base_color, surface.metallic);
    let diffuse_color = surface.base_color * (1.0 - surface.metallic);
    let fresnel = schlick_fresnel(f0, v_dot_h);
    let specular = ggx_distribution(n_dot_h, alpha) * smith_visibility(n_dot_v, n_dot_l, alpha) * fresnel;
    let direct = (diffuse_color / PI + specular) * frame.light * n_dot_l * shadow;
    return direct + frame.ambient * (diffuse_color + f0);
}
