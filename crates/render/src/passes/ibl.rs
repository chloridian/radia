use std::{array, mem, num::NonZeroU64, sync::Arc};

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use thiserror::Error;

use crate::{
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    pipelines::Layouts,
    settings::Clouds,
};

pub const MAX_ENVIRONMENT_WIDTH: u32 = 8192;
pub const MAX_ENVIRONMENT_HEIGHT: u32 = 4096;

pub(crate) const BRDF_LUT_SIZE: u32 = 128;
pub(crate) const ENV_CUBE_SIZE: u32 = 128;
pub(crate) const ENV_CUBE_MIPS: u32 = 7;
pub(crate) const ENV_CUBE_FACES: u32 = 6;
pub(crate) const CAPTURE_SLICE_FACES: u32 = 3;
pub(crate) const CAPTURE_SLICE_COUNT: usize = (ENV_CUBE_FACES / CAPTURE_SLICE_FACES) as usize;
pub(crate) const IRRADIANCE_SH_MIP: u32 = 3;
pub(crate) const PREFILTER_MIP_COUNT: usize = (ENV_CUBE_MIPS - 1) as usize;
pub(crate) const IBL_WORKGROUP_SIZE: u32 = 8;
pub(crate) const IBL_LUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(crate) const IRRADIANCE_SH_COEFFS: usize = 9;
pub(crate) const IRRADIANCE_SH_BYTES: u64 = (IRRADIANCE_SH_COEFFS * size_of::<[f32; 4]>()) as u64;

