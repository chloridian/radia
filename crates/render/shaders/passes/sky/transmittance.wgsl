const TRANSMITTANCE_STEPS: u32 = 40u;

@group(0) @binding(0) var transmittance_lut: texture_storage_2d<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_sky_transmittance(@builtin(global_invocation_id) gid: vec3u) {
    let dims = textureDimensions(transmittance_lut);
    if gid.x >= dims.x || gid.y >= dims.y {
        return;
    }

    let uv = vec2f(gid.xy) / max(vec2f(dims - vec2u(1u)), vec2f(1.0));
    let params = uv_to_transmittance_params(uv);
    let r = params.x;
    let cos_theta = params.y;
    let sin_theta = sqrt(max(1.0 - cos_theta * cos_theta, 0.0));

    let origin = vec3f(0.0, r, 0.0);
    let dir = vec3f(sin_theta, cos_theta, 0.0);
    let t_max = ray_sphere_intersect_nearest(origin, dir, TOP_RADIUS);
    if t_max <= 0.0 {
        textureStore(transmittance_lut, vec2i(gid.xy), vec4f(1.0, 1.0, 1.0, 1.0));
        return;
    }

    var optical_depth = vec3f(0.0);
    var t_prev = 0.0;
    let inv_steps = 1.0 / f32(TRANSMITTANCE_STEPS);
    for (var i = 0u; i < TRANSMITTANCE_STEPS; i += 1u) {
        let u_next = f32(i + 1u) * inv_steps;
        let t_next = u_next * u_next * t_max;
        let dt = t_next - t_prev;
        let t_mid = t_prev + dt * 0.5;
        t_prev = t_next;

        let p = origin + dir * t_mid;
        let medium = sample_medium(length(p) - BOTTOM_RADIUS);
        optical_depth += medium.extinction * dt;
    }

    let transmittance = clamp(exp(-optical_depth), vec3f(0.0), vec3f(1.0));
    textureStore(transmittance_lut, vec2i(gid.xy), vec4f(transmittance, 1.0));
}
