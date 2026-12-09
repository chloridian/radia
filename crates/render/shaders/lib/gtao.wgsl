struct GtaoUniforms {
    viewport_size: vec2u,
    viewport_pixel_size: vec2f,

    depth_unpack_consts: vec2f,
    camera_tan_half_fov: vec2f,

    ndc_to_view_mul: vec2f,
    ndc_to_view_add: vec2f,

    ndc_to_view_mul_x_pixel_size: vec2f,
    radius: f32,
    falloff_range: f32,
    max_mip: u32,
    power: f32,

    denoise_blur_beta: f32,
    sample_distribution_power: f32,
    thin_occluder_compensation: f32,
    depth_mip_offset: f32,

    noise_index: u32,
    slice_count: u32,
    steps_per_slice: u32,
    _pad0: u32,

    _pad1: u32,
    _pad2: u32,

    view_row0: vec4f,
    view_row1: vec4f,
    view_row2: vec4f,
}

const XE_GTAO_OCCLUSION_TERM_SCALE: f32 = 1.5;

@group(0) @binding(0) var<uniform> params: GtaoUniforms;
