struct ShadowMaskParams {
    inv_view_projection: mat4x4f,
    camera_position: vec3f,
    width: u32,
    height: u32,
    blocker_samples: u32,
    pcf_samples: u32,
    max_penumbra: f32,
    min_filter_texels: f32,
    cone_tan: f32,
    blocker_distance_scale: f32,
    max_compare_offset: f32,
    max_compare_offset_fraction: f32,
    normal_bias_texels: f32,
    normal_slope_bias_texels: f32,
    depth_bias_texels: f32,
    fade_fraction: f32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

const FIBONACCI_STEP: mat2x2f = mat2x2f(-0.737368878, 0.675490294, -0.675490294, -0.737368878);
const IGN_FRAME_OFFSET: f32 = 5.588238;
const IGN_MAGIC: vec3f = vec3f(0.06711056, 0.00583715, 52.9829189);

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

fn first_sample_direction(coord: vec2i) -> vec2f {
    let pixel = vec2f(coord) + f32(shadows.temporal_frame) * IGN_FRAME_OFFSET;
    let noise = fract(IGN_MAGIC.z * fract(dot(pixel, IGN_MAGIC.xy)));
    let angle = noise * 2.0 * PI;
    return vec2f(cos(angle), sin(angle));
}

fn sample_cascade_pcss(
    world_pos: vec3f,
    normal: vec3f,
    to_light: vec3f,
    cascade: u32,
    first_direction: vec2f,
) -> f32 {
    let texel_size = shadows.texel_sizes[cascade];
    let depth_range = max(shadows.depth_ranges[cascade], 1.0);
    let n_dot_l = saturate(dot(normal, to_light));
    let slope_factor = sqrt(saturate(1.0 - n_dot_l * n_dot_l));
    let normal_bias = texel_size * (mask_params.normal_bias_texels + mask_params.normal_slope_bias_texels * slope_factor);
    let clip = shadows.view_projections[cascade] * vec4f(world_pos + normal * normal_bias, 1.0);
    let ndc = clip.xyz / clip.w;
    let uv = vec2f(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if any(uv < vec2f(0.0)) || any(uv > vec2f(1.0)) || ndc.z <= 0.0 || ndc.z >= 1.0 {
        return 1.0;
    }

    let receiver_z = ndc.z - texel_size * mask_params.depth_bias_texels / depth_range;
    let resolution = f32(shadows.resolution);
    let uv_per_m = 1.0 / (texel_size * resolution);
    let layer = i32(cascade);
    let light_tan = tan(shadows.sun_angular_radius);
    let max_blocker_m = mask_params.max_penumbra / (2.0 * light_tan);
    let min_filter_m = mask_params.min_filter_texels * texel_size;
    let search_m = max(min(receiver_z * depth_range, max_blocker_m) * light_tan, min_filter_m);
    let max_texel = vec2i(i32(shadows.resolution) - 1);

    var blocker_sum = 0.0;
    var blocker_count = 0.0;
    var direction = first_direction;
    for (var i = 0u; i < mask_params.blocker_samples; i += 1u) {
        let dist_norm = f32(i) / f32(mask_params.blocker_samples);
        let radial_m = dist_norm * search_m;
        let sample_uv = uv + direction * (radial_m * uv_per_m);
        direction = FIBONACCI_STEP * direction;
        let texel = vec2i(floor(sample_uv * resolution));
        if any(texel < vec2i(0)) || any(texel > max_texel) {
            continue;
        }
        let cone_z = receiver_z - radial_m / (mask_params.cone_tan * depth_range);
        let depth = textureLoad(shadow_map, texel, layer, 0);
        if depth < cone_z {
            blocker_sum += depth;
            blocker_count += 1.0;
        }
    }
    if blocker_count == 0.0 {
        return 1.0;
    }

    let average_blocker = blocker_sum / blocker_count;
    let blocker_m = min((receiver_z - average_blocker) * depth_range * mask_params.blocker_distance_scale, max_blocker_m);
    let filter_m = blocker_m * light_tan;
    let sampling_m = max(filter_m, min_filter_m);
    let max_offset_m = min(mask_params.max_compare_offset, mask_params.max_compare_offset_fraction * blocker_m);

    var lit = 0.0;
    var taken = 0.0;
    direction = first_direction;
    for (var i = 0u; i < mask_params.pcf_samples; i += 1u) {
        let dist_norm = sqrt((f32(i) + 0.5) / f32(mask_params.pcf_samples));
        let sample_uv = uv + direction * (dist_norm * sampling_m * uv_per_m);
        direction = FIBONACCI_STEP * direction;
        if any(sample_uv < vec2f(0.0)) || any(sample_uv > vec2f(1.0)) {
            continue;
        }
        let offset_m = min(filter_m * dist_norm / mask_params.cone_tan, max_offset_m);
        let compare_z = receiver_z - offset_m / depth_range;
        lit += textureSampleCompareLevel(shadow_map, shadow_sampler, sample_uv, layer, compare_z);
        taken += 1.0;
    }
    return select(1.0, lit / taken, taken > 0.0);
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
    let max_dist = shadows.cascade_splits[3];
    let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
    let normal = safe_normalize(textureLoad(depth_normals, coord, 0).rgb * 2.0 - 1.0, to_light);

    var shadow = 1.0;
    if view_depth > 0.0 && view_depth < max_dist {
        let first_direction = first_sample_direction(coord);
        let cascade = select_cascade(shadows.cascade_splits, shadows.max_cascades, view_depth);
        let blend = cascade_blend_weight(
            shadows.cascade_splits,
            shadows.max_cascades,
            shadows.blend_fraction,
            view_depth,
            cascade,
        );
        var cascade_shadow = sample_cascade_pcss(world_pos, normal, to_light, cascade, first_direction);
        if blend > 0.0 {
            let next_shadow = sample_cascade_pcss(world_pos, normal, to_light, cascade + 1u, first_direction);
            cascade_shadow = mix(cascade_shadow, next_shadow, blend);
        }
        let dist_fade = smoothstep(max_dist * (1.0 - mask_params.fade_fraction), max_dist, view_depth);
        shadow = mix(cascade_shadow, 1.0, dist_fade);
    }

    if shadows.contact_enabled != 0u {
        let n_dot_l = saturate(dot(normal, to_light));
        let ndotl_weight = smoothstep(0.0, 0.18, n_dot_l);
        let raw_contact = textureLoad(contact_shadow_map, coord, 0).r;
        let contact = mix(1.0, raw_contact, ndotl_weight);
        shadow = min(shadow, contact);
    }

    textureStore(dst_shadow, coord, vec4f(shadow, 0.0, 0.0, 0.0));
}
