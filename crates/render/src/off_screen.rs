use thiserror::Error;

use crate::{
    device::{ErrorScope, Gpu},
    frame::SurfaceSize,
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
};

const NAME: &str = "off-screen image";

#[derive(Debug, Error)]
pub(crate) enum OffScreenError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating the {NAME} failed: {0}")]
    Create(String),
}

#[derive(Default)]
pub(crate) struct OffScreen {
    image: Option<(wgpu::Texture, Reservation)>,
}

impl OffScreen {
    pub(crate) fn texture(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        size: SurfaceSize,
        format: wgpu::TextureFormat,
    ) -> Result<wgpu::Texture, OffScreenError> {
        if let Some((texture, _)) = &self.image
            && texture.width() == size.width.get()
            && texture.height() == size.height.get()
            && texture.format() == format
        {
            return Ok(texture.clone());
        }
        let texel = u64::from(format.block_copy_size(None).unwrap_or(4));
        let bytes = u64::from(size.width.get()) * u64::from(size.height.get()) * texel;
        let reservation = memory.reserve(NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(NAME),
            size: wgpu::Extent3d {
                width: size.width.get(),
                height: size.height.get(),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(OffScreenError::Create(error.to_string()));
        }
        if let Some((_, old)) = self.image.replace((texture.clone(), reservation)) {
            memory.release_after(old, last_submitted);
        }
        Ok(texture)
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, last_submitted: GpuSerial) {
        if let Some((_, reservation)) = self.image.take() {
            memory.release_after(reservation, last_submitted);
        }
    }
}
