use std::array;

use bytemuck::{Pod, Zeroable};

use crate::{
    device::Gpu,
    memory::{GpuMemory, MemoryCategory, Reservation},
    settings::{BloomSettings, LensFlareSettings},
};

pub(crate) const BLOOM_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(crate) const MAX_BLOOM_MIPS: usize = 6;
pub(crate) const MAX_BLOOM_PASSES: usize = MAX_BLOOM_MIPS * 2 - 1;
pub(crate) const MAX_LENS_FLARE_GHOSTS: u32 = 8;

const BLACK_BYTES: u64 = 8;
const BLACK_TEXEL: [u8; 8] = [0; 8];

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct BloomParams {
    pub(crate) texel_size: [f32; 2],
    pub(crate) threshold: f32,
    pub(crate) knee: f32,
    pub(crate) radius: f32,
    pub(crate) first_pass: u32,
    pub(crate) _pad: [u32; 2],
}

impl BloomParams {
    #[must_use]
    pub(crate) fn downsample(
        source_size: [u32; 2],
        settings: &BloomSettings,
        first_pass: bool,
    ) -> Self {
        Self {
            texel_size: [
                1.0 / (source_size[0].max(1) as f32),
                1.0 / (source_size[1].max(1) as f32),
            ],
            threshold: settings.threshold.max(0.0),
            knee: settings.knee.max(0.0),
            radius: settings.radius.max(0.0),
            first_pass: u32::from(first_pass),
            _pad: [0; 2],
        }
    }