const IBL_NAME: &str = "sky IBL resources";
const EQUIRECT_NAME: &str = "environment map texture";
const RGBA16F_BYTES_PER_PIXEL: usize = 8;
const HDRI_INTENSITY_EPSILON: f32 = 1e-6;
const HDRI_ROTATION_EPSILON: f32 = 1e-5;
const IRRADIANCE_EPSILON_SQ: f32 = 1e-4;
const SUN_FULL_REBUILD_DEGREES: f32 = 5.0;
const SUN_SLICE_EPSILON_DEGREES: f32 = 0.05;
const CAPTURE_PARAM_SLOTS: usize = 1 + CAPTURE_SLICE_COUNT;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EnvironmentMapError {
    #[error(
        "environment map dimensions {width}x{height} must be within 1..={MAX_ENVIRONMENT_WIDTH} x 1..={MAX_ENVIRONMENT_HEIGHT}"
    )]
    InvalidDimensions { width: u32, height: u32 },
    #[error("environment map has {actual} bytes, expected {expected} for Rgba16Float")]
    InvalidByteLength { actual: usize, expected: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvironmentMap {
    width: u32,
    height: u32,
    rgba16f: Vec<u8>,
}

impl EnvironmentMap {
    pub fn new(width: u32, height: u32, rgba16f: Vec<u8>) -> Result<Self, EnvironmentMapError> {
        if width == 0
            || height == 0
            || width > MAX_ENVIRONMENT_WIDTH
            || height > MAX_ENVIRONMENT_HEIGHT
        {
            return Err(EnvironmentMapError::InvalidDimensions { width, height });
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|pixels| pixels.checked_mul(RGBA16F_BYTES_PER_PIXEL))
            .ok_or(EnvironmentMapError::InvalidDimensions { width, height })?;
        if rgba16f.len() != expected {
            return Err(EnvironmentMapError::InvalidByteLength { actual: rgba16f.len(), expected });
        }
        Ok(Self { width, height, rgba16f })
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[must_use]
    pub fn rgba16f(&self) -> &[u8] {
        &self.rgba16f
    }

    #[must_use]
    pub fn byte_len(&self) -> u64 {
        self.rgba16f.len() as u64
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct CaptureSkyParams {
    pub(crate) face_offset: u32,
    pub(crate) face_count: u32,
    pub(crate) _pad: [u32; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct PrefilterParams {
    pub(crate) roughness: f32,
    pub(crate) mip_size: u32,
    pub(crate) _pad: [u32; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IblCadence {
    TimeSliced,
    Immediate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IblSlice {
    CaptureFaces { first: u32, count: u32 },
    DownsampleMips,
    PrefilterMip(usize),
    IrradianceSh,
}

impl IblSlice {
    #[must_use]
    pub(crate) fn first() -> Self {
        Self::CaptureFaces { first: 0, count: CAPTURE_SLICE_FACES }
    }

    #[must_use]
    pub(crate) fn next(self) -> Option<Self> {
        match self {
            Self::CaptureFaces { first, count } => {
                let next_first = first + count;
                if next_first < ENV_CUBE_FACES {
                    Some(Self::CaptureFaces {
                        first: next_first,
                        count: (ENV_CUBE_FACES - next_first).min(CAPTURE_SLICE_FACES),
                    })
                } else {
                    Some(Self::DownsampleMips)
                }
            }
            Self::DownsampleMips => Some(Self::PrefilterMip(0)),
            Self::PrefilterMip(slot) => {
                if slot + 1 < PREFILTER_MIP_COUNT {
                    Some(Self::PrefilterMip(slot + 1))
                } else {
                    Some(Self::IrradianceSh)
                }
            }
            Self::IrradianceSh => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IblEnvUpdate {
    None,
    Full,
    Step(IblSlice),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IblDirty {
    pub(crate) brdf_lut: bool,
    pub(crate) env: IblEnvUpdate,
}

impl IblDirty {
    #[must_use]
    pub(crate) fn any(self) -> bool {
        self.brdf_lut || self.env != IblEnvUpdate::None
    }
}

#[derive(Debug, Error)]
pub(crate) enum IblError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {IBL_NAME} failed: {0}")]
    Create(String),
}

pub(crate) struct IblBindGroups {
    pub(crate) brdf_lut: wgpu::BindGroup,
    pub(crate) env_capture_full: wgpu::BindGroup,
    pub(crate) env_capture_slices: [wgpu::BindGroup; CAPTURE_SLICE_COUNT],
    pub(crate) env_capture_equirect: wgpu::BindGroup,
    pub(crate) downsample: [wgpu::BindGroup; PREFILTER_MIP_COUNT],
    pub(crate) prefilter: [wgpu::BindGroup; PREFILTER_MIP_COUNT],
    pub(crate) irradiance_sh: wgpu::BindGroup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct IblEnsureOutcome {
    pub(crate) targets_created: bool,
    pub(crate) equirect_changed: bool,
}

pub(crate) struct IblCloudBindings<'a> {
    pub(crate) uniforms: &'a wgpu::Buffer,
    pub(crate) shape_view: &'a wgpu::TextureView,
    pub(crate) weather_view: &'a wgpu::TextureView,
    pub(crate) transmittance_view: &'a wgpu::TextureView,
    pub(crate) repeat_sampler: &'a wgpu::Sampler,
}

pub(crate) struct IblOpaqueBindings<'a> {
    pub(crate) irradiance_sh: &'a wgpu::Buffer,
    pub(crate) env_cube_view: &'a wgpu::TextureView,
    pub(crate) brdf_lut_view: &'a wgpu::TextureView,
    pub(crate) env_sampler: &'a wgpu::Sampler,
}

struct EquirectTexture {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    reservation: Reservation,
}

struct IblTargets {
    _brdf_lut: wgpu::Texture,
    brdf_lut_view: wgpu::TextureView,
    source_cube: wgpu::Texture,
    env_cube: wgpu::Texture,
    cube_view: wgpu::TextureView,
    source_mip0_storage_view: wgpu::TextureView,
    _fallback_equirect: wgpu::Texture,
    fallback_equirect_view: wgpu::TextureView,
    irradiance_sh: wgpu::Buffer,
    capture_params: wgpu::Buffer,
    capture_param_stride: u64,
    _prefilter_params: wgpu::Buffer,
    env_sampler: wgpu::Sampler,
    equirect_sampler: wgpu::Sampler,
    groups: IblBindGroups,
    reservation: Reservation,
}

pub(crate) struct SkyIblResources {
    targets: Option<IblTargets>,
    environment_source: Option<Arc<EnvironmentMap>>,
    env_equirect: Option<EquirectTexture>,
    environment_uploaded: bool,
    brdf_dirty: bool,
    env_dirty: bool,
    pending_slice: Option<IblSlice>,
    last_env_sun_dir: Option<Vec3>,
    last_seen_sun_dir: Option<Vec3>,
    last_solar_irradiance: Option<Vec3>,
    last_hdri_intensity: Option<f32>,
    last_hdri_rotation_degrees: Option<f32>,
    last_clouds: Option<Clouds>,
    last_cloud_wind: Vec3,
}

const CLOUD_PARAM_EPSILON: f32 = 0.01;
const CLOUD_WIND_DRIFT_SQ: f32 = 400.0 * 400.0;

impl SkyIblResources {
    pub(crate) fn set_environment(&mut self, environment: Option<Arc<EnvironmentMap>>) {
        self.environment_source = environment;
        self.environment_uploaded = false;
        self.env_dirty = true;
    }

    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        after: GpuSerial,
        layouts: &Layouts,
        atmosphere_uniforms: &wgpu::Buffer,
        sky_view_view: &wgpu::TextureView,
        sky_view_recreated: bool,
        clouds: &IblCloudBindings<'_>,
    ) -> Result<IblEnsureOutcome, IblError> {
        let mut targets_created = false;
        if let Some(targets) = &mut self.targets {
            if sky_view_recreated {
                let (env_capture_full, env_capture_slices) = create_sky_capture_groups(
                    &gpu.device,
                    &layouts.ibl_env_capture,
                    atmosphere_uniforms,
                    sky_view_view,
                    &targets.env_sampler,
                    &targets.source_mip0_storage_view,
                    &targets.capture_params,
                    targets.capture_param_stride,
                    clouds,
                );
                targets.groups.env_capture_full = env_capture_full;
                targets.groups.env_capture_slices = env_capture_slices;
                self.invalidate_env();
            }
        } else {
            let uniform_align =
                u64::from(gpu.device.limits().min_uniform_buffer_offset_alignment.max(1));
            let capture_param_stride = aligned_stride::<CaptureSkyParams>(uniform_align);
            let capture_param_bytes = capture_param_stride * CAPTURE_PARAM_SLOTS as u64;
            let prefilter_stride = aligned_stride::<PrefilterParams>(uniform_align);
            let prefilter_bytes = prefilter_stride * PREFILTER_MIP_COUNT as u64;
            let total_bytes = ibl_targets_bytes(uniform_align);
            let reservation =
                memory.reserve(IBL_NAME, MemoryCategory::RenderTargets, total_bytes)?;

            let scope = ErrorScope::push(&gpu.device);
            let tex_usage =
                wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
            let brdf_lut = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("ibl brdf lut"),
                size: wgpu::Extent3d {
                    width: BRDF_LUT_SIZE,
                    height: BRDF_LUT_SIZE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: IBL_LUT_FORMAT,
                usage: tex_usage,
                view_formats: &[],
            });
            let brdf_lut_view = brdf_lut.create_view(&wgpu::TextureViewDescriptor::default());

            let source_cube = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("ibl source cube"),
                size: wgpu::Extent3d {
                    width: ENV_CUBE_SIZE,
                    height: ENV_CUBE_SIZE,
                    depth_or_array_layers: ENV_CUBE_FACES,
                },
                mip_level_count: ENV_CUBE_MIPS,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: IBL_LUT_FORMAT,
                usage: tex_usage | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let source_cube_view = source_cube.create_view(&wgpu::TextureViewDescriptor {
                label: Some("ibl source cube view"),
                format: Some(IBL_LUT_FORMAT),
                dimension: Some(wgpu::TextureViewDimension::Cube),
                base_mip_level: 0,
                mip_level_count: Some(ENV_CUBE_MIPS),
                base_array_layer: 0,
                array_layer_count: Some(ENV_CUBE_FACES),
                ..wgpu::TextureViewDescriptor::default()
            });
            let source_mip_read_views: [wgpu::TextureView; ENV_CUBE_MIPS as usize] =
                array::from_fn(|mip| {
                    source_cube.create_view(&wgpu::TextureViewDescriptor {
                        label: Some("ibl source cube mip read"),
                        format: Some(IBL_LUT_FORMAT),
                        dimension: Some(wgpu::TextureViewDimension::D2Array),
                        base_mip_level: mip as u32,
                        mip_level_count: Some(1),
                        base_array_layer: 0,
                        array_layer_count: Some(ENV_CUBE_FACES),
                        ..wgpu::TextureViewDescriptor::default()
                    })
                });
            let source_mip_storage_views: [wgpu::TextureView; ENV_CUBE_MIPS as usize] =
                array::from_fn(|mip| {
                    source_cube.create_view(&wgpu::TextureViewDescriptor {
                        label: Some("ibl source cube mip storage"),
                        format: Some(IBL_LUT_FORMAT),
                        dimension: Some(wgpu::TextureViewDimension::D2Array),
                        base_mip_level: mip as u32,
                        mip_level_count: Some(1),
                        base_array_layer: 0,
                        array_layer_count: Some(ENV_CUBE_FACES),
                        ..wgpu::TextureViewDescriptor::default()
                    })
                });

            let env_cube = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("ibl env cube"),
                size: wgpu::Extent3d {
                    width: ENV_CUBE_SIZE,
                    height: ENV_CUBE_SIZE,
                    depth_or_array_layers: ENV_CUBE_FACES,
                },
                mip_level_count: ENV_CUBE_MIPS,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: IBL_LUT_FORMAT,
                usage: tex_usage | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let cube_view = env_cube.create_view(&wgpu::TextureViewDescriptor {
                label: Some("ibl env cube view"),
                format: Some(IBL_LUT_FORMAT),
                dimension: Some(wgpu::TextureViewDimension::Cube),
                base_mip_level: 0,
                mip_level_count: Some(ENV_CUBE_MIPS),
                base_array_layer: 0,
                array_layer_count: Some(ENV_CUBE_FACES),
                ..wgpu::TextureViewDescriptor::default()
            });
            let env_mip_storage_views: [wgpu::TextureView; PREFILTER_MIP_COUNT] =
                array::from_fn(|slot| {
                    env_cube.create_view(&wgpu::TextureViewDescriptor {
                        label: Some("ibl env cube mip storage"),
                        format: Some(IBL_LUT_FORMAT),
                        dimension: Some(wgpu::TextureViewDimension::D2Array),
                        base_mip_level: (slot + 1) as u32,
                        mip_level_count: Some(1),
                        base_array_layer: 0,
                        array_layer_count: Some(ENV_CUBE_FACES),
                        ..wgpu::TextureViewDescriptor::default()
                    })
                });

            let fallback_equirect = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("ibl equirect fallback"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: IBL_LUT_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &fallback_equirect,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &[0u8; RGBA16F_BYTES_PER_PIXEL],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(RGBA16F_BYTES_PER_PIXEL as u32),
                    rows_per_image: Some(1),
                },
                wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            );
            let fallback_equirect_view =
                fallback_equirect.create_view(&wgpu::TextureViewDescriptor::default());

            let irradiance_sh = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ibl irradiance sh"),
                size: IRRADIANCE_SH_BYTES,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::UNIFORM,
                mapped_at_creation: false,
            });
            let capture_params = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ibl capture params"),
                size: capture_param_bytes,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let capture_entries = [
                CaptureSkyParams { face_offset: 0, face_count: ENV_CUBE_FACES, _pad: [0; 2] },
                CaptureSkyParams { face_offset: 0, face_count: CAPTURE_SLICE_FACES, _pad: [0; 2] },
                CaptureSkyParams {
                    face_offset: CAPTURE_SLICE_FACES,
                    face_count: ENV_CUBE_FACES - CAPTURE_SLICE_FACES,
                    _pad: [0; 2],
                },
            ];
            for (slot, params) in capture_entries.iter().enumerate() {
                gpu.queue.write_buffer(
                    &capture_params,
                    capture_param_stride * slot as u64,
                    bytemuck::bytes_of(params),
                );
            }
            let prefilter_params = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ibl prefilter params"),
                size: prefilter_bytes,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            for slot in 0..PREFILTER_MIP_COUNT {
                let mip = (slot + 1) as u32;
                let params = PrefilterParams {
                    roughness: mip as f32 / PREFILTER_MIP_COUNT as f32,
                    mip_size: env_cube_mip_size(mip),
                    _pad: [0; 2],
                };
                gpu.queue.write_buffer(
                    &prefilter_params,
                    prefilter_stride * slot as u64,
                    bytemuck::bytes_of(&params),
                );
            }

            let env_sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("ibl environment"),
                address_mode_u: wgpu::AddressMode::ClampToEdge,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..wgpu::SamplerDescriptor::default()
            });
            let equirect_sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
                label: Some("ibl equirect"),
                address_mode_u: wgpu::AddressMode::Repeat,
                address_mode_v: wgpu::AddressMode::ClampToEdge,
                address_mode_w: wgpu::AddressMode::ClampToEdge,
                mag_filter: wgpu::FilterMode::Linear,
                min_filter: wgpu::FilterMode::Linear,
                mipmap_filter: wgpu::MipmapFilterMode::Linear,
                ..wgpu::SamplerDescriptor::default()
            });

            let brdf_lut_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ibl brdf lut"),
                layout: &layouts.ibl_brdf_lut,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&brdf_lut_view),
                }],
            });
            let (env_capture_full, env_capture_slices) = create_sky_capture_groups(
                &gpu.device,
                &layouts.ibl_env_capture,
                atmosphere_uniforms,
                sky_view_view,
                &env_sampler,
                &source_mip_storage_views[0],
                &capture_params,
                capture_param_stride,
                clouds,
            );
            let env_capture_equirect_group = create_equirect_capture_group(
                &gpu.device,
                &layouts.ibl_env_capture_equirect,
                atmosphere_uniforms,
                &fallback_equirect_view,
                &equirect_sampler,
                &source_mip_storage_views[0],
            );
            let downsample_groups: [wgpu::BindGroup; PREFILTER_MIP_COUNT] =
                array::from_fn(|slot| {
                    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("ibl downsample"),
                        layout: &layouts.ibl_downsample,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(
                                    &source_mip_read_views[slot],
                                ),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(
                                    &source_mip_storage_views[slot + 1],
                                ),
                            },
                        ],
                    })
                });
            let prefilter_groups: [wgpu::BindGroup; PREFILTER_MIP_COUNT] = array::from_fn(|slot| {
                gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("ibl prefilter"),
                    layout: &layouts.ibl_prefilter,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                buffer: &prefilter_params,
                                offset: prefilter_stride * slot as u64,
                                size: NonZeroU64::new(size_of::<PrefilterParams>() as u64),
                            }),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(&source_cube_view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::Sampler(&env_sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: wgpu::BindingResource::TextureView(
                                &env_mip_storage_views[slot],
                            ),
                        },
                    ],
                })
            });
            let irradiance_sh_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ibl irradiance sh"),
                layout: &layouts.ibl_irradiance_sh,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(
                            &source_mip_read_views[IRRADIANCE_SH_MIP as usize],
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: irradiance_sh.as_entire_binding(),
                    },
                ],
            });

            if let Some(error) = scope.pop() {
                memory.release_unused(reservation);
                return Err(IblError::Create(error.to_string()));
            }

            let [source_mip0_storage_view, ..] = source_mip_storage_views;
            self.targets = Some(IblTargets {
                _brdf_lut: brdf_lut,
                brdf_lut_view,
                source_cube,
                env_cube,
                cube_view,
                source_mip0_storage_view,
                _fallback_equirect: fallback_equirect,
                fallback_equirect_view,
                irradiance_sh,
                capture_params,
                capture_param_stride,
                _prefilter_params: prefilter_params,
                env_sampler,
                equirect_sampler,
                groups: IblBindGroups {
                    brdf_lut: brdf_lut_group,
                    env_capture_full,
                    env_capture_slices,
                    env_capture_equirect: env_capture_equirect_group,
                    downsample: downsample_groups,
                    prefilter: prefilter_groups,
                    irradiance_sh: irradiance_sh_group,
                },
                reservation,
            });
            self.environment_uploaded = false;
            self.invalidate_all();
            targets_created = true;
        }

        let mut equirect_changed = false;
        if !self.environment_uploaded {
            let new_equirect = match &self.environment_source {
                Some(source) => Some(upload_equirect_texture(gpu, memory, source)?),
                None => None,
            };
            if let Some(old) = mem::replace(&mut self.env_equirect, new_equirect) {
                memory.release_after(old.reservation, after);
            }
            if let Some(targets) = &mut self.targets {
                let equirect_view = self
                    .env_equirect
                    .as_ref()
                    .map_or(&targets.fallback_equirect_view, |equirect| &equirect.view);
                targets.groups.env_capture_equirect = create_equirect_capture_group(
                    &gpu.device,
                    &layouts.ibl_env_capture_equirect,
                    atmosphere_uniforms,
                    equirect_view,
                    &targets.equirect_sampler,
                    &targets.source_mip0_storage_view,
                );
            }
            self.environment_uploaded = true;
            self.env_dirty = true;
            self.last_hdri_intensity = None;
            self.last_hdri_rotation_degrees = None;
            equirect_changed = true;
        }

        Ok(IblEnsureOutcome { targets_created, equirect_changed })
    }

    pub(crate) fn prepare(
        &mut self,
        sun_dir: Vec3,
        solar_irradiance: Vec3,
        hdri_intensity: f32,
        hdri_rotation_degrees: f32,
        clouds: Option<Clouds>,
        cloud_wind_offset: Vec3,
        cadence: IblCadence,
    ) -> IblDirty {
        let brdf_lut = self.brdf_dirty;
        let equirect = self.is_equirectangular();
        let env = if equirect {
            let intensity_changed = self
                .last_hdri_intensity
                .is_none_or(|prev| (hdri_intensity - prev).abs() > HDRI_INTENSITY_EPSILON);
            let rotation_changed = self
                .last_hdri_rotation_degrees
                .is_none_or(|prev| (hdri_rotation_degrees - prev).abs() > HDRI_ROTATION_EPSILON);
            self.last_hdri_intensity = Some(hdri_intensity);
            self.last_hdri_rotation_degrees = Some(hdri_rotation_degrees);
            self.pending_slice = None;
            self.last_env_sun_dir = None;
            self.last_seen_sun_dir = None;
            self.last_solar_irradiance = None;
            if self.env_dirty || intensity_changed || rotation_changed {
                IblEnvUpdate::Full
            } else {
                IblEnvUpdate::None
            }
        } else {
            self.last_hdri_intensity = None;
            self.last_hdri_rotation_degrees = None;
            let sun = sun_dir.normalize_or(Vec3::Y);
            let full_jump_sq = chord_length_sq(SUN_FULL_REBUILD_DEGREES);
            let slice_eps_sq = chord_length_sq(SUN_SLICE_EPSILON_DEGREES);
            let jumped_from_prev = self
                .last_seen_sun_dir
                .is_some_and(|prev| (sun - prev).length_squared() > full_jump_sq);
            let jumped_from_env = self
                .last_env_sun_dir
                .is_none_or(|prev| (sun - prev).length_squared() > full_jump_sq);
            let irradiance_changed = self.last_solar_irradiance.is_none_or(|prev| {
                (solar_irradiance - prev).length_squared() > IRRADIANCE_EPSILON_SQ
            });
            let clouds_toggled = self.last_clouds.is_some() != clouds.is_some();
            let clouds_changed = match (self.last_clouds, clouds) {
                (Some(prev), Some(curr)) => {
                    (prev.coverage - curr.coverage).abs() > CLOUD_PARAM_EPSILON
                        || (prev.density - curr.density).abs() > CLOUD_PARAM_EPSILON
                }
                _ => false,
            };
            let wind_drifted = clouds.is_some()
                && (cloud_wind_offset - self.last_cloud_wind).length_squared()
                    >= CLOUD_WIND_DRIFT_SQ;
            self.last_seen_sun_dir = Some(sun);

            let dist_sq =
                self.last_env_sun_dir.map_or(f32::MAX, |prev| (sun - prev).length_squared());
            let needs_slice = dist_sq >= slice_eps_sq || clouds_changed || wind_drifted;
            let immediate_flush =
                cadence == IblCadence::Immediate && (self.pending_slice.is_some() || needs_slice);
            if self.env_dirty
                || jumped_from_prev
                || jumped_from_env
                || irradiance_changed
                || clouds_toggled
                || immediate_flush
            {
                self.pending_slice = None;
                self.last_env_sun_dir = Some(sun);
                self.last_solar_irradiance = Some(solar_irradiance);
                self.last_clouds = clouds;
                self.last_cloud_wind = cloud_wind_offset;
                IblEnvUpdate::Full
            } else if let Some(slice) = self.pending_slice {
                self.pending_slice = slice.next();
                IblEnvUpdate::Step(slice)
            } else if needs_slice {
                let slice = IblSlice::first();
                self.pending_slice = slice.next();
                self.last_env_sun_dir = Some(sun);
                self.last_clouds = clouds;
                self.last_cloud_wind = cloud_wind_offset;
                IblEnvUpdate::Step(slice)
            } else {
                IblEnvUpdate::None
            }
        };
        self.brdf_dirty = false;
        self.env_dirty = false;
        IblDirty { brdf_lut, env }
    }

    #[must_use]
    pub(crate) fn is_equirectangular(&self) -> bool {
        self.env_equirect.is_some()
    }

    #[must_use]
    pub(crate) fn equirect_binding(&self) -> Option<(&wgpu::TextureView, &wgpu::Sampler)> {
        let targets = self.targets.as_ref()?;
        let view = self
            .env_equirect
            .as_ref()
            .map_or(&targets.fallback_equirect_view, |equirect| &equirect.view);
        Some((view, &targets.equirect_sampler))
    }

    pub(crate) fn invalidate_env(&mut self) {
        self.env_dirty = true;
        self.pending_slice = None;
    }

    pub(crate) fn invalidate_all(&mut self) {
        self.brdf_dirty = true;
        self.env_dirty = true;
        self.pending_slice = None;
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.env_equirect.take() {
            memory.release_after(old.reservation, after);
        }
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
        self.environment_uploaded = false;
        self.last_env_sun_dir = None;
        self.last_seen_sun_dir = None;
        self.last_solar_irradiance = None;
        self.last_hdri_intensity = None;
        self.last_hdri_rotation_degrees = None;
        self.last_clouds = None;
        self.last_cloud_wind = Vec3::ZERO;
        self.invalidate_all();
    }

    pub(crate) fn copy_source_mip0_to_env_cube(&self, encoder: &mut wgpu::CommandEncoder) {
        let Some(targets) = &self.targets else {
            return;
        };
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &targets.source_cube,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &targets.env_cube,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: ENV_CUBE_SIZE,
                height: ENV_CUBE_SIZE,
                depth_or_array_layers: ENV_CUBE_FACES,
            },
        );
    }

    #[must_use]
    pub(crate) fn groups(&self) -> Option<&IblBindGroups> {
        self.targets.as_ref().map(|targets| &targets.groups)
    }

    #[must_use]
    pub(crate) fn opaque_bindings(&self) -> Option<IblOpaqueBindings<'_>> {
        self.targets.as_ref().map(|targets| IblOpaqueBindings {
            irradiance_sh: &targets.irradiance_sh,
            env_cube_view: &targets.cube_view,
            brdf_lut_view: &targets.brdf_lut_view,
            env_sampler: &targets.env_sampler,
        })
    }
}

