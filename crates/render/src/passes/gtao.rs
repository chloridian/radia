use std::array;

use bytemuck::{Pod, Zeroable};
use glam::{Quat, Vec3, camera::rh::proj::directx};
use thiserror::Error;

use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    frame::SurfaceSize,
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    passes::taa::{HistoryClamp, TemporalBlend, camera_jumped},
    pipelines::Layouts,
};

pub(crate) const GTAO_WORKGROUP_SIZE: u32 = 8;
pub(crate) const GTAO_PREFILTER_TILE_SIZE: u32 = 16;
pub(crate) const GTAO_DENOISE_TILE_WIDTH: u32 = GTAO_WORKGROUP_SIZE * 2;
pub(crate) const GTAO_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
pub(crate) const GTAO_AO_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
pub(crate) const GTAO_EDGES_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;
pub(crate) const GTAO_TEMPORAL_BLEND: TemporalBlend =
    TemporalBlend { alpha: 0.05, clamp: HistoryClamp::MinMax };

const GTAO_NAME: &str = "gtao targets";
const GTAO_FALLBACK_NAME: &str = "gtao fallback";
const GTAO_DEPTH_MIPS: u32 = 5;
const PREFILTER_FIRST_PASS_MIPS: usize = 4;
const EFFECT_RADIUS: f32 = 0.5;
const EFFECT_FALLOFF_RANGE: f32 = 0.615;
const RADIUS_MULTIPLIER: f32 = 1.457;
const FINAL_VALUE_POWER: f32 = 2.2;
const DENOISE_BLUR_BETA: f32 = 1.2;
const SAMPLE_DISTRIBUTION_POWER: f32 = 2.0;
const THIN_OCCLUDER_COMPENSATION: f32 = 0.0;
const DEPTH_MIP_SAMPLING_OFFSET: f32 = 3.30;
const NOISE_INDEX_PERIOD: u32 = 64;
const FALLBACK_BYTES: u64 = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct GtaoUniforms {
    pub(crate) viewport_size: [u32; 2],
    pub(crate) viewport_pixel_size: [f32; 2],
    pub(crate) depth_unpack_consts: [f32; 2],
    pub(crate) camera_tan_half_fov: [f32; 2],
    pub(crate) ndc_to_view_mul: [f32; 2],
    pub(crate) ndc_to_view_add: [f32; 2],
    pub(crate) ndc_to_view_mul_x_pixel_size: [f32; 2],
    pub(crate) effect_radius: f32,
    pub(crate) effect_falloff_range: f32,
    pub(crate) radius_multiplier: f32,
    pub(crate) max_mip: u32,
    pub(crate) final_value_power: f32,
    pub(crate) denoise_blur_beta: f32,
    pub(crate) sample_distribution_power: f32,
    pub(crate) thin_occluder_compensation: f32,
    pub(crate) depth_mip_sampling_offset: f32,
    pub(crate) noise_index: u32,
    pub(crate) view_rows: [[f32; 4]; 3],
}

impl GtaoUniforms {
    #[must_use]
    pub(crate) fn new(camera: &Camera, width: u32, height: u32, frame_index: u32) -> Self {
        let width_f = width.max(1) as f32;
        let height_f = height.max(1) as f32;
        let viewport_pixel_size = [1.0 / width_f, 1.0 / height_f];
        let aspect = width_f / height_f;
        let proj = directx::perspective_infinite_reverse(camera.fov_y, aspect, Camera::NEAR);
        let depth_linearize_mul = -proj.w_axis.z;
        let mut depth_linearize_add = proj.z_axis.z;
        if depth_linearize_mul * depth_linearize_add < 0.0 {
            depth_linearize_add = -depth_linearize_add;
        }
        let tan_half_fov_y = (1.0 / proj.y_axis.y).max(1e-5);
        let tan_half_fov_x = (1.0 / proj.x_axis.x).max(1e-5);
        let ndc_to_view_mul = [tan_half_fov_x * 2.0, tan_half_fov_y * -2.0];
        let ndc_to_view_add = [-tan_half_fov_x, tan_half_fov_y];
        let ndc_to_view_mul_x_pixel_size = [
            ndc_to_view_mul[0] * viewport_pixel_size[0],
            ndc_to_view_mul[1] * viewport_pixel_size[1],
        ];
        Self {
            viewport_size: [width, height],
            viewport_pixel_size,
            depth_unpack_consts: [depth_linearize_mul, depth_linearize_add],
            camera_tan_half_fov: [tan_half_fov_x, tan_half_fov_y],
            ndc_to_view_mul,
            ndc_to_view_add,
            ndc_to_view_mul_x_pixel_size,
            effect_radius: EFFECT_RADIUS,
            effect_falloff_range: EFFECT_FALLOFF_RANGE,
            radius_multiplier: RADIUS_MULTIPLIER,
            max_mip: gtao_mip_count(width, height).saturating_sub(1),
            final_value_power: FINAL_VALUE_POWER,
            denoise_blur_beta: DENOISE_BLUR_BETA,
            sample_distribution_power: SAMPLE_DISTRIBUTION_POWER,
            thin_occluder_compensation: THIN_OCCLUDER_COMPENSATION,
            depth_mip_sampling_offset: DEPTH_MIP_SAMPLING_OFFSET,
            noise_index: frame_index % NOISE_INDEX_PERIOD,
            view_rows: xe_gtao_view_rows(camera.rotation),
        }
    }
}

