use crate::{
    device::{Gpu, TEXTURE_SLOTS},
    memory::{GpuMemory, MemoryCategory, Reservation},
    pipelines::DEPTH,
    shadows::SHADOW_CASCADES,
};

const WHITE_BYTES: u64 = 4;
const SHADOW_DUMMY_BYTES: u64 = (SHADOW_CASCADES * size_of::<f32>()) as u64;
const WHITE_TEXEL: [u8; 4] = [255; 4];
const ANISOTROPY_CLAMP: u16 = 16;

pub(crate) struct TextureDefaults {
    _white: wgpu::Texture,
    white_view: wgpu::TextureView,
    _shadow_dummy: wgpu::Texture,
    shadow_dummy_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    _reservation: Option<Reservation>,
}

impl TextureDefaults {
    pub(crate) fn new(gpu: &Gpu, memory: &mut GpuMemory) -> Self {
        let size = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        let white = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("white texture"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &white,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &WHITE_TEXEL,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(WHITE_BYTES as u32),
                rows_per_image: None,
            },
            size,
        );
        let white_view = white.create_view(&wgpu::TextureViewDescriptor::default());
        let shadow_dummy = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow dummy"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: SHADOW_CASCADES as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let shadow_dummy_view = shadow_dummy.create_view(&wgpu::TextureViewDescriptor {
            label: Some("shadow dummy"),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            array_layer_count: Some(SHADOW_CASCADES as u32),
            ..wgpu::TextureViewDescriptor::default()
        });
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("material"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: ANISOTROPY_CLAMP,
            ..wgpu::SamplerDescriptor::default()
        });
        let reservation = memory
            .reserve("default textures", MemoryCategory::Textures, WHITE_BYTES + SHADOW_DUMMY_BYTES)
            .ok();
        Self {
            _white: white,
            white_view,
            _shadow_dummy: shadow_dummy,
            shadow_dummy_view,
            sampler,
            _reservation: reservation,
        }
    }

    pub(crate) fn white_view(&self) -> &wgpu::TextureView {
        &self.white_view
    }

    pub(crate) fn shadow_dummy_view(&self) -> &wgpu::TextureView {
        &self.shadow_dummy_view
    }

    pub(crate) fn bind_group(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        views: &[(u32, &wgpu::TextureView)],
    ) -> wgpu::BindGroup {
        let mut slots = vec![&self.white_view; TEXTURE_SLOTS as usize];
        for &(slot, view) in views {
            if let Some(entry) = slots.get_mut(slot as usize) {
                *entry = view;
            }
        }
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("textures"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureViewArray(&slots),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }
}
