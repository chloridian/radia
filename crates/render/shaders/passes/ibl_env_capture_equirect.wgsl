@group(0) @binding(0) var<uniform> atmosphere: AtmosphereUniforms;
@group(0) @binding(1) var env_equirect: texture_2d<f32>;
@group(0) @binding(2) var env_sampler: sampler;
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
fn cs_ibl_env_capture_equirect(@builtin(global_invocation_id) gid: vec3u) {
    let dims = textureDimensions(env_cube_mip0);
    if gid.x >= dims.x || gid.y >= dims.y || gid.z >= 6u {
        return;
    }

    let uv = (vec2f(gid.xy) + vec2f(0.5)) / vec2f(dims) * 2.0 - vec2f(1.0);
    let dir = cube_face_direction(gid.z, uv);
    let equirect_uv = equirectangular_uv(dir, atmosphere.sky_rotation_radians);
    let sampled = textureSampleLevel(env_equirect, env_sampler, equirect_uv, 0.0).rgb;
    let radiance = clamp(
        sampled * atmosphere.sky_intensity,
        vec3f(0.0),
        vec3f(ATMO_MAX_RADIANCE),
    );
    textureStore(env_cube_mip0, vec2i(gid.xy), i32(gid.z), vec4f(radiance, 1.0));
}
