use std::num::{NonZeroU32, NonZeroU64};

use crate::{
    device::{ErrorScope, TEXTURE_SLOTS},
    pass::Pipeline,
    passes::{
        ao::{AO_HISTORY_FORMAT, AO_PYRAMID_FORMAT, AO_TRACE_FORMAT},
        bloom::BLOOM_FORMAT,
        clouds::{CLOUD_NOISE_FORMAT, CLOUD_SHADOW_FORMAT, CLOUD_TARGET_FORMAT},
        ibl::IBL_LUT_FORMAT,
        shadows::ContactShadowParams,
        sky::ATMOSPHERE_LUT_FORMAT,
        taa::{HDR_TAA_FORMAT, LINEAR_DEPTH_FORMAT, TAA_HISTORY_FORMAT},
    },
    scene::VertexAttributes,
    shader::{self, Program, ShaderError, Sources},
};

pub(crate) const SCENE_COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(crate) const BRIGHTNESS: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
pub(crate) const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
pub(crate) const SHADOW_DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth16Unorm;
pub(crate) const DEPTH_NORMALS: wgpu::TextureFormat = wgpu::TextureFormat::Rgb10a2Unorm;
pub(crate) const VELOCITY: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;
pub(crate) const HIZ: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
pub(crate) const CONTACT_SHADOWS: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;
pub(crate) const SHADOW_MASK: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
pub(crate) const DISPLAY: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub(crate) const WINDOW_FORMATS: [wgpu::TextureFormat; 2] =
    [wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Rgba8Unorm];

const POSITION_BUFFER: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: size_of::<[f32; 3]>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![0 => Float32x3],
};
const FRAME_BUFFER: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: size_of::<VertexAttributes>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![1 => Uint32],
};
const SURFACE_BUFFER: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: size_of::<VertexAttributes>() as u64,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![1 => Uint32, 2 => Float32x2],
};

#[derive(Clone)]
pub(crate) struct Layouts {
    pub(crate) frame: wgpu::BindGroupLayout,
    pub(crate) scene: wgpu::BindGroupLayout,
    pub(crate) textures: wgpu::BindGroupLayout,
    pub(crate) shadows: wgpu::BindGroupLayout,
    pub(crate) shadow_cascade: wgpu::BindGroupLayout,
    pub(crate) shadow_cull: wgpu::BindGroupLayout,
    pub(crate) contact_shadows: wgpu::BindGroupLayout,
    pub(crate) shadow_mask: wgpu::BindGroupLayout,
    pub(crate) shadow_denoise: wgpu::BindGroupLayout,
    pub(crate) exposure_histogram: wgpu::BindGroupLayout,
    pub(crate) exposure_adapt: wgpu::BindGroupLayout,
    pub(crate) bloom: wgpu::BindGroupLayout,
    pub(crate) lens_flare: wgpu::BindGroupLayout,
    pub(crate) tone_map: wgpu::BindGroupLayout,
    pub(crate) copy: wgpu::BindGroupLayout,
    pub(crate) cull: wgpu::BindGroupLayout,
    pub(crate) cull_hiz: wgpu::BindGroupLayout,
    pub(crate) hiz_copy: wgpu::BindGroupLayout,
    pub(crate) hiz_downsample: wgpu::BindGroupLayout,
    pub(crate) ao_pack_mip0: wgpu::BindGroupLayout,
    pub(crate) ao_pack_downsample: wgpu::BindGroupLayout,
    pub(crate) ao_trace: wgpu::BindGroupLayout,
    pub(crate) ao_upsample: wgpu::BindGroupLayout,
    pub(crate) scalar_taa: wgpu::BindGroupLayout,
    pub(crate) hdr_taa: wgpu::BindGroupLayout,
    pub(crate) sky_transmittance: wgpu::BindGroupLayout,
    pub(crate) sky_multiscatter: wgpu::BindGroupLayout,
    pub(crate) sky_view: wgpu::BindGroupLayout,
    pub(crate) sky_aerial: wgpu::BindGroupLayout,
    pub(crate) sky_pass: wgpu::BindGroupLayout,
    pub(crate) ibl_brdf_lut: wgpu::BindGroupLayout,
    pub(crate) ibl_env_capture: wgpu::BindGroupLayout,
    pub(crate) ibl_env_capture_equirect: wgpu::BindGroupLayout,
    pub(crate) ibl_downsample: wgpu::BindGroupLayout,
    pub(crate) ibl_prefilter: wgpu::BindGroupLayout,
    pub(crate) ibl_irradiance_sh: wgpu::BindGroupLayout,
    pub(crate) cloud_noise_3d: wgpu::BindGroupLayout,
    pub(crate) cloud_noise_2d: wgpu::BindGroupLayout,
    pub(crate) cloud_shadow: wgpu::BindGroupLayout,
    pub(crate) cloud_trace: wgpu::BindGroupLayout,
    pub(crate) cloud_reproject: wgpu::BindGroupLayout,
}

