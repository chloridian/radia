const AERIAL_STEPS: u32 = 16u;

@group(0) @binding(0) var<uniform> atmosphere: AtmosphereUniforms;
@group(0) @binding(1) var transmittance_lut: texture_2d<f32>;
@group(0) @binding(2) var multiscatter_lut: texture_2d<f32>;
@group(0) @binding(3) var lut_sampler: sampler;
@group(0) @binding(4) var aerial_lut: texture_storage_3d<rgba16float, write>;

@compute @workgroup_size(4, 4, 4)
fn cs_sky_aerial(@builtin(global_invocation_id) gid: vec3u) {
    let dims = textureDimensions(aerial_lut);
    if gid.x >= dims.x || gid.y >= dims.y || gid.z >= dims.z {
        return;
    }

    let uv = (vec2f(gid.xy) + vec2f(0.5)) / vec2f(dims.xy);
    let ray_dir = reconstruct_view_ray(atmosphere, uv);
    let sun_dir = atmo_safe_normalize(atmosphere.sun_direction, vec3f(0.0, 1.0, 0.0));

    let r = clamp_atmosphere_radius(BOTTOM_RADIUS + atmosphere.camera_altitude_km);
    let origin = vec3f(0.0, r, 0.0);

    let slice_t = (f32(gid.z) + 0.5) / f32(dims.z);
    let slice_distance = slice_t * slice_t * atmosphere.aerial_max_distance_km;

    let t_atmo = ray_sphere_intersect_nearest(origin, ray_dir, TOP_RADIUS);
    if t_atmo <= 0.0 {
        textureStore(aerial_lut, vec3i(gid), vec4f(0.0, 0.0, 0.0, 1.0));
        return;
    }
    let t_ground = ray_sphere_intersect_nearest(origin, ray_dir, BOTTOM_RADIUS);
    var t_max = min(slice_distance, t_atmo);
    if t_ground >= 0.0 {
        t_max = min(t_max, t_ground);
    }
    if t_max <= 0.0 {
        textureStore(aerial_lut, vec3i(gid), vec4f(0.0, 0.0, 0.0, 1.0));
        return;
    }

    let cos_theta = dot(ray_dir, sun_dir);
    let phase_r = rayleigh_phase(cos_theta);
    let phase_m = mie_phase(cos_theta);

    var radiance = vec3f(0.0);
    var throughput = vec3f(1.0);
    let dt = t_max / f32(AERIAL_STEPS);

    for (var i = 0u; i < AERIAL_STEPS; i += 1u) {
        let t = (f32(i) + 0.5) * dt;
        let p = origin + ray_dir * t;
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

    let scaled = clamp(radiance * atmosphere.solar_irradiance, vec3f(0.0), vec3f(ATMO_MAX_RADIANCE));
    let mean_transmittance = clamp(dot(throughput, vec3f(1.0 / 3.0)), 0.0, 1.0);
    textureStore(aerial_lut, vec3i(gid), vec4f(scaled, mean_transmittance));
}
