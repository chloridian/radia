const MULTISCATTER_DIRS: u32 = 64u;
const MULTISCATTER_STEPS: u32 = 20u;
const GOLDEN_ANGLE: f32 = 2.399963229728653;

@group(0) @binding(0) var transmittance_lut: texture_2d<f32>;
@group(0) @binding(1) var lut_sampler: sampler;
@group(0) @binding(2) var multiscatter_lut: texture_storage_2d<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_sky_multiscatter(@builtin(global_invocation_id) gid: vec3u) {
    let dims = textureDimensions(multiscatter_lut);
    if gid.x >= dims.x || gid.y >= dims.y {
        return;
    }

    let uv = vec2f(gid.xy) / max(vec2f(dims - vec2u(1u)), vec2f(1.0));
    let cos_sun_zenith = uv.x * 2.0 - 1.0;
    let sin_sun_zenith = sqrt(max(1.0 - cos_sun_zenith * cos_sun_zenith, 0.0));
    let sun_dir = vec3f(sin_sun_zenith, cos_sun_zenith, 0.0);

    let r = clamp_atmosphere_radius(BOTTOM_RADIUS + uv.y * (TOP_RADIUS - BOTTOM_RADIUS));
    let origin = vec3f(0.0, r, 0.0);

    var l_sum = vec3f(0.0);
    var f_ms_sum = vec3f(0.0);
    let isotropic_phase = 1.0 / (4.0 * ATMO_PI);
    let inv_dirs = 1.0 / f32(MULTISCATTER_DIRS);
    let inv_steps = 1.0 / f32(MULTISCATTER_STEPS);

    for (var d = 0u; d < MULTISCATTER_DIRS; d += 1u) {
        let z = 1.0 - (2.0 * (f32(d) + 0.5)) * inv_dirs;
        let ring = sqrt(max(1.0 - z * z, 0.0));
        let phi = GOLDEN_ANGLE * f32(d);
        let ray_dir = vec3f(cos(phi) * ring, z, sin(phi) * ring);

        let t_atmo = ray_sphere_intersect_nearest(origin, ray_dir, TOP_RADIUS);
        if t_atmo <= 0.0 {
            continue;
        }
        let t_ground = ray_sphere_intersect_nearest(origin, ray_dir, BOTTOM_RADIUS);
        let t_max = select(t_atmo, min(t_atmo, t_ground), t_ground >= 0.0);
        let dt = t_max * inv_steps;

        var throughput = vec3f(1.0);
        var l_ray = vec3f(0.0);
        var f_ms_ray = vec3f(0.0);

        for (var s = 0u; s < MULTISCATTER_STEPS; s += 1u) {
            let t = (f32(s) + 0.3) * dt;
            let p = origin + ray_dir * t;
            let sample_r = length(p);
            let medium = sample_medium(sample_r - BOTTOM_RADIUS);
            let sample_transmittance = exp(-medium.extinction * dt);
            let inv_extinction = vec3f(1.0) / max(medium.extinction, vec3f(1e-7));

            let f_int = (medium.scattering - medium.scattering * sample_transmittance) * inv_extinction;
            f_ms_ray += throughput * f_int;

            let up = p / max(sample_r, 1e-6);
            let sun_cos = dot(up, sun_dir);
            let planet_hit = ray_sphere_intersect_nearest(p, sun_dir, BOTTOM_RADIUS);
            if planet_hit < 0.0 {
                let t_sun = sample_transmittance_lut(transmittance_lut, lut_sampler, sample_r, sun_cos);
                let scattered = t_sun * medium.scattering * isotropic_phase;
                let s_int = (scattered - scattered * sample_transmittance) * inv_extinction;
                l_ray += throughput * s_int;
            }

            throughput *= sample_transmittance;
        }

        if t_ground >= 0.0 {
            let p_ground = origin + ray_dir * t_max;
            let up_ground = atmo_safe_normalize(p_ground, vec3f(0.0, 1.0, 0.0));
            let ndotl = max(dot(up_ground, sun_dir), 0.0);
            let t_sun_ground = sample_transmittance_lut(
                transmittance_lut,
                lut_sampler,
                BOTTOM_RADIUS + ATMO_RADIUS_EPS,
                ndotl,
            );
            l_ray += throughput * t_sun_ground * ndotl * (GROUND_ALBEDO / ATMO_PI);
        }

        l_sum += l_ray;
        f_ms_sum += f_ms_ray;
    }

    let l_2nd = l_sum * inv_dirs;
    let f_ms = f_ms_sum * inv_dirs;
    let psi_ms = clamp(l_2nd / max(vec3f(1.0) - f_ms, vec3f(1e-4)), vec3f(0.0), vec3f(ATMO_MAX_RADIANCE));
    textureStore(multiscatter_lut, vec2i(gid.xy), vec4f(psi_ms, 1.0));
}
