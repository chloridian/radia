struct ShadowMaskParams {
    inv_view_projection: mat4x4f,
    camera_position: vec3f,
    width: u32,
    jitter_texels: vec2f,
    height: u32,
    _pad: u32,
}

@group(0) @binding(1) var<uniform> shadows: ShadowUniforms;
@group(0) @binding(2) var<uniform> mask_params: ShadowMaskParams;
@group(0) @binding(3) var depth_tex: texture_depth_2d;
@group(0) @binding(4) var shadow_map: texture_depth_2d_array;
@group(0) @binding(5) var shadow_sampler: sampler_comparison;
@group(0) @binding(6) var contact_shadow_map: texture_2d<f32>;
@group(0) @binding(7) var dst_shadow: texture_storage_2d<r32float, write>;
@group(0) @binding(8) var depth_normals: texture_2d<f32>;

fn reconstruct_world_pos(coord: vec2i, z: f32, dims: vec2f) -> vec3f {
    let uv = (vec2f(coord) + vec2f(0.5)) / dims;
    let ndc = vec2f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let h = mask_params.inv_view_projection * vec4f(ndc, z, 1.0);
    return h.xyz / h.w;
}

fn evaluate_cascade(
    world_pos: vec3f,
    normal: vec3f,
    to_light: vec3f,
    cascade: u32,
) -> f32 {
    return sample_cascade_pcf(
        shadow_map,
        shadow_sampler,
        shadows.view_projections[cascade],
        shadows.texel_sizes[cascade],
        shadows.depth_ranges[cascade],
        shadows.resolution,
        to_light,
        world_pos,
        normal,
        cascade,
        mask_params.jitter_texels,
    );
}

@compute @workgroup_size(8, 8, 1)
fn cs_shadow_mask(@builtin(global_invocation_id) gid: vec3u) {
    if gid.x >= mask_params.width || gid.y >= mask_params.height {
        return;
    }

    let coord = vec2i(gid.xy);
    let z = textureLoad(depth_tex, coord, 0);
    if z <= 0.0 || shadows.enabled == 0u {
        textureStore(dst_shadow, coord, vec4f(1.0, 0.0, 0.0, 0.0));
        return;
    }

    let dims = vec2f(f32(mask_params.width), f32(mask_params.height));
    let world_pos = reconstruct_world_pos(coord, z, dims);
    let view_depth = dot(world_pos - mask_params.camera_position, shadows.camera_forward);
    if view_depth <= 0.0 || view_depth >= shadows.cascade_splits[3] {
        textureStore(dst_shadow, coord, vec4f(1.0, 0.0, 0.0, 0.0));
        return;
    }

    let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
    let normal = safe_normalize(textureLoad(depth_normals, coord, 0).rgb * 2.0 - 1.0, to_light);

    let cascade = select_cascade(shadows.cascade_splits, view_depth);
    let blend = cascade_blend_weight(shadows.cascade_splits, shadows.blend_fraction, view_depth, cascade);
    var shadow = evaluate_cascade(world_pos, normal, to_light, cascade);
    if blend > 0.0 && cascade < 3u {
        let next_shadow = evaluate_cascade(world_pos, normal, to_light, cascade + 1u);
        shadow = mix(shadow, next_shadow, blend);
    }

    if shadows.contact_enabled != 0u {
        let n_dot_l = saturate(dot(normal, to_light));
        let dist_weight = 1.0 - smoothstep(8.0, 18.0, view_depth);
        let ndotl_weight = smoothstep(0.0, 0.18, n_dot_l);
        let contact_weight = dist_weight * ndotl_weight;
        let raw_contact = textureLoad(contact_shadow_map, coord, 0).r;
        let contact = mix(1.0, raw_contact, contact_weight);
        shadow = min(shadow, contact);
    }

    let max_dist = shadows.cascade_splits[3];
    let dist_fade = smoothstep(max_dist * 0.85, max_dist, view_depth);
    let final_shadow = mix(shadow, 1.0, dist_fade);
    textureStore(dst_shadow, coord, vec4f(final_shadow, 0.0, 0.0, 0.0));
}