impl Layouts {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let uniform = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let storage = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let texture = |filterable, count| wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count,
        };
        let sampler = wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let compute_uniform = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let compute_dynamic_uniform = |min_size| wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: NonZeroU64::new(min_size),
            },
            count: None,
        };
        let compute_storage = |binding, read_only| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let compute_texture = |binding, sample_type| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let compute_unfilterable_texture_3d = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D3,
                multisampled: false,
            },
            count: None,
        };
        let compute_filterable_texture_3d = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D3,
                multisampled: false,
            },
            count: None,
        };
        let compute_depth_array = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2Array,
                multisampled: false,
            },
            count: None,
        };
        let compute_comparison_sampler = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
            count: None,
        };
        let compute_storage_texture = |binding, format| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format,
                view_dimension: wgpu::TextureViewDimension::D2,
            },
            count: None,
        };
        let compute_storage_texture_3d = |binding, format| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format,
                view_dimension: wgpu::TextureViewDimension::D3,
            },
            count: None,
        };
        let compute_storage_texture_2d_array = |binding, format| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::StorageTexture {
                access: wgpu::StorageTextureAccess::WriteOnly,
                format,
                view_dimension: wgpu::TextureViewDimension::D2Array,
            },
            count: None,
        };
        let compute_cube_texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::Cube,
                multisampled: false,
            },
            count: None,
        };
        let compute_texture_2d_array = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2Array,
                multisampled: false,
            },
            count: None,
        };
        let compute_filtering_sampler = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let fragment_filterable_texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let fragment_filterable_cube_texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::Cube,
                multisampled: false,
            },
            count: None,
        };
        let fragment_filterable_texture_3d = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D3,
                multisampled: false,
            },
            count: None,
        };
        let fragment_unfilterable_texture_3d = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D3,
                multisampled: false,
            },
            count: None,
        };
        let fragment_filtering_sampler = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        };
        let fragment_uniform = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let fragment_storage = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let vertex_uniform = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let fragment_unfilterable_texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let fragment_depth_texture = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        Self {
            frame: layout("frame", &[uniform]),
            scene: layout("scene", &[storage(0), storage(1)]),
            textures: layout("textures", &[texture(true, NonZeroU32::new(TEXTURE_SLOTS)), sampler]),
            shadows: layout(
                "shadows",
                &[
                    fragment_uniform(0),
                    fragment_unfilterable_texture(1),
                    fragment_unfilterable_texture(2),
                    fragment_uniform(3),
                    fragment_filterable_cube_texture(4),
                    fragment_filterable_texture(5),
                    fragment_filterable_texture_3d(6),
                    fragment_filtering_sampler(7),
                    fragment_uniform(8),
                    fragment_unfilterable_texture(9),
                    fragment_uniform(10),
                    fragment_filterable_texture(11),
                ],
            ),
            shadow_cascade: layout("shadow cascade", &[vertex_uniform]),
            shadow_cull: layout(
                "shadow cull",
                &[
                    compute_uniform(0),
                    compute_storage(1, true),
                    compute_storage(2, true),
                    compute_storage(3, false),
                    compute_storage(4, false),
                ],
            ),
            contact_shadows: layout(
                "contact shadows",
                &[
                    compute_dynamic_uniform(size_of::<ContactShadowParams>() as u64),
                    compute_texture(1, wgpu::TextureSampleType::Depth),
                    compute_storage_texture(2, CONTACT_SHADOWS),
                ],
            ),
            shadow_mask: layout(
                "shadow mask",
                &[
                    compute_uniform(0),
                    compute_uniform(1),
                    compute_uniform(2),
                    compute_texture(3, wgpu::TextureSampleType::Depth),
                    compute_depth_array(4),
                    compute_comparison_sampler(5),
                    compute_storage_texture(6, SHADOW_MASK),
                    compute_texture(7, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_unfilterable_texture_3d(8),
                ],
            ),
            shadow_denoise: layout(
                "shadow denoise",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(2, wgpu::TextureSampleType::Depth),
                    compute_texture(3, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_storage_texture(4, SHADOW_MASK),
                ],
            ),
            exposure_histogram: layout(
                "exposure histogram",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_storage(2, false),
                ],
            ),
            exposure_adapt: layout(
                "exposure adapt",
                &[compute_uniform(0), compute_storage(1, false), compute_storage(2, false)],
            ),
            bloom: layout(
                "bloom",
                &[
                    fragment_uniform(0),
                    fragment_filterable_texture(1),
                    fragment_filtering_sampler(2),
                    fragment_storage(3),
                ],
            ),
            lens_flare: layout(
                "lens flare",
                &[
                    fragment_uniform(0),
                    fragment_depth_texture(1),
                    fragment_filterable_texture(2),
                    fragment_filtering_sampler(3),
                ],
            ),
            tone_map: layout(
                "tone map",
                &[
                    fragment_unfilterable_texture(0),
                    fragment_filterable_texture(1),
                    fragment_filterable_texture(2),
                    fragment_filtering_sampler(3),
                    fragment_uniform(4),
                    fragment_storage(5),
                    fragment_unfilterable_texture_3d(6),
                ],
            ),
            copy: layout("copy", &[texture(true, None), sampler]),
            cull: layout(
                "cull",
                &[
                    compute_uniform(0),
                    compute_storage(1, true),
                    compute_storage(2, true),
                    compute_storage(3, true),
                    compute_storage(4, false),
                    compute_storage(5, false),
                    compute_storage(6, false),
                ],
            ),
            cull_hiz: layout(
                "cull hiz",
                &[compute_texture(0, wgpu::TextureSampleType::Float { filterable: false })],
            ),
            hiz_copy: layout(
                "hiz copy",
                &[
                    compute_texture(0, wgpu::TextureSampleType::Depth),
                    compute_storage_texture(1, HIZ),
                ],
            ),
            hiz_downsample: layout(
                "hiz downsample",
                &[
                    compute_storage_texture(1, HIZ),
                    compute_texture(2, wgpu::TextureSampleType::Float { filterable: false }),
                ],
            ),
            ao_pack_mip0: layout(
                "ao pack mip0",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Depth),
                    compute_texture(2, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_storage_texture(3, AO_PYRAMID_FORMAT),
                ],
            ),
            ao_pack_downsample: layout(
                "ao pack downsample",
                &[
                    compute_texture(4, wgpu::TextureSampleType::Uint),
                    compute_storage_texture(5, AO_PYRAMID_FORMAT),
                ],
            ),
            ao_trace: layout(
                "ao trace",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Uint),
                    compute_unfilterable_texture_3d(2),
                    compute_storage_texture(3, AO_TRACE_FORMAT),
                ],
            ),
            ao_upsample: layout(
                "ao upsample",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Depth),
                    compute_texture(2, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(3, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(4, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(5, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(6, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(7),
                    compute_storage_texture(8, AO_HISTORY_FORMAT),
                    compute_storage_texture(9, LINEAR_DEPTH_FORMAT),
                ],
            ),
            scalar_taa: layout(
                "scalar taa",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(2, wgpu::TextureSampleType::Depth),
                    compute_texture(3, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(4, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_texture(5, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_filtering_sampler(6),
                    compute_storage_texture(7, TAA_HISTORY_FORMAT),
                    compute_storage_texture(8, LINEAR_DEPTH_FORMAT),
                ],
            ),
            hdr_taa: layout(
                "hdr taa",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(2, wgpu::TextureSampleType::Depth),
                    compute_texture(3, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(4, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(5),
                    compute_storage_texture(6, HDR_TAA_FORMAT),
                    compute_storage(7, true),
                ],
            ),
            sky_transmittance: layout(
                "sky transmittance",
                &[compute_storage_texture(0, ATMOSPHERE_LUT_FORMAT)],
            ),
            sky_multiscatter: layout(
                "sky multiscatter",
                &[
                    compute_texture(0, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(1),
                    compute_storage_texture(2, ATMOSPHERE_LUT_FORMAT),
                ],
            ),
            sky_view: layout(
                "sky view",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_texture(2, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(3),
                    compute_storage_texture(4, ATMOSPHERE_LUT_FORMAT),
                ],
            ),
            sky_aerial: layout(
                "sky aerial",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_texture(2, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(3),
                    compute_storage_texture_3d(4, ATMOSPHERE_LUT_FORMAT),
                ],
            ),
            sky_pass: layout(
                "sky pass",
                &[
                    fragment_uniform(0),
                    fragment_filterable_texture(1),
                    fragment_filterable_texture(2),
                    fragment_filtering_sampler(3),
                    fragment_filterable_texture(4),
                    fragment_filtering_sampler(5),
                    fragment_filterable_texture(6),
                    fragment_filtering_sampler(7),
                ],
            ),
            ibl_brdf_lut: layout("ibl brdf lut", &[compute_storage_texture(0, IBL_LUT_FORMAT)]),
            ibl_env_capture: layout(
                "ibl env capture",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(2),
                    compute_storage_texture_2d_array(3, IBL_LUT_FORMAT),
                    compute_uniform(4),
                    compute_uniform(5),
                    compute_filterable_texture_3d(6),
                    compute_texture(7, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_texture(8, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(9),
                ],
            ),
            ibl_env_capture_equirect: layout(
                "ibl env capture equirect",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(2),
                    compute_storage_texture_2d_array(3, IBL_LUT_FORMAT),
                ],
            ),
            ibl_downsample: layout(
                "ibl downsample",
                &[compute_texture_2d_array(0), compute_storage_texture_2d_array(1, IBL_LUT_FORMAT)],
            ),
            ibl_prefilter: layout(
                "ibl prefilter",
                &[
                    compute_uniform(0),
                    compute_cube_texture(1),
                    compute_filtering_sampler(2),
                    compute_storage_texture_2d_array(3, IBL_LUT_FORMAT),
                ],
            ),
            ibl_irradiance_sh: layout(
                "ibl irradiance sh",
                &[compute_texture_2d_array(0), compute_storage(1, false)],
            ),
            cloud_noise_3d: layout(
                "cloud noise 3d",
                &[compute_storage_texture_3d(0, CLOUD_NOISE_FORMAT)],
            ),
            cloud_noise_2d: layout(
                "cloud noise 2d",
                &[compute_storage_texture(0, CLOUD_NOISE_FORMAT)],
            ),
            cloud_shadow: layout(
                "cloud shadow",
                &[
                    compute_uniform(0),
                    compute_filterable_texture_3d(1),
                    compute_filterable_texture_3d(2),
                    compute_texture(3, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(4),
                    compute_storage_texture(5, CLOUD_SHADOW_FORMAT),
                ],
            ),
            cloud_trace: layout(
                "cloud trace",
                &[
                    compute_uniform(0),
                    compute_filterable_texture_3d(1),
                    compute_filterable_texture_3d(2),
                    compute_texture(3, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_texture(4, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_texture(5, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_uniform(6),
                    compute_texture(7, wgpu::TextureSampleType::Depth),
                    compute_unfilterable_texture_3d(8),
                    compute_filtering_sampler(9),
                    compute_filtering_sampler(10),
                    compute_storage_texture(11, CLOUD_TARGET_FORMAT),
                ],
            ),
            cloud_reproject: layout(
                "cloud reproject",
                &[
                    compute_uniform(0),
                    compute_texture(1, wgpu::TextureSampleType::Float { filterable: false }),
                    compute_texture(2, wgpu::TextureSampleType::Float { filterable: true }),
                    compute_filtering_sampler(3),
                    compute_storage_texture(4, CLOUD_TARGET_FORMAT),
                ],
            ),
        }
    }
}

pub(crate) struct FacePipelines {
    normal: Pipeline,
    mirrored: Pipeline,
}

impl FacePipelines {
    pub(crate) fn as_draw(&self) -> DrawPipelines<'_> {
        DrawPipelines { normal: &self.normal, mirrored: &self.mirrored }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DrawPipelines<'p> {
    pub(crate) normal: &'p Pipeline,
    pub(crate) mirrored: &'p Pipeline,
}

impl<'p> DrawPipelines<'p> {
    pub(crate) fn uniform(pipeline: &'p Pipeline) -> Self {
        Self { normal: pipeline, mirrored: pipeline }
    }
}

pub(crate) struct Pipelines {
    pub(crate) depth: FacePipelines,
    pub(crate) shadow_depth: FacePipelines,
    pub(crate) lit: FacePipelines,
    pub(crate) luminance: FacePipelines,
    pub(crate) wireframe: Option<Pipeline>,
    pub(crate) exposure_histogram: wgpu::ComputePipeline,
    pub(crate) exposure_adapt: wgpu::ComputePipeline,
    pub(crate) bloom_downsample: Pipeline,
    pub(crate) bloom_upsample: Pipeline,
    pub(crate) lens_flare: Pipeline,
    pub(crate) tone_map: [Pipeline; 2],
    pub(crate) copy: [Pipeline; 2],
    pub(crate) cull_phase1: wgpu::ComputePipeline,
    pub(crate) cull_phase2: wgpu::ComputePipeline,
    pub(crate) shadow_cull: wgpu::ComputePipeline,
    pub(crate) contact_shadows: wgpu::ComputePipeline,
    pub(crate) shadow_mask: wgpu::ComputePipeline,
    pub(crate) shadow_denoise: wgpu::ComputePipeline,
    pub(crate) hiz_copy: wgpu::ComputePipeline,
    pub(crate) hiz_downsample: wgpu::ComputePipeline,
    pub(crate) ao_pack_mip0: wgpu::ComputePipeline,
    pub(crate) ao_pack_downsample: wgpu::ComputePipeline,
    pub(crate) ao_trace: wgpu::ComputePipeline,
    pub(crate) ao_upsample: wgpu::ComputePipeline,
    pub(crate) scalar_taa: wgpu::ComputePipeline,
    pub(crate) hdr_taa: wgpu::ComputePipeline,
    pub(crate) sky_transmittance: wgpu::ComputePipeline,
    pub(crate) sky_multiscatter: wgpu::ComputePipeline,
    pub(crate) sky_view: wgpu::ComputePipeline,
    pub(crate) sky_aerial: wgpu::ComputePipeline,
    pub(crate) sky_pass: Pipeline,
    pub(crate) ibl_brdf_lut: wgpu::ComputePipeline,
    pub(crate) ibl_env_capture: wgpu::ComputePipeline,
    pub(crate) ibl_env_capture_equirect: wgpu::ComputePipeline,
    pub(crate) ibl_downsample: wgpu::ComputePipeline,
    pub(crate) ibl_prefilter: wgpu::ComputePipeline,
    pub(crate) ibl_irradiance_sh: wgpu::ComputePipeline,
    pub(crate) cloud_noise_shape: wgpu::ComputePipeline,
    pub(crate) cloud_noise_detail: wgpu::ComputePipeline,
    pub(crate) cloud_noise_weather: wgpu::ComputePipeline,
    pub(crate) cloud_shadow: wgpu::ComputePipeline,
    pub(crate) cloud_trace: wgpu::ComputePipeline,
    pub(crate) cloud_reproject: wgpu::ComputePipeline,
}

impl Pipelines {
    pub(crate) fn tone_map_for(&self, format: wgpu::TextureFormat) -> Option<&Pipeline> {
        WINDOW_FORMATS
            .iter()
            .position(|candidate| *candidate == format)
            .map(|index| &self.tone_map[index])
    }

    pub(crate) fn copy_for(&self, format: wgpu::TextureFormat) -> Option<&Pipeline> {
        WINDOW_FORMATS
            .iter()
            .position(|candidate| *candidate == format)
            .map(|index| &self.copy[index])
    }

    pub(crate) fn names(&self) -> Vec<&'static str> {
        let mut names = vec![
            "cull_phase1",
            "cull_phase2",
            "shadow_cull",
            "contact_shadows",
            "shadow_mask",
            "shadow_denoise",
            "hiz_copy",
            "hiz_downsample",
            "ao_pack_mip0",
            "ao_pack_downsample",
            "ao_trace",
            "ao_upsample",
            "scalar_taa",
            "hdr_taa",
            "sky_transmittance",
            "sky_multiscatter",
            "sky_view",
            "sky_aerial",
            "ibl_brdf_lut",
            "ibl_env_capture",
            "ibl_env_capture_equirect",
            "ibl_downsample",
            "ibl_prefilter",
            "ibl_irradiance_sh",
            "cloud_noise_shape",
            "cloud_noise_detail",
            "cloud_noise_weather",
            "cloud_shadow",
            "cloud_trace",
            "cloud_reproject",
            "depth_prepass",
            "depth_prepass_mirrored",
            "shadow_depth",
            "shadow_depth_mirrored",
            "lit",
            "lit_mirrored",
            "luminance",
            "luminance_mirrored",
            "sky_pass",
            "exposure_histogram",
            "exposure_adapt",
            "bloom_downsample",
            "bloom_upsample",
            "lens_flare",
            "tone_map_bgra8",
            "tone_map_rgba8",
            "copy_bgra8",
            "copy_rgba8",
        ];
        if self.wireframe.is_some() {
            names.push("wireframe");
        }
        names
    }
}

pub(crate) fn build(
    device: &wgpu::Device,
    layouts: &Layouts,
    wireframe: bool,
    sources: &Sources,
    cache: Option<&wgpu::PipelineCache>,
) -> Result<Pipelines, ShaderError> {
    let opaque = compile(device, sources, &shader::OPAQUE)?;
    let exposure_histogram_module = compile(device, sources, &shader::POST_EXPOSURE_HISTOGRAM)?;
    let exposure_adapt_module = compile(device, sources, &shader::POST_EXPOSURE_ADAPT)?;
    let bloom_downsample = compile(device, sources, &shader::POST_BLOOM_DOWNSAMPLE)?;
    let bloom_upsample = compile(device, sources, &shader::POST_BLOOM_UPSAMPLE)?;
    let lens_flare = compile(device, sources, &shader::POST_LENS_FLARE)?;
    let tone_map = compile(device, sources, &shader::POST_TONE_MAP)?;
    let copy = compile(device, sources, &shader::POST_COPY)?;
    let cull = compile(device, sources, &shader::CULLING_CULL)?;
    let hiz = compile(device, sources, &shader::CULLING_HIZ)?;
    let ao_pack_module = compile(device, sources, &shader::AO_PACK)?;
    let ao_trace_module = compile(device, sources, &shader::AO_TRACE)?;
    let ao_upsample_module = compile(device, sources, &shader::AO_UPSAMPLE)?;
    let shadow_cull_module = compile(device, sources, &shader::SHADOWS_CULL)?;
    let shadow_depth_module = compile(device, sources, &shader::SHADOWS_DEPTH)?;
    let contact_shadows_module = compile(device, sources, &shader::SHADOWS_CONTACT)?;
    let shadow_mask_module = compile(device, sources, &shader::SHADOWS_MASK)?;
    let shadow_denoise_module = compile(device, sources, &shader::SHADOWS_DENOISE)?;
    let scalar_taa_module = compile(device, sources, &shader::TAA)?;
    let hdr_taa_module = compile(device, sources, &shader::POST_TAA)?;
    let sky_transmittance_module = compile(device, sources, &shader::SKY_TRANSMITTANCE)?;
    let sky_multiscatter_module = compile(device, sources, &shader::SKY_MULTISCATTER)?;
    let sky_view_module = compile(device, sources, &shader::SKY_VIEW)?;
    let sky_aerial_module = compile(device, sources, &shader::SKY_AERIAL)?;
    let sky_pass_module = compile(device, sources, &shader::SKY_RENDER)?;
    let ibl_brdf_lut_module = compile(device, sources, &shader::IBL_BRDF_LUT)?;
    let ibl_env_capture_module = compile(device, sources, &shader::IBL_CAPTURE_SKY)?;
    let ibl_env_capture_equirect_module = compile(device, sources, &shader::IBL_CAPTURE_EQUIRECT)?;
    let ibl_downsample_module = compile(device, sources, &shader::IBL_DOWNSAMPLE)?;
    let ibl_prefilter_module = compile(device, sources, &shader::IBL_PREFILTER)?;
    let ibl_irradiance_sh_module = compile(device, sources, &shader::IBL_IRRADIANCE_SH)?;
    let cloud_noise_shape_module = compile(device, sources, &shader::CLOUDS_NOISE_SHAPE)?;
    let cloud_noise_detail_module = compile(device, sources, &shader::CLOUDS_NOISE_DETAIL)?;
    let cloud_noise_weather_module = compile(device, sources, &shader::CLOUDS_NOISE_WEATHER)?;
    let cloud_shadow_module = compile(device, sources, &shader::CLOUDS_SHADOW)?;
    let cloud_trace_module = compile(device, sources, &shader::CLOUDS_TRACE)?;
    let cloud_reproject_module = compile(device, sources, &shader::CLOUDS_REPROJECT)?;
    let scope = ErrorScope::push(device);
    let depth_layout =
        pipeline_layout(device, "depth", &[Some(&layouts.frame), Some(&layouts.scene)]);
    let shadow_depth_layout = pipeline_layout(
        device,
        "shadow depth",
        &[Some(&layouts.shadow_cascade), Some(&layouts.scene)],
    );
    let opaque_layout = pipeline_layout(
        device,
        "opaque",
        &[
            Some(&layouts.frame),
            Some(&layouts.scene),
            Some(&layouts.textures),
            Some(&layouts.shadows),
        ],
    );
    let exposure_histogram_layout =
        pipeline_layout(device, "exposure histogram", &[Some(&layouts.exposure_histogram)]);
    let exposure_adapt_layout =
        pipeline_layout(device, "exposure adapt", &[Some(&layouts.exposure_adapt)]);
    let bloom_layout = pipeline_layout(device, "bloom", &[Some(&layouts.bloom)]);
    let lens_flare_layout = pipeline_layout(device, "lens flare", &[Some(&layouts.lens_flare)]);
    let tone_map_layout =
        pipeline_layout(device, "tone map", &[Some(&layouts.frame), Some(&layouts.tone_map)]);
    let copy_layout = pipeline_layout(device, "copy", &[Some(&layouts.copy)]);
    let cull_p1_layout = pipeline_layout(device, "cull phase1", &[Some(&layouts.cull)]);
    let cull_p2_layout =
        pipeline_layout(device, "cull phase2", &[Some(&layouts.cull), Some(&layouts.cull_hiz)]);
    let shadow_cull_layout = pipeline_layout(device, "shadow cull", &[Some(&layouts.shadow_cull)]);
    let contact_shadows_layout =
        pipeline_layout(device, "contact shadows", &[Some(&layouts.contact_shadows)]);
    let shadow_mask_layout = pipeline_layout(device, "shadow mask", &[Some(&layouts.shadow_mask)]);
    let shadow_denoise_layout =
        pipeline_layout(device, "shadow denoise", &[Some(&layouts.shadow_denoise)]);
    let hiz_copy_layout = pipeline_layout(device, "hiz copy", &[Some(&layouts.hiz_copy)]);
    let hiz_downsample_layout =
        pipeline_layout(device, "hiz downsample", &[Some(&layouts.hiz_downsample)]);
    let ao_pack_mip0_layout =
        pipeline_layout(device, "ao pack mip0", &[Some(&layouts.ao_pack_mip0)]);
    let ao_pack_downsample_layout =
        pipeline_layout(device, "ao pack downsample", &[Some(&layouts.ao_pack_downsample)]);
    let ao_trace_layout = pipeline_layout(device, "ao trace", &[Some(&layouts.ao_trace)]);
    let ao_upsample_layout = pipeline_layout(device, "ao upsample", &[Some(&layouts.ao_upsample)]);
    let scalar_taa_layout = pipeline_layout(device, "scalar taa", &[Some(&layouts.scalar_taa)]);
    let hdr_taa_layout = pipeline_layout(device, "hdr taa", &[Some(&layouts.hdr_taa)]);
    let sky_transmittance_layout =
        pipeline_layout(device, "sky transmittance", &[Some(&layouts.sky_transmittance)]);
    let sky_multiscatter_layout =
        pipeline_layout(device, "sky multiscatter", &[Some(&layouts.sky_multiscatter)]);
    let sky_view_layout = pipeline_layout(device, "sky view", &[Some(&layouts.sky_view)]);
    let sky_aerial_layout = pipeline_layout(device, "sky aerial", &[Some(&layouts.sky_aerial)]);
    let sky_pass_layout =
        pipeline_layout(device, "sky pass", &[Some(&layouts.frame), Some(&layouts.sky_pass)]);
    let ibl_brdf_lut_layout =
        pipeline_layout(device, "ibl brdf lut", &[Some(&layouts.ibl_brdf_lut)]);
    let ibl_env_capture_layout =
        pipeline_layout(device, "ibl env capture", &[Some(&layouts.ibl_env_capture)]);
    let ibl_env_capture_equirect_layout = pipeline_layout(
        device,
        "ibl env capture equirect",
        &[Some(&layouts.ibl_env_capture_equirect)],
    );
    let ibl_downsample_layout =
        pipeline_layout(device, "ibl downsample", &[Some(&layouts.ibl_downsample)]);
    let ibl_prefilter_layout =
        pipeline_layout(device, "ibl prefilter", &[Some(&layouts.ibl_prefilter)]);
    let ibl_irradiance_sh_layout =
        pipeline_layout(device, "ibl irradiance sh", &[Some(&layouts.ibl_irradiance_sh)]);
    let cloud_noise_3d_layout =
        pipeline_layout(device, "cloud noise 3d", &[Some(&layouts.cloud_noise_3d)]);
    let cloud_noise_2d_layout =
        pipeline_layout(device, "cloud noise 2d", &[Some(&layouts.cloud_noise_2d)]);
    let cloud_shadow_layout =
        pipeline_layout(device, "cloud shadow", &[Some(&layouts.cloud_shadow)]);
    let cloud_trace_layout = pipeline_layout(device, "cloud trace", &[Some(&layouts.cloud_trace)]);
    let cloud_reproject_layout =
        pipeline_layout(device, "cloud reproject", &[Some(&layouts.cloud_reproject)]);
    let depth = |label, front_face| {
        Pipeline::new(
            device,
            &wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&depth_layout),
                vertex: wgpu::VertexState {
                    module: &opaque,
                    entry_point: Some("depthVertexMain"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(POSITION_BUFFER), Some(FRAME_BUFFER)],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face,
                    cull_mode: Some(wgpu::Face::Back),
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::GreaterEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &opaque,
                    entry_point: Some("depthFragmentMain"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(DEPTH_NORMALS.into()), Some(VELOCITY.into())],
                }),
                multiview_mask: None,
                cache,
            },
        )
    };
    let scene = |label, entry, formats: &[wgpu::TextureFormat], front_face, polygon_mode| {
        let is_wireframe = polygon_mode == wgpu::PolygonMode::Line;
        let cull_mode = if is_wireframe { None } else { Some(wgpu::Face::Back) };
        let depth_write_enabled = Some(is_wireframe);
        let depth_compare = Some(if is_wireframe {
            wgpu::CompareFunction::GreaterEqual
        } else {
            wgpu::CompareFunction::Equal
        });
        let targets: Vec<Option<wgpu::ColorTargetState>> =
            formats.iter().copied().map(|format| Some(format.into())).collect();
        Pipeline::new(
            device,
            &wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&opaque_layout),
                vertex: wgpu::VertexState {
                    module: &opaque,
                    entry_point: Some("opaqueVertexMain"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(POSITION_BUFFER), Some(SURFACE_BUFFER)],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face,
                    cull_mode,
                    unclipped_depth: false,
                    polygon_mode,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled,
                    depth_compare,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &opaque,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &targets,
                }),
                multiview_mask: None,
                cache,
            },
        )
    };
    let fullscreen_blend = |label,
                            layout,
                            module,
                            entry,
                            format: wgpu::TextureFormat,
                            blend: Option<wgpu::BlendState>| {
        Pipeline::new(
            device,
            &wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some("vertexMain"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(entry),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache,
            },
        )
    };
    let fullscreen = |label, layout, module, entry, format: wgpu::TextureFormat| {
        fullscreen_blend(label, layout, module, entry, format, None)
    };
    let compute = |label, layout, module, entry| {
        device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            module,
            entry_point: Some(entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache,
        })
    };
    let shadow_depth = |label, front_face| {
        Pipeline::new(
            device,
            &wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&shadow_depth_layout),
                vertex: wgpu::VertexState {
                    module: &shadow_depth_module,
                    entry_point: Some("vertexMain"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[Some(POSITION_BUFFER)],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face,
                    cull_mode: Some(wgpu::Face::Back),
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: SHADOW_DEPTH,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::LessEqual),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState { constant: 1, slope_scale: 1.25, clamp: 0.0 },
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: None,
                multiview_mask: None,
                cache,
            },
        )
    };
    let fill = wgpu::PolygonMode::Fill;
    let pipelines = Pipelines {
        depth: FacePipelines {
            normal: depth("depth prepass", wgpu::FrontFace::Ccw),
            mirrored: depth("depth prepass mirrored", wgpu::FrontFace::Cw),
        },
        shadow_depth: FacePipelines {
            normal: shadow_depth("shadow depth", wgpu::FrontFace::Ccw),
            mirrored: shadow_depth("shadow depth mirrored", wgpu::FrontFace::Cw),
        },
        lit: FacePipelines {
            normal: scene("lit", "litFragmentMain", &[SCENE_COLOR], wgpu::FrontFace::Ccw, fill),
            mirrored: scene(
                "lit mirrored",
                "litFragmentMain",
                &[SCENE_COLOR],
                wgpu::FrontFace::Cw,
                fill,
            ),
        },
        luminance: FacePipelines {
            normal: scene(
                "luminance",
                "luminanceFragmentMain",
                &[BRIGHTNESS],
                wgpu::FrontFace::Ccw,
                fill,
            ),
            mirrored: scene(
                "luminance mirrored",
                "luminanceFragmentMain",
                &[BRIGHTNESS],
                wgpu::FrontFace::Cw,
                fill,
            ),
        },
        wireframe: wireframe.then(|| {
            scene(
                "wireframe",
                "wireframeFragmentMain",
                &[SCENE_COLOR],
                wgpu::FrontFace::Ccw,
                wgpu::PolygonMode::Line,
            )
        }),
        exposure_histogram: compute(
            "exposure histogram",
            &exposure_histogram_layout,
            &exposure_histogram_module,
            "computeMain",
        ),
        exposure_adapt: compute(
            "exposure adapt",
            &exposure_adapt_layout,
            &exposure_adapt_module,
            "computeMain",
        ),
        bloom_downsample: fullscreen(
            "bloom downsample",
            &bloom_layout,
            &bloom_downsample,
            "fragmentMain",
            BLOOM_FORMAT,
        ),
        bloom_upsample: fullscreen_blend(
            "bloom upsample",
            &bloom_layout,
            &bloom_upsample,
            "fragmentMain",
            BLOOM_FORMAT,
            Some(wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::SrcAlpha,
                    dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::Zero,
                    operation: wgpu::BlendOperation::Add,
                },
            }),
        ),
        lens_flare: fullscreen(
            "lens flare",
            &lens_flare_layout,
            &lens_flare,
            "fragmentMain",
            BLOOM_FORMAT,
        ),
        tone_map: WINDOW_FORMATS.map(|format| {
            fullscreen("tone map", &tone_map_layout, &tone_map, "fragmentMain", format)
        }),
        copy: WINDOW_FORMATS
            .map(|format| fullscreen("copy", &copy_layout, &copy, "fragmentMain", format)),
        cull_phase1: compute("cull phase1", &cull_p1_layout, &cull, "cullPhase1Main"),
        cull_phase2: compute("cull phase2", &cull_p2_layout, &cull, "cullPhase2Main"),
        shadow_cull: compute(
            "shadow cull",
            &shadow_cull_layout,
            &shadow_cull_module,
            "computeMain",
        ),
        contact_shadows: compute(
            "contact shadows",
            &contact_shadows_layout,
            &contact_shadows_module,
            "computeMain",
        ),
        shadow_mask: compute(
            "shadow mask",
            &shadow_mask_layout,
            &shadow_mask_module,
            "computeMain",
        ),
        shadow_denoise: compute(
            "shadow denoise",
            &shadow_denoise_layout,
            &shadow_denoise_module,
            "computeMain",
        ),
        hiz_copy: compute("hiz copy", &hiz_copy_layout, &hiz, "copyDepthMain"),
        hiz_downsample: compute("hiz downsample", &hiz_downsample_layout, &hiz, "downsampleMain"),
        ao_pack_mip0: compute(
            "ao pack mip0",
            &ao_pack_mip0_layout,
            &ao_pack_module,
            "packMip0Main",
        ),
        ao_pack_downsample: compute(
            "ao pack downsample",
            &ao_pack_downsample_layout,
            &ao_pack_module,
            "downsampleMain",
        ),
        ao_trace: compute("ao trace", &ao_trace_layout, &ao_trace_module, "computeMain"),
        ao_upsample: compute(
            "ao upsample",
            &ao_upsample_layout,
            &ao_upsample_module,
            "computeMain",
        ),
        scalar_taa: compute("scalar taa", &scalar_taa_layout, &scalar_taa_module, "computeMain"),
        hdr_taa: compute("hdr taa", &hdr_taa_layout, &hdr_taa_module, "computeMain"),
        sky_transmittance: compute(
            "sky transmittance",
            &sky_transmittance_layout,
            &sky_transmittance_module,
            "computeMain",
        ),
        sky_multiscatter: compute(
            "sky multiscatter",
            &sky_multiscatter_layout,
            &sky_multiscatter_module,
            "computeMain",
        ),
        sky_view: compute("sky view", &sky_view_layout, &sky_view_module, "computeMain"),
        sky_aerial: compute("sky aerial", &sky_aerial_layout, &sky_aerial_module, "computeMain"),
        sky_pass: Pipeline::new(
            device,
            &wgpu::RenderPipelineDescriptor {
                label: Some("sky pass"),
                layout: Some(&sky_pass_layout),
                vertex: wgpu::VertexState {
                    module: &sky_pass_module,
                    entry_point: Some("vertexMain"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH,
                    depth_write_enabled: Some(false),
                    depth_compare: Some(wgpu::CompareFunction::Equal),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &sky_pass_module,
                    entry_point: Some("fragmentMain"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(SCENE_COLOR.into())],
                }),
                multiview_mask: None,
                cache,
            },
        ),
        ibl_brdf_lut: compute(
            "ibl brdf lut",
            &ibl_brdf_lut_layout,
            &ibl_brdf_lut_module,
            "computeMain",
        ),
        ibl_env_capture: compute(
            "ibl env capture",
            &ibl_env_capture_layout,
            &ibl_env_capture_module,
            "computeMain",
        ),
        ibl_env_capture_equirect: compute(
            "ibl env capture equirect",
            &ibl_env_capture_equirect_layout,
            &ibl_env_capture_equirect_module,
            "computeMain",
        ),
        ibl_downsample: compute(
            "ibl downsample",
            &ibl_downsample_layout,
            &ibl_downsample_module,
            "computeMain",
        ),
        ibl_prefilter: compute(
            "ibl prefilter",
            &ibl_prefilter_layout,
            &ibl_prefilter_module,
            "computeMain",
        ),
        ibl_irradiance_sh: compute(
            "ibl irradiance sh",
            &ibl_irradiance_sh_layout,
            &ibl_irradiance_sh_module,
            "computeMain",
        ),
        cloud_noise_shape: compute(
            "cloud noise shape",
            &cloud_noise_3d_layout,
            &cloud_noise_shape_module,
            "computeMain",
        ),
        cloud_noise_detail: compute(
            "cloud noise detail",
            &cloud_noise_3d_layout,
            &cloud_noise_detail_module,
            "computeMain",
        ),
        cloud_noise_weather: compute(
            "cloud noise weather",
            &cloud_noise_2d_layout,
            &cloud_noise_weather_module,
            "computeMain",
        ),
        cloud_shadow: compute(
            "cloud shadow",
            &cloud_shadow_layout,
            &cloud_shadow_module,
            "computeMain",
        ),
        cloud_trace: compute(
            "cloud trace",
            &cloud_trace_layout,
            &cloud_trace_module,
            "computeMain",
        ),
        cloud_reproject: compute(
            "cloud reproject",
            &cloud_reproject_layout,
            &cloud_reproject_module,
            "computeMain",
        ),
    };
    if let Some(error) = scope.pop() {
        return Err(ShaderError::pipeline("pipelines", &error.to_string()));
    }
    Ok(pipelines)
}

fn compile(
    device: &wgpu::Device,
    sources: &Sources,
    program: &Program,
) -> Result<wgpu::ShaderModule, ShaderError> {
    shader::create_module(device, program, sources)
}

fn pipeline_layout(
    device: &wgpu::Device,
    label: &'static str,
    groups: &[Option<&wgpu::BindGroupLayout>],
) -> wgpu::PipelineLayout {
    device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: groups,
        immediate_size: 0,
    })
}