impl Default for SkyIblResources {
    fn default() -> Self {
        Self {
            targets: None,
            environment_source: None,
            env_equirect: None,
            environment_uploaded: true,
            brdf_dirty: true,
            env_dirty: true,
            pending_slice: None,
            last_env_sun_dir: None,
            last_seen_sun_dir: None,
            last_solar_irradiance: None,
            last_hdri_intensity: None,
            last_hdri_rotation_degrees: None,
            last_clouds: None,
            last_cloud_wind: Vec3::ZERO,
        }
    }
}

fn upload_equirect_texture(
    gpu: &Gpu,
    memory: &mut GpuMemory,
    source: &EnvironmentMap,
) -> Result<EquirectTexture, IblError> {
    let reservation = memory.reserve(EQUIRECT_NAME, MemoryCategory::Textures, source.byte_len())?;
    let scope = ErrorScope::push(&gpu.device);
    let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("ibl env equirect"),
        size: wgpu::Extent3d {
            width: source.width(),
            height: source.height(),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: IBL_LUT_FORMAT,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    gpu.queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        source.rgba16f(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(source.width() * RGBA16F_BYTES_PER_PIXEL as u32),
            rows_per_image: Some(source.height()),
        },
        wgpu::Extent3d { width: source.width(), height: source.height(), depth_or_array_layers: 1 },
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    if let Some(error) = scope.pop() {
        memory.release_unused(reservation);
        return Err(IblError::Create(error.to_string()));
    }
    Ok(EquirectTexture { _texture: texture, view, reservation })
}

#[must_use]
pub(crate) fn env_cube_mip_size(mip: u32) -> u32 {
    (ENV_CUBE_SIZE >> mip).max(1)
}

fn aligned_stride<T>(uniform_align: u64) -> u64 {
    let align = uniform_align.max(1);
    (size_of::<T>() as u64).div_ceil(align) * align
}

fn env_cube_bytes() -> u64 {
    let texel = u64::from(IBL_LUT_FORMAT.block_copy_size(None).unwrap_or(8));
    (0..ENV_CUBE_MIPS)
        .map(|mip| {
            let side = u64::from(env_cube_mip_size(mip));
            side * side * u64::from(ENV_CUBE_FACES) * texel
        })
        .sum()
}

fn ibl_targets_bytes(uniform_align: u64) -> u64 {
    let texel = u64::from(IBL_LUT_FORMAT.block_copy_size(None).unwrap_or(8));
    let brdf_bytes = u64::from(BRDF_LUT_SIZE) * u64::from(BRDF_LUT_SIZE) * texel;
    let capture_param_bytes =
        aligned_stride::<CaptureSkyParams>(uniform_align) * CAPTURE_PARAM_SLOTS as u64;
    let prefilter_bytes =
        aligned_stride::<PrefilterParams>(uniform_align) * PREFILTER_MIP_COUNT as u64;
    brdf_bytes
        + env_cube_bytes() * 2
        + texel
        + IRRADIANCE_SH_BYTES
        + capture_param_bytes
        + prefilter_bytes
}

fn chord_length_sq(degrees: f32) -> f32 {
    let half = (degrees.to_radians() * 0.5).sin();
    4.0 * half * half
}

fn create_sky_capture_groups(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    atmosphere_uniforms: &wgpu::Buffer,
    sky_view_view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    mip0_storage_view: &wgpu::TextureView,
    capture_params: &wgpu::Buffer,
    capture_param_stride: u64,
    clouds: &IblCloudBindings<'_>,
) -> (wgpu::BindGroup, [wgpu::BindGroup; CAPTURE_SLICE_COUNT]) {
    let make = |slot: usize| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ibl env capture"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: atmosphere_uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(sky_view_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(mip0_storage_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: capture_params,
                        offset: capture_param_stride * slot as u64,
                        size: NonZeroU64::new(size_of::<CaptureSkyParams>() as u64),
                    }),
                },
                wgpu::BindGroupEntry { binding: 5, resource: clouds.uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(clouds.shape_view),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(clouds.weather_view),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: wgpu::BindingResource::TextureView(clouds.transmittance_view),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: wgpu::BindingResource::Sampler(clouds.repeat_sampler),
                },
            ],
        })
    };
    let full = make(0);
    let slices = array::from_fn(|slice| make(slice + 1));
    (full, slices)
}

