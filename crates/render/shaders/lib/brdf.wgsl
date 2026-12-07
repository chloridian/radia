const BRDF_EPSILON: f32 = 1e-7;
const MIN_N_DOT_V: f32 = 1e-4;
const DIELECTRIC_F0: f32 = 0.04;
const MIN_ROUGHNESS: f32 = 0.045;

struct Surface {
    base_color: vec3f,
    metallic: f32,
    roughness: f32,
    normal: vec3f,
    ao: f32,
}

struct IblIrradiance {
    coeffs: array<vec4f, 9>,
}

fn evaluate_sh_irradiance(n: vec3f, sh: IblIrradiance) -> vec3f {
    var irradiance = sh.coeffs[0].rgb * 0.28209479;
    irradiance += sh.coeffs[1].rgb * (0.48860251 * n.y);
    irradiance += sh.coeffs[2].rgb * (0.48860251 * n.z);
    irradiance += sh.coeffs[3].rgb * (0.48860251 * n.x);
    irradiance += sh.coeffs[4].rgb * (1.09254843 * n.x * n.y);
    irradiance += sh.coeffs[5].rgb * (1.09254843 * n.y * n.z);
    irradiance += sh.coeffs[6].rgb * (0.31539157 * (3.0 * n.z * n.z - 1.0));
    irradiance += sh.coeffs[7].rgb * (1.09254843 * n.x * n.z);
    irradiance += sh.coeffs[8].rgb * (0.54627422 * (n.x * n.x - n.y * n.y));
    return max(irradiance, vec3f(0.0));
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

fn gtao_multi_bounce(ao: f32, albedo: vec3f) -> vec3f {
    let a = 2.0404 * albedo - 0.3324;
    let b = -4.7951 * albedo + 0.6417;
    let c = 2.7552 * albedo + 0.6903;
    return max(vec3f(ao), ((vec3f(ao) * a + b) * ao + c) * ao);
}

fn specular_occlusion(n_dot_v: f32, ao: f32, roughness: f32) -> f32 {
    return saturate(pow(n_dot_v + ao, exp2(-16.0 * roughness - 1.0)) - 1.0 + ao);
}

fn shade(
    surface: Surface,
    to_view: vec3f,
    shadow: f32,
    diffuse_irradiance: vec3f,
    prefiltered: vec3f,
    env_brdf: vec2f,
) -> vec3f {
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

    let fss_ess = f0 * env_brdf.x + vec3f(env_brdf.y);
    let ess = env_brdf.x + env_brdf.y;
    let ems = max(1.0 - ess, 0.0);
    let f_avg = f0 + (vec3f(1.0) - f0) / 21.0;
    let fms_ems = fss_ess * f_avg * ems / max(vec3f(1.0) - f_avg * ems, vec3f(1e-4));
    let kd = diffuse_color * max(vec3f(1.0) - fss_ess - fms_ems, vec3f(0.0));
    let ao_diffuse = gtao_multi_bounce(surface.ao, diffuse_color);
    let ao_specular = specular_occlusion(n_dot_v, surface.ao, surface.roughness);
    let ibl = (kd / PI) * diffuse_irradiance * ao_diffuse
        + (fss_ess + fms_ems) * prefiltered * ao_specular;
    return direct + ibl;
}
