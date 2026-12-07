use std::array;

use bytemuck::{Pod, Zeroable};
use glam::camera::rh::proj::directx;
use thiserror::Error;

use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    frame::SurfaceSize,
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    pipelines::Layouts,
};

pub(crate) const GTAO_WORKGROUP_SIZE: u32 = 8;
pub(crate) const GTAO_PREFILTER_TILE_SIZE: u32 = 16;
pub(crate) const GTAO_DENOISE_TILE_WIDTH: u32 = GTAO_WORKGROUP_SIZE * 2;
pub(crate) const GTAO_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
pub(crate) const GTAO_AO_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
pub(crate) const GTAO_EDGES_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;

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
}

impl GtaoUniforms {
    #[must_use]
    pub(crate) fn new(camera: &Camera, width: u32, height: u32) -> Self {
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
            noise_index: 0,
        }
    }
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
    _ao_term: wgpu::Texture,
    ao_term_view: wgpu::TextureView,
    _ao_scratch: wgpu::Texture,
    _edges: wgpu::Texture,
    mip4_group: Option<(wgpu::BindGroup, u32, u32)>,
    main_group: wgpu::BindGroup,
    denoise_pass1_group: wgpu::BindGroup,
    denoise_pass2_group: wgpu::BindGroup,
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
    pub(crate) fn main_group(&self) -> &wgpu::BindGroup {
        &self.main_group
    }

    #[must_use]
    pub(crate) fn denoise_pass1_group(&self) -> &wgpu::BindGroup {
        &self.denoise_pass1_group
    }

    #[must_use]
    pub(crate) fn denoise_pass2_group(&self) -> &wgpu::BindGroup {
        &self.denoise_pass2_group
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
            usage: usage | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let ao_scratch = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao scratch"),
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
        let ao_scratch_view = ao_scratch.create_view(&wgpu::TextureViewDescriptor::default());
        let edges_view = edges.create_view(&wgpu::TextureViewDescriptor::default());

        let main_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao main"),
            layout: &layouts.gtao_main,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view_depth_full),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.point_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&ao_term_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&edges_view),
                },
            ],
        });

        let denoise_pass1_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao denoise pass 1"),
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
                    resource: wgpu::BindingResource::TextureView(&ao_scratch_view),
                },
            ],
        });

        let denoise_pass2_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao denoise pass 2"),
            layout: &layouts.gtao_denoise,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&ao_scratch_view),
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
                    resource: wgpu::BindingResource::TextureView(&ao_term_view),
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
            _ao_term: ao_term,
            ao_term_view,
            _ao_scratch: ao_scratch,
            _edges: edges,
            mip4_group,
            main_group,
            denoise_pass1_group,
            denoise_pass2_group,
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
    pub(crate) fn ao_view(&self, active: bool) -> &wgpu::TextureView {
        if active && let Some(targets) = &self.targets {
            return &targets.ao_term_view;
        }
        &self.fallback_view
    }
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
mod tests {
    use std::{mem, sync::mpsc};

    use futures_executor::block_on;
    use glam::{Quat, Vec3};

    use super::*;
    use crate::{
        device::TEXTURE_SLOTS,
        pipelines::{self, DEPTH},
        shader::Sources,
    };

    fn hilbert_index(mut x: u32, mut y: u32) -> u32 {
        x &= 63;
        y &= 63;
        let mut index = 0u32;
        let mut s = 32u32;
        while s > 0 {
            let rx = u32::from((x & s) != 0);
            let ry = u32::from((y & s) != 0);
            index += s * s * ((3 * rx) ^ ry);
            if ry == 0 {
                if rx == 1 {
                    x = 63 - x;
                    y = 63 - y;
                }
                mem::swap(&mut x, &mut y);
            }
            s >>= 1;
        }
        index
    }

    fn spatio_temporal_noise(x: u32, y: u32, noise_index: u32) -> [f32; 2] {
        let idx = (hilbert_index(x, y) + 288 * (noise_index & 63)) as f32;
        [(0.5 + 0.754_877_7 * idx).fract(), (0.5 + 0.569_840_3 * idx).fract()]
    }