fn create_equirect_capture_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    atmosphere_uniforms: &wgpu::Buffer,
    equirect_view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    mip0_storage_view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("ibl env capture equirect"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: atmosphere_uniforms.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(equirect_view),
            },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(mip0_storage_view),
            },
        ],
    })
}

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use glam::Vec3;

    use super::*;

    fn cube_face_direction(face: u32, u: f32, v: f32) -> Vec3 {
        match face {
            0 => Vec3::new(1.0, -v, -u),
            1 => Vec3::new(-1.0, -v, u),
            2 => Vec3::new(u, 1.0, v),
            3 => Vec3::new(u, -1.0, -v),
            4 => Vec3::new(u, -v, 1.0),
            _ => Vec3::new(-u, -v, -1.0),
        }
        .normalize()
    }

    fn sh_basis(n: Vec3) -> [f32; IRRADIANCE_SH_COEFFS] {
        [
            0.28209479,
            0.48860251 * n.y,
            0.48860251 * n.z,
            0.48860251 * n.x,
            1.092_548_5 * n.x * n.y,
            1.092_548_5 * n.y * n.z,
            0.31539157 * (3.0 * n.z * n.z - 1.0),
            1.092_548_5 * n.x * n.z,
            0.54627422 * (n.x * n.x - n.y * n.y),
        ]
    }

    fn project_irradiance_sh(radiance: impl Fn(Vec3) -> Vec3) -> [Vec3; IRRADIANCE_SH_COEFFS] {
        let side = env_cube_mip_size(IRRADIANCE_SH_MIP);
        let mut accum = [Vec3::ZERO; IRRADIANCE_SH_COEFFS];
        let mut total_weight = 0.0_f32;
        for face in 0..ENV_CUBE_FACES {
            for y in 0..side {
                let v = (y as f32 + 0.5) / side as f32 * 2.0 - 1.0;
                for x in 0..side {
                    let u = (x as f32 + 0.5) / side as f32 * 2.0 - 1.0;
                    let dir = cube_face_direction(face, u, v);
                    let d_omega = 4.0 / (1.0 + u * u + v * v).powf(1.5);
                    let l = radiance(dir);
                    let basis = sh_basis(dir);
                    for (slot, y_lm) in accum.iter_mut().zip(basis) {
                        *slot += l * (y_lm * d_omega);
                    }
                    total_weight += d_omega;
                }
            }
        }
        let norm = 4.0 * PI / total_weight;
        let band_weights = [
            PI,
            2.0 * PI / 3.0,
            2.0 * PI / 3.0,
            2.0 * PI / 3.0,
            PI / 4.0,
            PI / 4.0,
            PI / 4.0,
            PI / 4.0,
            PI / 4.0,
        ];
        array::from_fn(|k| accum[k] * (norm * band_weights[k]))
    }

    fn evaluate_sh_irradiance(n: Vec3, coeffs: &[Vec3; IRRADIANCE_SH_COEFFS]) -> Vec3 {
        let basis = sh_basis(n);
        let mut sum = Vec3::ZERO;
        for (coeff, y_lm) in coeffs.iter().zip(basis) {
            sum += *coeff * y_lm;
        }
        sum.max(Vec3::ZERO)
    }

    #[test]
    fn prefilter_and_capture_params_are_16_byte_aligned() {
        assert_eq!(size_of::<CaptureSkyParams>() % 16, 0);
        assert_eq!(size_of::<CaptureSkyParams>(), 16);
        assert_eq!(size_of::<PrefilterParams>() % 16, 0);
        assert_eq!(size_of::<PrefilterParams>(), 16);
    }

    #[test]
    fn uniform_sky_irradiance_is_pi_times_sky_in_every_direction() {
        let sky = Vec3::new(1.5, 2.25, 4.0);
        let coeffs = project_irradiance_sh(|_| sky);
        for (index, coeff) in coeffs.iter().enumerate().skip(1) {
            assert!(
                coeff.abs().max_element() < 1e-4,
                "higher-order coeff[{index}] should vanish for uniform sky: {coeff:?}"
            );
        }
        let expected = sky * PI;
        let normals = [
            Vec3::X,
            Vec3::NEG_X,
            Vec3::Y,
            Vec3::NEG_Y,
            Vec3::Z,
            Vec3::NEG_Z,
            Vec3::new(0.3, 0.8, -0.5).normalize(),
        ];
        for normal in normals {
            let irradiance = evaluate_sh_irradiance(normal, &coeffs);
            let error = (irradiance - expected).abs().max_element();
            assert!(
                error < 1e-3,
                "normal {normal:?}: expected {expected:?}, got {irradiance:?} (error {error})"
            );
        }
    }

    fn sun_at(elevation_degrees: f32) -> Vec3 {
        let rad = elevation_degrees.to_radians();
        Vec3::new(rad.cos(), rad.sin(), 0.0).normalize()
    }

    #[test]
    fn dirty_flags_rebuild_brdf_once_and_track_irradiance() {
        let mut ibl = SkyIblResources::default();
        let sun = sun_at(45.0);
        let irradiance = Vec3::splat(100_000.0);
        assert_eq!(
            ibl.prepare(sun, irradiance, 1.0, 0.0, None, Vec3::ZERO, IblCadence::TimeSliced),
            IblDirty { brdf_lut: true, env: IblEnvUpdate::Full }
        );
        assert_eq!(
            ibl.prepare(sun, irradiance, 1.0, 0.0, None, Vec3::ZERO, IblCadence::TimeSliced),
            IblDirty { brdf_lut: false, env: IblEnvUpdate::None }
        );
        assert_eq!(
            ibl.prepare(
                sun,
                Vec3::splat(50_000.0),
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced,
            ),
            IblDirty { brdf_lut: false, env: IblEnvUpdate::Full }
        );
        ibl.invalidate_env();
        assert_eq!(
            ibl.prepare(
                sun,
                Vec3::splat(50_000.0),
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced,
            ),
            IblDirty { brdf_lut: false, env: IblEnvUpdate::Full }
        );
        ibl.invalidate_all();
        assert_eq!(
            ibl.prepare(
                sun,
                Vec3::splat(50_000.0),
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced,
            ),
            IblDirty { brdf_lut: true, env: IblEnvUpdate::Full }
        );
    }

    #[test]
    fn time_sliced_ibl_steps_through_faces_prefilter_and_sh() {
        let mut ibl = SkyIblResources::default();
        let initial = sun_at(45.0);
        let irradiance = Vec3::splat(100_000.0);
        assert_eq!(
            ibl.prepare(initial, irradiance, 1.0, 0.0, None, Vec3::ZERO, IblCadence::TimeSliced)
                .env,
            IblEnvUpdate::Full
        );

        let moved = sun_at(45.5);
        let expected = [
            IblSlice::CaptureFaces { first: 0, count: 3 },
            IblSlice::CaptureFaces { first: 3, count: 3 },
            IblSlice::DownsampleMips,
            IblSlice::PrefilterMip(0),
            IblSlice::PrefilterMip(1),
            IblSlice::PrefilterMip(2),
            IblSlice::PrefilterMip(3),
            IblSlice::PrefilterMip(4),
            IblSlice::PrefilterMip(5),
            IblSlice::IrradianceSh,
        ];
        for slice in expected {
            assert_eq!(
                ibl.prepare(moved, irradiance, 1.0, 0.0, None, Vec3::ZERO, IblCadence::TimeSliced)
                    .env,
                IblEnvUpdate::Step(slice)
            );
        }
        assert_eq!(
            ibl.prepare(moved, irradiance, 1.0, 0.0, None, Vec3::ZERO, IblCadence::TimeSliced).env,
            IblEnvUpdate::None
        );
    }

    #[test]
    fn time_sliced_ibl_skips_tiny_motion_and_snaps_on_large_jump() {
        let mut ibl = SkyIblResources::default();
        let start = sun_at(45.0);
        let irradiance = Vec3::splat(100_000.0);
        assert_eq!(
            ibl.prepare(start, irradiance, 1.0, 0.0, None, Vec3::ZERO, IblCadence::TimeSliced).env,
            IblEnvUpdate::Full
        );

        assert_eq!(
            ibl.prepare(
                sun_at(45.01),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced,
            )
            .env,
            IblEnvUpdate::None
        );
        assert_eq!(
            ibl.prepare(
                sun_at(45.2),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced
            )
            .env,
            IblEnvUpdate::Step(IblSlice::CaptureFaces { first: 0, count: 3 })
        );
        assert_eq!(
            ibl.prepare(
                sun_at(45.4),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced
            )
            .env,
            IblEnvUpdate::Step(IblSlice::CaptureFaces { first: 3, count: 3 })
        );
        assert_eq!(
            ibl.prepare(
                sun_at(60.0),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced
            )
            .env,
            IblEnvUpdate::Full
        );
        assert_eq!(
            ibl.prepare(
                sun_at(60.0),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced
            )
            .env,
            IblEnvUpdate::None
        );
    }

    #[test]
    fn immediate_ibl_cadence_flushes_pending_slice_for_captures() {
        let mut ibl = SkyIblResources::default();
        let irradiance = Vec3::splat(100_000.0);
        assert_eq!(
            ibl.prepare(
                sun_at(45.0),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced
            )
            .env,
            IblEnvUpdate::Full
        );
        assert_eq!(
            ibl.prepare(
                sun_at(45.5),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::TimeSliced
            )
            .env,
            IblEnvUpdate::Step(IblSlice::CaptureFaces { first: 0, count: 3 })
        );
        assert_eq!(
            ibl.prepare(
                sun_at(45.5),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::Immediate
            )
            .env,
            IblEnvUpdate::Full
        );
        assert_eq!(
            ibl.prepare(
                sun_at(45.5),
                irradiance,
                1.0,
                0.0,
                None,
                Vec3::ZERO,
                IblCadence::Immediate
            )
            .env,
            IblEnvUpdate::None
        );
    }

    #[test]
    fn cloud_changes_and_wind_drift_trigger_ibl_updates() {
        let mut ibl = SkyIblResources::default();
        let sun = sun_at(45.0);
        let irradiance = Vec3::splat(100_000.0);
        let clouds =
            Clouds { coverage: 0.48, density: 1.0, wind_speed: 15.0, shadow_strength: 0.85 };
        assert_eq!(
            ibl.prepare(sun, irradiance, 1.0, 0.0, None, Vec3::ZERO, IblCadence::TimeSliced).env,
            IblEnvUpdate::Full
        );
        assert_eq!(
            ibl.prepare(
                sun,
                irradiance,
                1.0,
                0.0,
                Some(clouds),
                Vec3::ZERO,
                IblCadence::TimeSliced,
            )
            .env,
            IblEnvUpdate::Full
        );
        assert_eq!(
            ibl.prepare(
                sun,
                irradiance,
                1.0,
                0.0,
                Some(clouds),
                Vec3::new(100.0, 0.0, 0.0),
                IblCadence::TimeSliced,
            )
            .env,
            IblEnvUpdate::None
        );
        assert_eq!(
            ibl.prepare(
                sun,
                irradiance,
                1.0,
                0.0,
                Some(clouds),
                Vec3::new(500.0, 0.0, 0.0),
                IblCadence::TimeSliced,
            )
            .env,
            IblEnvUpdate::Step(IblSlice::CaptureFaces { first: 0, count: 3 })
        );
    }

    #[test]
    fn environment_map_validates_dimensions_and_byte_length() {
        let ok = EnvironmentMap::new(4, 2, vec![0u8; 4 * 2 * 8]).expect("valid env map");
        assert_eq!(ok.width(), 4);
        assert_eq!(ok.height(), 2);
        assert_eq!(ok.byte_len(), 64);

        assert_eq!(
            EnvironmentMap::new(0, 2, Vec::new()),
            Err(EnvironmentMapError::InvalidDimensions { width: 0, height: 2 })
        );
        assert_eq!(
            EnvironmentMap::new(MAX_ENVIRONMENT_WIDTH + 1, 2, Vec::new()),
            Err(EnvironmentMapError::InvalidDimensions {
                width: MAX_ENVIRONMENT_WIDTH + 1,
                height: 2,
            })
        );
        assert_eq!(
            EnvironmentMap::new(2, MAX_ENVIRONMENT_HEIGHT + 1, Vec::new()),
            Err(EnvironmentMapError::InvalidDimensions {
                width: 2,
                height: MAX_ENVIRONMENT_HEIGHT + 1,
            })
        );
        assert_eq!(
            EnvironmentMap::new(4, 2, vec![0u8; 16]),
            Err(EnvironmentMapError::InvalidByteLength { actual: 16, expected: 64 })
        );
    }

    #[test]
    fn env_cube_has_128_base_size_7_mips_and_16_irradiance_mip() {
        assert_eq!(ENV_CUBE_SIZE, 128);
        assert_eq!(ENV_CUBE_MIPS, 7);
        assert_eq!(PREFILTER_MIP_COUNT, 6);
        let mip_sizes: Vec<u32> = (0..ENV_CUBE_MIPS).map(env_cube_mip_size).collect();
        assert_eq!(mip_sizes, vec![128, 64, 32, 16, 8, 4, 2]);
        assert_eq!(env_cube_mip_size(IRRADIANCE_SH_MIP), 16);
    }

    #[test]
    fn ibl_targets_bytes_accounts_for_source_and_prefiltered_cubemaps() {
        let single_cube = (0..ENV_CUBE_MIPS)
            .map(|mip| {
                let side = u64::from(env_cube_mip_size(mip));
                side * side * u64::from(ENV_CUBE_FACES) * 8
            })
            .sum::<u64>();
        assert_eq!(env_cube_bytes(), single_cube);
        let expected = u64::from(BRDF_LUT_SIZE) * u64::from(BRDF_LUT_SIZE) * 8
            + single_cube * 2
            + 8
            + IRRADIANCE_SH_BYTES
            + 256 * CAPTURE_PARAM_SLOTS as u64
            + 256 * PREFILTER_MIP_COUNT as u64;
        assert_eq!(ibl_targets_bytes(256), expected);
    }
}