pub(crate) struct GtaoTaaResetState<'a> {
    pub(crate) history_recreated: bool,
    pub(crate) history_needs_reset: bool,
    pub(crate) prev_active: bool,
    pub(crate) prev_show_ground: bool,
    pub(crate) show_ground: bool,
    pub(crate) prev_camera: Option<&'a Camera>,
    pub(crate) camera: &'a Camera,
}

#[derive(Debug, Error)]
pub(crate) enum GtaoError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {GTAO_NAME} failed: {0}")]
    Create(String),
}

pub(crate) struct GtaoTargets {
    _view_depth: wgpu::Texture,
    _dummy_mips: Vec<wgpu::Texture>,
    prefilter_mip_views: [wgpu::TextureView; PREFILTER_FIRST_PASS_MIPS],
    view_depth_full: wgpu::TextureView,
    _ao_term: wgpu::Texture,
    ao_term_view: wgpu::TextureView,
    _ao_denoised: wgpu::Texture,
    ao_denoised_view: wgpu::TextureView,
    _edges: wgpu::Texture,
    edges_view: wgpu::TextureView,
    mip4_group: Option<(wgpu::BindGroup, u32, u32)>,
    denoise_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    reservation: Reservation,
}

impl GtaoTargets {
    #[must_use]
    pub(crate) fn prefilter_mip_views(&self) -> &[wgpu::TextureView; PREFILTER_FIRST_PASS_MIPS] {
        &self.prefilter_mip_views
    }

    #[must_use]
    pub(crate) fn mip4_group(&self) -> Option<&(wgpu::BindGroup, u32, u32)> {
        self.mip4_group.as_ref()
    }

    #[must_use]
    pub(crate) fn create_main_group(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        uniforms: &wgpu::Buffer,
        point_sampler: &wgpu::Sampler,
        depth_normals: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao main"),
            layout: &layouts.gtao_main,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.view_depth_full),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(point_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&self.ao_term_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&self.edges_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(depth_normals),
                },
            ],
        })
    }

    #[must_use]
    pub(crate) fn denoise_group(&self) -> &wgpu::BindGroup {
        &self.denoise_group
    }

    #[must_use]
    pub(crate) fn ao_denoised_view(&self) -> &wgpu::TextureView {
        &self.ao_denoised_view
    }
}

pub(crate) struct GtaoResources {
    _fallback: wgpu::Texture,
    fallback_view: wgpu::TextureView,
    point_sampler: wgpu::Sampler,
    fallback_reservation: Option<Reservation>,
    targets: Option<GtaoTargets>,
}

