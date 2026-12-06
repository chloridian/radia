@group(0) @binding(0) var<uniform> atmosphere: AtmosphereUniforms;
@group(0) @binding(1) var sky_view_lut: texture_2d<f32>;
@group(0) @binding(2) var lut_sampler: sampler;
@group(0) @binding(3) var env_cube_mip0: texture_storage_2d_array<rgba16float, write>;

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

@compute @workgroup_size(8, 8, 1)
fn cs_ibl_env_capture(@builtin(global_invocation_id) gid: vec3u) {
    let dims = textureDimensions(env_cube_mip0);
    if gid.x >= dims.x || gid.y >= dims.y || gid.z >= 6u {
        return;
    }

    let uv = (vec2f(gid.xy) + vec2f(0.5)) / vec2f(dims) * 2.0 - vec2f(1.0);
    let dir = cube_face_direction(gid.z, uv);
    let r = clamp_atmosphere_radius(BOTTOM_RADIUS + atmosphere.camera_altitude_km);
    let dir_local = vec3f(
        dot(dir, atmosphere.sky_view_basis_x),
        dir.y,
        dot(dir, atmosphere.sky_view_basis_z),
    );
    let sky_uv = from_unit_to_sub_uvs(sky_view_dir_to_uv(r, dir_local), SKY_VIEW_DIMS);
    let radiance = clamp(
        textureSampleLevel(sky_view_lut, lut_sampler, sky_uv, 0.0).rgb,
        vec3f(0.0),
        vec3f(ATMO_MAX_RADIANCE),
    );
    textureStore(env_cube_mip0, vec2i(gid.xy), i32(gid.z), vec4f(radiance, 1.0));
}
