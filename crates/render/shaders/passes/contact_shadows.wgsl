struct ContactShadowParams {
    inv_view_projection: mat4x4f,
    view_projection: mat4x4f,
    to_light: vec3f,
    near: f32,
    width: u32,
    height: u32,
    steps: u32,
    _pad: u32,
}

@group(0) @binding(0) var<uniform> params: ContactShadowParams;
@group(0) @binding(1) var depth_tex: texture_depth_2d;
@group(0) @binding(2) var dst_mask: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_contact_shadows(@builtin(global_invocation_id) id: vec3u) {
    if id.x >= params.width || id.y >= params.height {
        return;
    }

    let coord = vec2i(id.xy);
    let surface_depth = textureLoad(depth_tex, coord, 0);
    if surface_depth <= 0.0 {
        textureStore(dst_mask, coord, vec4f(1.0, 0.0, 0.0, 0.0));
        return;
    }

    let dims = vec2f(f32(params.width), f32(params.height));
    let uv = (vec2f(id.xy) + vec2f(0.5)) / dims;
    let ndc = vec4f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, surface_depth, 1.0);
    let world_h = params.inv_view_projection * ndc;
    let world_pos = world_h.xyz / world_h.w;

    let view_dist = params.near / max(surface_depth, 1e-6);
    let ray_len = clamp(view_dist * 0.04, 0.08, 0.6);
    let start_offset = clamp(view_dist * 0.005, 0.012, 0.06);
    let ray_origin = world_pos + params.to_light * start_offset;

    let clip_start = params.view_projection * vec4f(ray_origin, 1.0);
    let clip_end = params.view_projection * vec4f(ray_origin + params.to_light * ray_len, 1.0);

    let jitter = fract(52.9829189 * fract(dot(vec2f(coord), vec2f(0.06711056, 0.00583715))));
    let max_coord = vec2i(i32(params.width) - 1, i32(params.height) - 1);
    let inv_steps = 1.0 / f32(max(params.steps, 1u));

    var visibility = 1.0;
    for (var i = 0u; i < params.steps; i = i + 1u) {
        let t = (f32(i) + jitter) * inv_steps;
        let clip = mix(clip_start, clip_end, t);
        if clip.w <= 1e-6 {
            break;
        }
        let sample_ndc = clip.xyz / clip.w;
        let sample_uv = vec2f(sample_ndc.x * 0.5 + 0.5, 0.5 - sample_ndc.y * 0.5);
        let ray_z = sample_ndc.z;
        if sample_uv.x < 0.0 || sample_uv.x > 1.0 || sample_uv.y < 0.0 || sample_uv.y > 1.0 || ray_z <= 0.0 {
            break;
        }

        let sample_coord = clamp(vec2i(floor(sample_uv * dims)), vec2i(0), max_coord);
        if all(sample_coord == coord) {
            continue;
        }
        let scene_z = textureLoad(depth_tex, sample_coord, 0);
        if scene_z <= 0.0 {
            continue;
        }

        let ray_linear = params.near / ray_z;
        let scene_linear = params.near / scene_z;
        let delta = ray_linear - scene_linear;
        let bias = clamp(ray_linear * 0.005, 0.015, 0.06);
        let thickness = clamp(ray_linear * 0.02, 0.03, 0.16);
        if delta > bias && delta < thickness {
            let end_fade = 1.0 - smoothstep(0.75, 1.0, t);
            let edge_dist = min(min(sample_uv.x, 1.0 - sample_uv.x), min(sample_uv.y, 1.0 - sample_uv.y));
            let edge_fade = smoothstep(0.0, 0.05, edge_dist);
            visibility = min(visibility, 1.0 - end_fade * edge_fade);
            if visibility <= 0.01 {
                break;
            }
        }
    }

    textureStore(dst_mask, coord, vec4f(visibility, 0.0, 0.0, 0.0));
}
