const SKY_VIEW_STEPS: u32 = 32u;

@group(0) @binding(0) var<uniform> atmosphere: AtmosphereUniforms;
@group(0) @binding(1) var transmittance_lut: texture_2d<f32>;
@group(0) @binding(2) var multiscatter_lut: texture_2d<f32>;
@group(0) @binding(3) var lut_sampler: sampler;
@group(0) @binding(4) var sky_view_lut: texture_storage_2d<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_sky_view(@builtin(global_invocation_id) gid: vec3u) {
    let dims = textureDimensions(sky_view_lut);
    if gid.x >= dims.x || gid.y >= dims.y {
        return;
    }

    let uv = vec2f(gid.xy) / max(vec2f(dims - vec2u(1u)), vec2f(1.0));
    let r = clamp_atmosphere_radius(BOTTOM_RADIUS + atmosphere.camera_altitude_km);
    let origin = vec3f(0.0, r, 0.0);
    let ray_dir = sky_view_uv_to_dir(r, uv);

    let sun_y = clamp(atmosphere.sun_direction.y, -1.0, 1.0);
    let sun_dir = vec3f(sqrt(max(1.0 - sun_y * sun_y, 0.0)), sun_y, 0.0);

    let t_atmo = ray_sphere_intersect_nearest(origin, ray_dir, TOP_RADIUS);
    if t_atmo <= 0.0 {
        textureStore(sky_view_lut, vec2i(gid.xy), vec4f(0.0, 0.0, 0.0, 1.0));
        return;
    }
    let t_ground = ray_sphere_intersect_nearest(origin, ray_dir, BOTTOM_RADIUS);
    let t_max = select(t_atmo, min(t_atmo, t_ground), t_ground >= 0.0);

    let cos_theta = dot(ray_dir, sun_dir);
    let phase_r = rayleigh_phase(cos_theta);
    let phase_m = mie_phase(cos_theta);

    var radiance = vec3f(0.0);
    var throughput = vec3f(1.0);
    var t_prev = 0.0;
    let inv_steps = 1.0 / f32(SKY_VIEW_STEPS);

    for (var i = 0u; i < SKY_VIEW_STEPS; i += 1u) {
        let u_next = f32(i + 1u) * inv_steps;
        let t_next = u_next * u_next * t_max;
        let dt = t_next - t_prev;
        let t_mid = t_prev + dt * 0.3;
        t_prev = t_next;

        let p = origin + ray_dir * t_mid;
        let sample_r = length(p);
        let medium = sample_medium(sample_r - BOTTOM_RADIUS);
        let sample_transmittance = exp(-medium.extinction * dt);

        let up = p / max(sample_r, 1e-6);
        let sun_cos = dot(up, sun_dir);
        let t_sun = sample_transmittance_lut(transmittance_lut, lut_sampler, sample_r, sun_cos);
        let planet_hit = ray_sphere_intersect_nearest(p, sun_dir, BOTTOM_RADIUS);
        let sun_vis = select(0.0, 1.0, planet_hit < 0.0);
        let ms = sample_multiscatter_lut(multiscatter_lut, lut_sampler, sample_r, sun_cos);

        let phase_scattering = medium.scattering_rayleigh * phase_r + medium.scattering_mie * phase_m;
        let scattered = sun_vis * t_sun * phase_scattering + ms * medium.scattering;
        let s_int = (scattered - scattered * sample_transmittance) / max(medium.extinction, vec3f(1e-7));

        radiance += throughput * s_int;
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
        radiance += throughput * t_sun_ground * ndotl * (GROUND_ALBEDO / ATMO_PI);
    }

    let scaled = clamp(radiance * atmosphere.solar_irradiance, vec3f(0.0), vec3f(ATMO_MAX_RADIANCE));
    textureStore(sky_view_lut, vec2i(gid.xy), vec4f(scaled, 1.0));
}
