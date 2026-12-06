const PI: f32 = 3.14159265358979;
const SH_WORKGROUP_SIZE: u32 = 64u;

@group(0) @binding(0) var env_mip2: texture_2d_array<f32>;
@group(0) @binding(1) var<storage, read_write> irradiance_sh: array<vec4f, 9>;

var<workgroup> sh_accum: array<array<vec4f, 9>, 64>;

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

@compute @workgroup_size(64, 1, 1)
fn cs_ibl_irradiance_sh(@builtin(local_invocation_index) lid: u32) {
    let dims = textureDimensions(env_mip2);
    let face_texels = dims.x * dims.y;
    let total_texels = face_texels * 6u;

    var local_sh: array<vec3f, 9>;
    for (var k = 0u; k < 9u; k += 1u) {
        local_sh[k] = vec3f(0.0);
    }
    var local_weight = 0.0;

    for (var idx = lid; idx < total_texels; idx += SH_WORKGROUP_SIZE) {
        let face = idx / face_texels;
        let rem = idx - face * face_texels;
        let y = rem / dims.x;
        let x = rem - y * dims.x;

        let uv = (vec2f(f32(x), f32(y)) + vec2f(0.5)) / vec2f(dims) * 2.0 - vec2f(1.0);
        let n = cube_face_direction(face, uv);
        let d_omega = 4.0 / pow(1.0 + uv.x * uv.x + uv.y * uv.y, 1.5);
        let radiance = textureLoad(env_mip2, vec2i(i32(x), i32(y)), i32(face), 0).rgb;
        let weighted = radiance * d_omega;

        local_sh[0] += weighted * 0.28209479;
        local_sh[1] += weighted * (0.48860251 * n.y);
        local_sh[2] += weighted * (0.48860251 * n.z);
        local_sh[3] += weighted * (0.48860251 * n.x);
        local_sh[4] += weighted * (1.09254843 * n.x * n.y);
        local_sh[5] += weighted * (1.09254843 * n.y * n.z);
        local_sh[6] += weighted * (0.31539157 * (3.0 * n.z * n.z - 1.0));
        local_sh[7] += weighted * (1.09254843 * n.x * n.z);
        local_sh[8] += weighted * (0.54627422 * (n.x * n.x - n.y * n.y));
        local_weight += d_omega;
    }

    for (var k = 0u; k < 9u; k += 1u) {
        sh_accum[lid][k] = vec4f(local_sh[k], select(0.0, local_weight, k == 0u));
    }
    workgroupBarrier();

    for (var stride = SH_WORKGROUP_SIZE >> 1u; stride > 0u; stride >>= 1u) {
        if lid < stride {
            for (var k = 0u; k < 9u; k += 1u) {
                sh_accum[lid][k] += sh_accum[lid + stride][k];
            }
        }
        workgroupBarrier();
    }

    if lid == 0u {
        let total_weight = max(sh_accum[0][0].w, 1e-6);
        let norm = 4.0 * PI / total_weight;
        let w0 = PI * norm;
        let w1 = (2.0 * PI / 3.0) * norm;
        let w2 = (PI / 4.0) * norm;

        irradiance_sh[0] = vec4f(sh_accum[0][0].rgb * w0, 0.0);
        irradiance_sh[1] = vec4f(sh_accum[0][1].rgb * w1, 0.0);
        irradiance_sh[2] = vec4f(sh_accum[0][2].rgb * w1, 0.0);
        irradiance_sh[3] = vec4f(sh_accum[0][3].rgb * w1, 0.0);
        irradiance_sh[4] = vec4f(sh_accum[0][4].rgb * w2, 0.0);
        irradiance_sh[5] = vec4f(sh_accum[0][5].rgb * w2, 0.0);
        irradiance_sh[6] = vec4f(sh_accum[0][6].rgb * w2, 0.0);
        irradiance_sh[7] = vec4f(sh_accum[0][7].rgb * w2, 0.0);
        irradiance_sh[8] = vec4f(sh_accum[0][8].rgb * w2, 0.0);
    }
}