    #[test]
    fn gtao_uniforms_matches_intel_xegtao_constants_and_projection() {
        assert_eq!(size_of::<GtaoUniforms>() % 16, 0);
        assert_eq!(size_of::<GtaoUniforms>(), 96);

        let camera =
            Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
        let uniforms = GtaoUniforms::new(&camera, 1920, 1080);
        assert_eq!(uniforms.viewport_size, [1920, 1080]);
        assert!((uniforms.viewport_pixel_size[0] - 1.0 / 1920.0).abs() < 1e-8);
        assert!((uniforms.viewport_pixel_size[1] - 1.0 / 1080.0).abs() < 1e-8);
        assert_eq!(uniforms.max_mip, 4);
        assert_eq!(uniforms.depth_unpack_consts, [-Camera::NEAR, 0.0]);
        assert_eq!(uniforms.effect_radius, 0.5);
        assert_eq!(uniforms.effect_falloff_range, 0.615);
        assert_eq!(uniforms.radius_multiplier, 1.457);
        assert_eq!(uniforms.final_value_power, 2.2);
        assert_eq!(uniforms.denoise_blur_beta, 1.2);
        assert_eq!(uniforms.sample_distribution_power, 2.0);
        assert_eq!(uniforms.thin_occluder_compensation, 0.0);
        assert_eq!(uniforms.depth_mip_sampling_offset, 3.30);
        assert_eq!(uniforms.noise_index, 0);

        // Reversed-Z infinite depth unpacks to positive linear view-space depth.
        let sample_z = 3.0_f32;
        let screen_depth = Camera::NEAR / sample_z;
        let unpacked =
            uniforms.depth_unpack_consts[0] / (uniforms.depth_unpack_consts[1] - screen_depth);
        assert!((unpacked - sample_z).abs() < 1e-5, "unpacked = {unpacked}");

        // Center pixel UV (0.5, 0.5) maps to (0, 0, +z) in XeGTAO view space.
        let center_x = 0.5 * uniforms.ndc_to_view_mul[0] + uniforms.ndc_to_view_add[0];
        let center_y = 0.5 * uniforms.ndc_to_view_mul[1] + uniforms.ndc_to_view_add[1];
        assert!(center_x.abs() < 1e-6, "center_x = {center_x}");
        assert!(center_y.abs() < 1e-6, "center_y = {center_y}");

        // Top-right corner UV (1.0, 0.0) maps to (+tan_half_x, +tan_half_y).
        let tan_y = (30.0_f32.to_radians()).tan();
        let tan_x = tan_y * (1920.0 / 1080.0);
        assert!((uniforms.camera_tan_half_fov[0] - tan_x).abs() < 1e-5);
        assert!((uniforms.camera_tan_half_fov[1] - tan_y).abs() < 1e-5);
        let tr_x = 1.0 * uniforms.ndc_to_view_mul[0] + uniforms.ndc_to_view_add[0];
        let tr_y = 0.0 * uniforms.ndc_to_view_mul[1] + uniforms.ndc_to_view_add[1];
        assert!((tr_x - tan_x).abs() < 1e-5, "tr_x = {tr_x}, expected {tan_x}");
        assert!((tr_y - tan_y).abs() < 1e-5, "tr_y = {tr_y}, expected {tan_y}");

        // NDCToViewMul_x_PixelSize matches Intel's pixel viewspace step formula.
        let expected_px_x = uniforms.ndc_to_view_mul[0] * uniforms.viewport_pixel_size[0];
        let expected_px_y = uniforms.ndc_to_view_mul[1] * uniforms.viewport_pixel_size[1];
        assert!((uniforms.ndc_to_view_mul_x_pixel_size[0] - expected_px_x).abs() < 1e-8);
        assert!((uniforms.ndc_to_view_mul_x_pixel_size[1] - expected_px_y).abs() < 1e-8);
    }

    #[test]
    fn hilbert_curve_is_bijection_with_unit_steps_and_bounded_r2_noise() {
        let mut coords = vec![(0u32, 0u32); 64 * 64];
        let mut seen = vec![false; 64 * 64];
        for y in 0..64 {
            for x in 0..64 {
                let idx = hilbert_index(x, y) as usize;
                assert!(idx < 4096);
                assert!(!seen[idx], "duplicate hilbert index {idx} at ({x}, {y})");
                seen[idx] = true;
                coords[idx] = (x, y);

                let noise = spatio_temporal_noise(x, y, 0);
                assert!((0.0..1.0).contains(&noise[0]), "noise[0] out of range: {}", noise[0]);
                assert!((0.0..1.0).contains(&noise[1]), "noise[1] out of range: {}", noise[1]);
            }
        }
        for pair in coords.windows(2) {
            let (x0, y0) = pair[0];
            let (x1, y1) = pair[1];
            let dist = x0.abs_diff(x1) + y0.abs_diff(y1);
            assert_eq!(dist, 1, "non-adjacent step from ({x0},{y0}) to ({x1},{y1})");
        }
    }