impl GtaoResources {
    pub(crate) fn new(gpu: &Gpu, memory: &mut GpuMemory) -> Self {
        let size = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        let fallback = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao fallback"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_AO_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &fallback,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &1.0_f32.to_ne_bytes(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(FALLBACK_BYTES as u32),
                rows_per_image: None,
            },
            size,
        );
        let fallback_view = fallback.create_view(&wgpu::TextureViewDescriptor::default());
        let point_sampler = create_point_clamp_sampler(&gpu.device);
        let fallback_reservation =
            memory.reserve(GTAO_FALLBACK_NAME, MemoryCategory::RenderTargets, FALLBACK_BYTES).ok();
        Self {
            _fallback: fallback,
            fallback_view,
            point_sampler,
            fallback_reservation,
            targets: None,
        }
    }

    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        layouts: &Layouts,
        uniforms: &wgpu::Buffer,
        size: SurfaceSize,
    ) -> Result<bool, GtaoError> {
        let (width, height) = (size.width.get(), size.height.get());
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let mips = gtao_mip_count(width, height);
        let bytes = gtao_targets_bytes(width, height);
        let reservation = memory.reserve(GTAO_NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
        let view_depth = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao view depth"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_DEPTH_FORMAT,
            usage,
            view_formats: &[],
        });
        let ao_term = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_AO_FORMAT,
            usage,
            view_formats: &[],
        });
        let ao_denoised = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao denoised"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_AO_FORMAT,
            usage,
            view_formats: &[],
        });
        let edges = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao edges"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_EDGES_FORMAT,
            usage,
            view_formats: &[],
        });
        let view_depth_full = view_depth.create_view(&wgpu::TextureViewDescriptor::default());
        let mip_view = |level| {
            view_depth.create_view(&wgpu::TextureViewDescriptor {
                label: Some("gtao view depth mip"),
                format: Some(GTAO_DEPTH_FORMAT),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_mip_level: level,
                mip_level_count: Some(1),
                base_array_layer: 0,
                array_layer_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        };
        let mut dummy_mips = Vec::new();
        let prefilter_mip_views: [wgpu::TextureView; PREFILTER_FIRST_PASS_MIPS] =
            array::from_fn(|index| {
                let level = index as u32;
                if level < mips {
                    mip_view(level)
                } else {
                    let dummy = gpu.device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("gtao dummy depth mip"),
                        size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: GTAO_DEPTH_FORMAT,
                        usage: wgpu::TextureUsages::STORAGE_BINDING,
                        view_formats: &[],
                    });
                    let view = dummy.create_view(&wgpu::TextureViewDescriptor::default());
                    dummy_mips.push(dummy);
                    view
                }
            });
        let mip4_group = (mips >= GTAO_DEPTH_MIPS).then(|| {
            let mip4_view = mip_view(4);
            let (mip4_w, mip4_h) = gtao_mip_size(width, height, 4);
            let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gtao prefilter mip4"),
                layout: &layouts.gtao_prefilter_mip4,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&prefilter_mip_views[3]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::TextureView(&mip4_view),
                    },
                ],
            });
            (group, mip4_w, mip4_h)
        });
        let ao_term_view = ao_term.create_view(&wgpu::TextureViewDescriptor::default());
        let ao_denoised_view = ao_denoised.create_view(&wgpu::TextureViewDescriptor::default());
        let edges_view = edges.create_view(&wgpu::TextureViewDescriptor::default());

        let denoise_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao denoise"),
            layout: &layouts.gtao_denoise,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&ao_term_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&edges_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.point_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&ao_denoised_view),
                },
            ],
        });

        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(GtaoError::Create(error.to_string()));
        }

        let next = GtaoTargets {
            _view_depth: view_depth,
            _dummy_mips: dummy_mips,
            prefilter_mip_views,
            view_depth_full,
            _ao_term: ao_term,
            ao_term_view,
            _ao_denoised: ao_denoised,
            ao_denoised_view,
            _edges: edges,
            edges_view,
            mip4_group,
            denoise_group,
            width,
            height,
            reservation,
        };
        if let Some(old) = self.targets.replace(next) {
            memory.release_after(old.reservation, last_submitted);
        }
        Ok(true)
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
        if let Some(fallback) = self.fallback_reservation.take() {
            memory.release_after(fallback, after);
        }
    }

    #[must_use]
    pub(crate) fn point_sampler(&self) -> &wgpu::Sampler {
        &self.point_sampler
    }

    #[must_use]
    pub(crate) fn targets(&self) -> Option<&GtaoTargets> {
        self.targets.as_ref()
    }

    #[must_use]
    pub(crate) fn fallback_view(&self) -> &wgpu::TextureView {
        &self.fallback_view
    }
}

#[must_use]
pub(crate) fn should_reset_gtao_taa(state: &GtaoTaaResetState<'_>) -> bool {
    state.history_recreated
        || state.history_needs_reset
        || !state.prev_active
        || state.prev_show_ground != state.show_ground
        || state.prev_camera.is_none_or(|prev| camera_jumped(prev, state.camera))
}

#[must_use]
pub(crate) fn xe_gtao_view_rows(rotation: Quat) -> [[f32; 4]; 3] {
    let right = rotation * Vec3::X;
    let up = rotation * Vec3::Y;
    let forward = rotation * Vec3::NEG_Z;
    [right.extend(0.0).to_array(), up.extend(0.0).to_array(), forward.extend(0.0).to_array()]
}

#[must_use]
pub(crate) fn create_point_clamp_sampler(device: &wgpu::Device) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("gtao point clamp"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..wgpu::SamplerDescriptor::default()
    })
}

#[must_use]
pub(crate) fn gtao_mip_count(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height).max(1);
    (u32::BITS - max_dim.leading_zeros()).min(GTAO_DEPTH_MIPS)
}

#[must_use]
pub(crate) fn gtao_mip_size(width: u32, height: u32, level: u32) -> (u32, u32) {
    ((width >> level).max(1), (height >> level).max(1))
}

#[must_use]
pub(crate) fn gtao_targets_bytes(width: u32, height: u32) -> u64 {
    let depth_texel = u64::from(GTAO_DEPTH_FORMAT.block_copy_size(None).unwrap_or(4));
    let ao_texel = u64::from(GTAO_AO_FORMAT.block_copy_size(None).unwrap_or(4));
    let edges_texel = u64::from(GTAO_EDGES_FORMAT.block_copy_size(None).unwrap_or(4));
    let mips = gtao_mip_count(width, height);
    let mut depth_bytes = 0u64;
    for level in 0..mips {
        let (mip_w, mip_h) = gtao_mip_size(width, height, level);
        depth_bytes = depth_bytes.saturating_add(u64::from(mip_w) * u64::from(mip_h) * depth_texel);
    }
    let dummy_count = (PREFILTER_FIRST_PASS_MIPS as u32).saturating_sub(mips);
    depth_bytes = depth_bytes.saturating_add(u64::from(dummy_count) * depth_texel);
    let full_pixels = u64::from(width) * u64::from(height);
    let ao_ping_pong = full_pixels.saturating_mul(ao_texel).saturating_mul(2);
    let edges = full_pixels.saturating_mul(edges_texel);
    depth_bytes.saturating_add(ao_ping_pong).saturating_add(edges)
}

#[cfg(test)]
#[path = "gtao_tests.rs"]
mod tests;
