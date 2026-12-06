struct SkyVertexOut {
    @invariant @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

@group(1) @binding(0) var<uniform> atmosphere: AtmosphereUniforms;
@group(1) @binding(1) var sky_view_lut: texture_2d<f32>;
@group(1) @binding(2) var transmittance_lut: texture_2d<f32>;
@group(1) @binding(3) var sky_sampler: sampler;
@group(1) @binding(4) var env_equirect: texture_2d<f32>;
@group(1) @binding(5) var equirect_sampler: sampler;

@vertex
fn vs_sky(@builtin(vertex_index) index: u32) -> SkyVertexOut {
    let uv = vec2f(f32((index << 1u) & 2u), f32(index & 2u));
    var out: SkyVertexOut;
    out.position = vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}

@fragment
fn fs_sky(in: SkyVertexOut) -> @location(0) vec4f {
    let dir = reconstruct_view_ray(atmosphere, in.uv);
    if atmosphere.sky_mode == 1u {
        let equirect_uv = equirectangular_uv(dir, atmosphere.sky_rotation_radians);
        let radiance = textureSampleLevel(env_equirect, equirect_sampler, equirect_uv, 0.0).rgb
            * atmosphere.sky_intensity;
        let exposed = clamp(radiance * frame.exposure, vec3f(0.0), vec3f(ATMO_MAX_RADIANCE));
        return vec4f(exposed, 1.0);
    }

    let r = clamp_atmosphere_radius(BOTTOM_RADIUS + atmosphere.camera_altitude_km);
    let dir_local = vec3f(
        dot(dir, atmosphere.sky_view_basis_x),
        dir.y,
        dot(dir, atmosphere.sky_view_basis_z),
    );
    let sky_uv = from_unit_to_sub_uvs(sky_view_dir_to_uv(r, dir_local), SKY_VIEW_DIMS);
    var radiance = textureSampleLevel(sky_view_lut, sky_sampler, sky_uv, 0.0).rgb;

    let sun_dir = atmo_safe_normalize(atmosphere.sun_direction, vec3f(0.0, 1.0, 0.0));
    let cos_angle = dot(dir, sun_dir);
    let cos_radius = cos(atmosphere.sun_angular_radius);
    let edge_width = max(fwidth(cos_angle), 1e-7);

    if cos_angle > cos_radius - edge_width {
        let origin = vec3f(0.0, r, 0.0);
        if ray_sphere_intersect_nearest(origin, dir, BOTTOM_RADIUS) < 0.0 {
            let transmittance = sample_transmittance_lut(transmittance_lut, sky_sampler, r, dir.y);
            let sin_angle = sqrt(max(1.0 - cos_angle * cos_angle, 0.0));
            let sin_radius = max(sin(atmosphere.sun_angular_radius), 1e-6);
            let radial = clamp(sin_angle / sin_radius, 0.0, 1.0);
            let mu = sqrt(max(1.0 - radial * radial, 0.0));
            // Normalized Eddington limb darkening: mean intensity over disk is 1.0.
            let limb = 0.5 + 0.75 * mu;
            let solid_angle = ATMO_PI * atmosphere.sun_angular_radius * atmosphere.sun_angular_radius;
            let disk_radiance = (atmosphere.solar_irradiance / max(solid_angle, 1e-10)) * limb;
            let edge_aa = smoothstep(cos_radius - edge_width, cos_radius + edge_width, cos_angle);
            radiance += transmittance * disk_radiance * edge_aa;
        }
    }

    let exposed = clamp(radiance * frame.exposure, vec3f(0.0), vec3f(ATMO_MAX_RADIANCE));
    return vec4f(exposed, 1.0);
}
