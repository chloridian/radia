struct GtaoUniforms {
    viewport_size: vec2u,
    viewport_pixel_size: vec2f,

    depth_unpack_consts: vec2f,
    camera_tan_half_fov: vec2f,

    ndc_to_view_mul: vec2f,
    ndc_to_view_add: vec2f,

    ndc_to_view_mul_x_pixel_size: vec2f,
    effect_radius: f32,
    effect_falloff_range: f32,

    radius_multiplier: f32,
    max_mip: u32,
    final_value_power: f32,
    denoise_blur_beta: f32,

    sample_distribution_power: f32,
    thin_occluder_compensation: f32,
    depth_mip_sampling_offset: f32,
    noise_index: u32,
}

const XE_GTAO_OCCLUSION_TERM_SCALE: f32 = 1.5;

@group(0) @binding(0) var<uniform> params: GtaoUniforms;
@group(0) @binding(1) var src_ao: texture_2d<f32>;
@group(0) @binding(2) var src_edges: texture_2d<u32>;
@group(0) @binding(3) var point_sampler: sampler;
@group(0) @binding(4) var dst_ao: texture_storage_2d<r32float, write>;

fn xe_gtao_unpack_edges(packed_val: u32) -> vec4f {
    return vec4f(
        f32((packed_val >> 6u) & 0x03u),
        f32((packed_val >> 4u) & 0x03u),
        f32((packed_val >> 2u) & 0x03u),
        f32(packed_val & 0x03u),
    ) * (1.0 / 3.0);
}

fn xe_gtao_add_sample(
    ssao_value: f32,
    edge_value: f32,
    sum: ptr<function, f32>,
    sum_weight: ptr<function, f32>,
) {
    *sum += edge_value * ssao_value;
    *sum_weight += edge_value;
}

fn xe_gtao_denoise(pix_coord_base: vec2u, final_apply: bool) {
    if pix_coord_base.x >= params.viewport_size.x || pix_coord_base.y >= params.viewport_size.y {
        return;
    }

    let blur_amount = select(params.denoise_blur_beta / 5.0, params.denoise_blur_beta, final_apply);
    let diag_weight = 0.85 * 0.5;

    let gather_center = vec2f(pix_coord_base) * params.viewport_pixel_size;
    let edges_q0 = textureGather(0, src_edges, point_sampler, gather_center, vec2i(0, 0));
    let edges_q1 = textureGather(0, src_edges, point_sampler, gather_center, vec2i(2, 0));
    let edges_q2 = textureGather(0, src_edges, point_sampler, gather_center, vec2i(1, 2));

    let vis_q0 = textureGather(0, src_ao, point_sampler, gather_center, vec2i(0, 0));
    let vis_q1 = textureGather(0, src_ao, point_sampler, gather_center, vec2i(2, 0));
    let vis_q2 = textureGather(0, src_ao, point_sampler, gather_center, vec2i(0, 2));
    let vis_q3 = textureGather(0, src_ao, point_sampler, gather_center, vec2i(2, 2));

    for (var side = 0u; side < 2u; side += 1u) {
        let pix_coord = vec2u(pix_coord_base.x + side, pix_coord_base.y);
        if pix_coord.x >= params.viewport_size.x {
            continue;
        }
        let is_left = side == 0u;

        let edges_l_lrtb = xe_gtao_unpack_edges(select(edges_q0.y, edges_q0.x, is_left));
        let edges_t_lrtb = xe_gtao_unpack_edges(select(edges_q1.w, edges_q0.z, is_left));
        let edges_r_lrtb = xe_gtao_unpack_edges(select(edges_q1.y, edges_q1.x, is_left));
        let edges_b_lrtb = xe_gtao_unpack_edges(select(edges_q2.z, edges_q2.w, is_left));

        var edges_c_lrtb = xe_gtao_unpack_edges(select(edges_q1.x, edges_q0.y, is_left));
        edges_c_lrtb *= vec4f(edges_l_lrtb.y, edges_r_lrtb.x, edges_t_lrtb.w, edges_b_lrtb.z);

        let leak_threshold = 2.5;
        let leak_strength = 0.5;
        let edginess = (
            saturate(4.0 - leak_threshold - dot(edges_c_lrtb, vec4f(1.0))) / (4.0 - leak_threshold)
        ) * leak_strength;
        edges_c_lrtb = saturate(edges_c_lrtb + edginess);

        let weight_tl = diag_weight * (edges_c_lrtb.x * edges_l_lrtb.z + edges_c_lrtb.z * edges_t_lrtb.x);
        let weight_tr = diag_weight * (edges_c_lrtb.z * edges_t_lrtb.y + edges_c_lrtb.y * edges_r_lrtb.z);
        let weight_bl = diag_weight * (edges_c_lrtb.w * edges_b_lrtb.x + edges_c_lrtb.x * edges_l_lrtb.w);
        let weight_br = diag_weight * (edges_c_lrtb.y * edges_r_lrtb.w + edges_c_lrtb.w * edges_b_lrtb.y);

        let ssao_value = select(vis_q1.x, vis_q0.y, is_left);
        let ssao_value_l = select(vis_q0.y, vis_q0.x, is_left);
        let ssao_value_t = select(vis_q1.w, vis_q0.z, is_left);
        let ssao_value_r = select(vis_q1.y, vis_q1.x, is_left);
        let ssao_value_b = select(vis_q3.w, vis_q2.z, is_left);
        let ssao_value_tl = select(vis_q0.z, vis_q0.w, is_left);
        let ssao_value_br = select(vis_q3.z, vis_q3.w, is_left);
        let ssao_value_tr = select(vis_q1.z, vis_q1.w, is_left);
        let ssao_value_bl = select(vis_q2.z, vis_q2.w, is_left);

        var sum_weight = blur_amount;
        var sum = ssao_value * sum_weight;

        xe_gtao_add_sample(ssao_value_l, edges_c_lrtb.x, &sum, &sum_weight);
        xe_gtao_add_sample(ssao_value_r, edges_c_lrtb.y, &sum, &sum_weight);
        xe_gtao_add_sample(ssao_value_t, edges_c_lrtb.z, &sum, &sum_weight);
        xe_gtao_add_sample(ssao_value_b, edges_c_lrtb.w, &sum, &sum_weight);

        xe_gtao_add_sample(ssao_value_tl, weight_tl, &sum, &sum_weight);
        xe_gtao_add_sample(ssao_value_tr, weight_tr, &sum, &sum_weight);
        xe_gtao_add_sample(ssao_value_bl, weight_bl, &sum, &sum_weight);
        xe_gtao_add_sample(ssao_value_br, weight_br, &sum, &sum_weight);

        var ao_term = sum / sum_weight;
        if final_apply {
            ao_term = saturate(ao_term * XE_GTAO_OCCLUSION_TERM_SCALE);
        }
        textureStore(dst_ao, vec2i(pix_coord), vec4f(ao_term, 0.0, 0.0, 0.0));
    }
}

@compute @workgroup_size(8, 8, 1)
fn cs_gtao_denoise_pass(@builtin(global_invocation_id) gid: vec3u) {
    xe_gtao_denoise(gid.xy * vec2u(2u, 1u), false);
}

@compute @workgroup_size(8, 8, 1)
fn cs_gtao_denoise_final(@builtin(global_invocation_id) gid: vec3u) {
    xe_gtao_denoise(gid.xy * vec2u(2u, 1u), true);
}