    #[must_use]
    pub(crate) fn upsample(source_size: [u32; 2], settings: &BloomSettings) -> Self {
        Self {
            texel_size: [
                1.0 / (source_size[0].max(1) as f32),
                1.0 / (source_size[1].max(1) as f32),
            ],
            threshold: 0.0,
            knee: 0.0,
            radius: settings.radius.max(0.0),
            first_pass: 0,
            _pad: [0; 2],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct LensFlareParams {
    pub(crate) texel_size: [f32; 2],
    pub(crate) ghost_dispersal: f32,
    pub(crate) halo_width: f32,
    pub(crate) chromatic_distortion: f32,
    pub(crate) ghost_count: u32,
    pub(crate) _pad: [u32; 2],
}

impl LensFlareParams {
    #[must_use]
    pub(crate) fn new(source_size: [u32; 2], settings: &LensFlareSettings) -> Self {
        Self {
            texel_size: [
                1.0 / (source_size[0].max(1) as f32),
                1.0 / (source_size[1].max(1) as f32),
            ],
            ghost_dispersal: settings.ghost_dispersal.max(0.0),
            halo_width: settings.halo_width.max(0.0),
            chromatic_distortion: settings.chromatic_distortion.max(0.0),
            ghost_count: settings.ghost_count.min(MAX_LENS_FLARE_GHOSTS),
            _pad: [0; 2],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ToneMapParams {
    pub(crate) bloom_intensity: f32,
    pub(crate) lens_flare_intensity: f32,
    pub(crate) _pad: [f32; 2],
}

pub(crate) struct BloomResources {
    _black: wgpu::Texture,
    black_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    params_buffers: [wgpu::Buffer; MAX_BLOOM_PASSES],
    lens_flare_params_buffer: wgpu::Buffer,
    tone_map_params_buffer: wgpu::Buffer,
    _reservation: Option<Reservation>,
}

impl BloomResources {
    pub(crate) fn new(gpu: &Gpu, memory: &mut GpuMemory) -> Self {
        let size = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        let black = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("post process black fallback"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: BLOOM_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &black,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &BLACK_TEXEL,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(BLACK_BYTES as u32),
                rows_per_image: None,
            },
            size,
        );
        let black_view = black.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("post process linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let params_buffers: [wgpu::Buffer; MAX_BLOOM_PASSES] = array::from_fn(|_| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bloom params"),
                size: size_of::<BloomParams>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let lens_flare_params_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lens flare params"),
            size: size_of::<LensFlareParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tone_map_params_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("tone map params"),
            size: size_of::<ToneMapParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let reservation = memory
            .reserve("post process fallback", MemoryCategory::RenderTargets, BLACK_BYTES)
            .ok();
        Self {
            _black: black,
            black_view,
            sampler,
            params_buffers,
            lens_flare_params_buffer,
            tone_map_params_buffer,
            _reservation: reservation,
        }
    }

    pub(crate) fn write_bloom_pass(&self, queue: &wgpu::Queue, slot: usize, params: &BloomParams) {
        if let Some(buffer) = self.params_buffers.get(slot) {
            queue.write_buffer(buffer, 0, bytemuck::bytes_of(params));
        }
    }

    pub(crate) fn write_lens_flare_params(&self, queue: &wgpu::Queue, params: &LensFlareParams) {
        queue.write_buffer(&self.lens_flare_params_buffer, 0, bytemuck::bytes_of(params));
    }

    pub(crate) fn write_tone_map_params(&self, queue: &wgpu::Queue, params: &ToneMapParams) {
        queue.write_buffer(&self.tone_map_params_buffer, 0, bytemuck::bytes_of(params));
    }

    #[must_use]
    pub(crate) fn black_view(&self) -> &wgpu::TextureView {
        &self.black_view
    }

    #[must_use]
    pub(crate) fn sampler(&self) -> &wgpu::Sampler {
        &self.sampler
    }

    #[must_use]
    pub(crate) fn params_buffer(&self, slot: usize) -> &wgpu::Buffer {
        &self.params_buffers[slot]
    }

    #[must_use]
    pub(crate) fn lens_flare_params_buffer(&self) -> &wgpu::Buffer {
        &self.lens_flare_params_buffer
    }

    #[must_use]
    pub(crate) fn tone_map_params_buffer(&self) -> &wgpu::Buffer {
        &self.tone_map_params_buffer
    }
}

#[must_use]
pub(crate) fn bloom_mip_sizes(width: u32, height: u32, requested_mips: u32) -> Vec<[u32; 2]> {
    let max_mips = requested_mips.clamp(1, MAX_BLOOM_MIPS as u32) as usize;
    let mut sizes = Vec::with_capacity(max_mips);
    let mut mip_w = width / 2;
    let mut mip_h = height / 2;
    while sizes.len() < max_mips && mip_w >= 2 && mip_h >= 2 {
        sizes.push([mip_w, mip_h]);
        mip_w /= 2;
        mip_h /= 2;
    }
    sizes
}

#[must_use]
pub(crate) fn bloom_mip_name(mip: usize) -> &'static str {
    const NAMES: [&str; MAX_BLOOM_MIPS] =
        ["bloom mip 0", "bloom mip 1", "bloom mip 2", "bloom mip 3", "bloom mip 4", "bloom mip 5"];
    NAMES[mip.min(MAX_BLOOM_MIPS - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bloom_params_and_tone_map_params_are_16_byte_aligned() {
        assert_eq!(size_of::<BloomParams>() % 16, 0);
        assert_eq!(size_of::<LensFlareParams>() % 16, 0);
        assert_eq!(size_of::<ToneMapParams>() % 16, 0);
    }

    #[test]
    fn bloom_mip_sizes_for_1080p_produce_six_halving_levels() {
        let sizes = bloom_mip_sizes(1920, 1080, 6);
        assert_eq!(sizes, vec![[960, 540], [480, 270], [240, 135], [120, 67], [60, 33], [30, 16]]);
    }

    #[test]
    fn bloom_mip_sizes_for_odd_dimensions_never_produce_zero() {
        let sizes = bloom_mip_sizes(1919, 1079, 6);
        assert_eq!(sizes, vec![[959, 539], [479, 269], [239, 134], [119, 67], [59, 33], [29, 16]]);
        assert!(sizes.iter().all(|&[w, h]| w >= 2 && h >= 2));
    }

    #[test]
    fn bloom_mip_sizes_clamp_tiny_surfaces_and_never_produce_zero() {
        assert_eq!(bloom_mip_sizes(4, 4, 6), vec![[2, 2]]);
        assert_eq!(bloom_mip_sizes(3, 3, 6), Vec::<[u32; 2]>::new());
        assert_eq!(bloom_mip_sizes(1, 1, 6), Vec::<[u32; 2]>::new());
        assert_eq!(bloom_mip_sizes(0, 0, 6), Vec::<[u32; 2]>::new());
    }

    #[test]
    fn bloom_mip_sizes_respect_requested_count_clamped_to_max() {
        assert_eq!(bloom_mip_sizes(1920, 1080, 0).len(), 1);
        assert_eq!(bloom_mip_sizes(1920, 1080, 4).len(), 4);
        assert_eq!(bloom_mip_sizes(1920, 1080, 12).len(), MAX_BLOOM_MIPS);
    }
}