    #[test]
    fn gtao_mip_count_and_budget_scale_with_resolution() {
        let cases = [(1, 1, 1), (4, 4, 3), (16, 16, 5), (1920, 1080, 5), (3840, 2160, 5)];
        for (width, height, expected_mips) in cases {
            assert_eq!(gtao_mip_count(width, height), expected_mips, "{width}x{height}");
        }
        assert_eq!(gtao_mip_size(1920, 1080, 0), (1920, 1080));
        assert_eq!(gtao_mip_size(1920, 1080, 1), (960, 540));
        assert_eq!(gtao_mip_size(1920, 1080, 4), (120, 67));

        let bytes_1080p = gtao_targets_bytes(1920, 1080);
        // 3 full-res 4-byte targets + 5-mip depth pyramid (~1.333x) ≈ 35.9 MiB.
        assert!(
            bytes_1080p > 35_000_000 && bytes_1080p < 37_000_000,
            "bytes_1080p = {bytes_1080p}"
        );
    }

    #[test]
    #[ignore = "needs a GPU"]
    fn gtao_compute_pipeline_occludes_corner_and_preserves_flat_plane_and_sky() {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::VULKAN | wgpu::Backends::METAL;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
        .expect("no Vulkan or Metal GPU adapter found");
        let required_features = wgpu::Features::TEXTURE_BINDING_ARRAY
            | wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
            | wgpu::Features::TEXTURE_COMPRESSION_BC
            | wgpu::Features::INDIRECT_FIRST_INSTANCE;
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("gtao test"),
            required_features,
            required_limits: wgpu::Limits {
                max_binding_array_elements_per_shader_stage: TEXTURE_SLOTS,
                ..wgpu::Limits::default()
            },
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))
        .expect("requesting a GPU device failed");

        let layouts = Layouts::new(&device);
        let sources = Sources::load().expect("loading shader sources failed");
        let pipelines = pipelines::build(&device, &layouts, false, &sources, None)
            .expect("building render and GTAO pipelines failed");

        const WIDTH: u32 = 64;
        const HEIGHT: u32 = 64;
        let camera =
            Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 60.0_f32.to_radians() };
        let uniforms = GtaoUniforms::new(&camera, WIDTH, HEIGHT);
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gtao test uniforms"),
            size: size_of::<GtaoUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniform_buffer, 0, bytemuck::bytes_of(&uniforms));
        let point_sampler = create_point_clamp_sampler(&device);

        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao test depth"),
            size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let seed_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gtao test seed depth"),
            source: wgpu::ShaderSource::Wgsl(
                "
@vertex
fn vs(@builtin(vertex_index) idx: u32) -> @builtin(position) vec4f {
    let pos = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    return vec4f(pos[idx], 0.0, 1.0);
}
@fragment
fn fs(@builtin(position) pos: vec4f) -> @builtin(frag_depth) f32 {
    if pos.y < 8.0 {
        return 0.0;
    }
    var d = 3.0;
    if pos.x >= 32.0 {
        d = max(3.0 - (pos.x - 32.0) * 0.25, 2.3);
    }
    return 0.05 / d;
}
"
                .into(),
            ),
        });
        let seed_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gtao test seed depth"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &seed_shader,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &seed_shader,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[],
            }),
            multiview_mask: None,
            cache: None,
        });

        let mips = gtao_mip_count(WIDTH, HEIGHT);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
        let view_depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao test view depth"),
            size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_DEPTH_FORMAT,
            usage,
            view_formats: &[],
        });
        let ao_term = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao test ao"),
            size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_AO_FORMAT,
            usage: usage | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let ao_scratch = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao test scratch"),
            size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_AO_FORMAT,
            usage,
            view_formats: &[],
        });
        let edges = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gtao test edges"),
            size: wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: GTAO_EDGES_FORMAT,
            usage,
            view_formats: &[],
        });
        let mip_views: Vec<wgpu::TextureView> = (0..mips)
            .map(|level| {
                view_depth.create_view(&wgpu::TextureViewDescriptor {
                    format: Some(GTAO_DEPTH_FORMAT),
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    ..wgpu::TextureViewDescriptor::default()
                })
            })
            .collect();
        let prefilter_0_to_3_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao test prefilter 0..3"),
            layout: &layouts.gtao_prefilter_0_to_3,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&point_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&mip_views[0]),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&mip_views[1]),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(&mip_views[2]),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&mip_views[3]),
                },
            ],
        });
        let prefilter_mip4_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao test prefilter mip4"),
            layout: &layouts.gtao_prefilter_mip4,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::TextureView(&mip_views[3]),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: wgpu::BindingResource::TextureView(&mip_views[4]),
                },
            ],
        });
        let (mip4_w, mip4_h) = gtao_mip_size(WIDTH, HEIGHT, 4);
        let view_depth_full = view_depth.create_view(&wgpu::TextureViewDescriptor::default());
        let ao_term_view = ao_term.create_view(&wgpu::TextureViewDescriptor::default());
        let ao_scratch_view = ao_scratch.create_view(&wgpu::TextureViewDescriptor::default());
        let edges_view = edges.create_view(&wgpu::TextureViewDescriptor::default());
        let main_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao test main"),
            layout: &layouts.gtao_main,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view_depth_full),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&point_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&ao_term_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&edges_view),
                },
            ],
        });
        let denoise_pass1_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao test denoise pass 1"),
            layout: &layouts.gtao_denoise,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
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
                    resource: wgpu::BindingResource::Sampler(&point_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&ao_scratch_view),
                },
            ],
        });
        let denoise_pass2_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gtao test denoise pass 2"),
            layout: &layouts.gtao_denoise,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform_buffer.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&ao_scratch_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&edges_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&point_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&ao_term_view),
                },
            ],
        });

        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gtao test readback"),
            size: (WIDTH * HEIGHT * 4) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut encoder =
            device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gtao") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gtao test seed depth"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&seed_pipeline);
            pass.draw(0..3, 0..1);
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipelines.gtao_prefilter_0_to_3);
            pass.set_bind_group(0, &prefilter_0_to_3_group, &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(GTAO_PREFILTER_TILE_SIZE),
                HEIGHT.div_ceil(GTAO_PREFILTER_TILE_SIZE),
                1,
            );
            pass.set_pipeline(&pipelines.gtao_prefilter_mip4);
            pass.set_bind_group(0, &prefilter_mip4_group, &[]);
            pass.dispatch_workgroups(
                mip4_w.div_ceil(GTAO_WORKGROUP_SIZE),
                mip4_h.div_ceil(GTAO_WORKGROUP_SIZE),
                1,
            );
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipelines.gtao_main);
            pass.set_bind_group(0, &main_group, &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(GTAO_WORKGROUP_SIZE),
                HEIGHT.div_ceil(GTAO_WORKGROUP_SIZE),
                1,
            );
        }
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
            pass.set_pipeline(&pipelines.gtao_denoise_pass);
            pass.set_bind_group(0, &denoise_pass1_group, &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(GTAO_DENOISE_TILE_WIDTH),
                HEIGHT.div_ceil(GTAO_WORKGROUP_SIZE),
                1,
            );
            pass.set_pipeline(&pipelines.gtao_denoise_final);
            pass.set_bind_group(0, &denoise_pass2_group, &[]);
            pass.dispatch_workgroups(
                WIDTH.div_ceil(GTAO_DENOISE_TILE_WIDTH),
                HEIGHT.div_ceil(GTAO_WORKGROUP_SIZE),
                1,
            );
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &ao_term,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(WIDTH * 4),
                    rows_per_image: Some(HEIGHT),
                },
            },
            wgpu::Extent3d { width: WIDTH, height: HEIGHT, depth_or_array_layers: 1 },
        );
        queue.submit([encoder.finish()]);

        let slice = readback.slice(..);
        let (sender, receiver) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            sender.send(result).expect("map receiver dropped");
        });
        device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: None })
            .expect("polling GPU device failed");
        receiver.recv().expect("map callback dropped").expect("mapping readback failed");

        let view = slice.get_mapped_range().expect("getting mapped range failed");
        let ao: &[f32] = bytemuck::cast_slice(&view);
        for (idx, &val) in ao.iter().enumerate() {
            assert!(val.is_finite() && (0.0..=1.0).contains(&val), "pixel {idx} invalid AO: {val}");
        }
        let sky_ao = ao[(2 * WIDTH + 10) as usize];
        let flat_ao = ao[(36 * WIDTH + 8) as usize];
        let corner_ao = ao[(36 * WIDTH + 31) as usize];
        assert!((sky_ao - 1.0).abs() < 1e-4, "sky AO should be 1.0, got {sky_ao}");
        assert!(flat_ao > 0.95, "flat plane AO should be near 1.0, got {flat_ao}");
        assert!(
            corner_ao < flat_ao - 0.1,
            "concave corner AO ({corner_ao}) should be noticeably occluded vs flat ({flat_ao})"
        );
    }
}
