use std::time::Duration;

use thiserror::Error;
use tracing::debug;

use crate::{
    device::{ErrorScope, Gpu},
    graph::SlotDesc,
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation, Submissions},
};

const UNUSED_FRAMES: u64 = 120;
const WAIT_LIMIT: Duration = Duration::from_secs(1);
const FALLBACK_TEXEL_BYTES: u32 = 8;

#[derive(Debug, Error)]
pub(crate) enum PoolError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating render target {name} failed: {error}")]
    Create { name: &'static str, error: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PooledTextureId(u64);

impl PooledTextureId {
    const FIRST: Self = Self(1);

    const fn next(self) -> Self {
        Self(self.0 + 1)
    }
}

pub(crate) struct PooledView {
    pub(crate) id: PooledTextureId,
    pub(crate) texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
}

struct Pooled {
    id: PooledTextureId,
    slot: SlotDesc,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    reservation: Reservation,
    last_used: u64,
}

pub(crate) struct TexturePool {
    textures: Vec<Pooled>,
    frame: u64,
    next_id: PooledTextureId,
    freed: Vec<PooledTextureId>,
}

impl Default for TexturePool {
    fn default() -> Self {
        Self { textures: Vec::new(), frame: 0, next_id: PooledTextureId::FIRST, freed: Vec::new() }
    }
}

impl TexturePool {
    pub(crate) fn count(&self) -> usize {
        self.textures.len()
    }

    pub(crate) fn acquire(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        submissions: &Submissions,
        slots: &[SlotDesc],
    ) -> Result<Vec<PooledView>, PoolError> {
        self.frame += 1;
        let frame = self.frame;
        let mut views = Vec::with_capacity(slots.len());
        for slot in slots {
            let found = self
                .textures
                .iter()
                .position(|pooled| pooled.slot == *slot && pooled.last_used != frame);
            let index = match found {
                Some(index) => index,
                None => {
                    let created = self.create_slot(gpu, memory, submissions, *slot)?;
                    self.textures.push(created);
                    self.textures.len() - 1
                }
            };
            let pooled = &mut self.textures[index];
            pooled.last_used = frame;
            views.push(PooledView {
                id: pooled.id,
                texture: pooled.texture.clone(),
                view: pooled.view.clone(),
            });
        }
        self.free_unused(memory, submissions.last_submitted(), |pooled| {
            let size = (pooled.slot.desc.width, pooled.slot.desc.height, pooled.slot.desc.layers);
            frame - pooled.last_used >= UNUSED_FRAMES
                || !slots
                    .iter()
                    .any(|slot| (slot.desc.width, slot.desc.height, slot.desc.layers) == size)
        });
        Ok(views)
    }

    pub(crate) fn drain_freed(&mut self) -> impl Iterator<Item = PooledTextureId> + '_ {
        self.freed.drain(..)
    }

    fn allocate_id(&mut self) -> PooledTextureId {
        let id = self.next_id;
        self.next_id = id.next();
        id
    }

    fn create_slot(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        submissions: &Submissions,
        slot: SlotDesc,
    ) -> Result<Pooled, PoolError> {
        let id = self.allocate_id();
        match create(&gpu.device, memory, id, slot) {
            Err(PoolError::Memory(_)) => {}
            result => return result,
        }
        self.free_unused(memory, submissions.last_submitted(), |_| true);
        memory.completed(submissions.completed());
        let error = match create(&gpu.device, memory, id, slot) {
            Err(PoolError::Memory(error)) => error,
            result => return result,
        };
        if let Err(poll_error) = gpu
            .device
            .poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(WAIT_LIMIT) })
        {
            debug!(error = %poll_error, "waiting for the GPU to free render targets failed");
        }
        if gpu.lost.is_lost() {
            return Err(error.into());
        }
        memory.completed(submissions.completed());
        create(&gpu.device, memory, id, slot)
    }

    fn free_unused(
        &mut self,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        should_free: impl Fn(&Pooled) -> bool,
    ) {
        let frame = self.frame;
        let mut index = 0;
        while index < self.textures.len() {
            let pooled = &self.textures[index];
            if pooled.last_used != frame && should_free(pooled) {
                let pooled = self.textures.swap_remove(index);
                self.freed.push(pooled.id);
                memory.release_after(pooled.reservation, last_submitted);
            } else {
                index += 1;
            }
        }
    }
}

fn create(
    device: &wgpu::Device,
    memory: &mut GpuMemory,
    id: PooledTextureId,
    slot: SlotDesc,
) -> Result<Pooled, PoolError> {
    let desc = slot.desc;
    let name = "render target";
    let bytes = estimated_bytes(&slot);
    let reservation = memory.reserve(name, MemoryCategory::RenderTargets, bytes)?;
    let mut usage = slot.usage;
    if desc.samples == 1 {
        usage |= wgpu::TextureUsages::COPY_SRC;
    }
    let scope = ErrorScope::push(device);
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(name),
        size: wgpu::Extent3d {
            width: desc.width,
            height: desc.height,
            depth_or_array_layers: desc.layers,
        },
        mip_level_count: desc.mips,
        sample_count: desc.samples,
        dimension: wgpu::TextureDimension::D2,
        format: desc.format,
        usage,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    if let Some(error) = scope.pop() {
        memory.release_unused(reservation);
        return Err(PoolError::Create { name, error: error.to_string() });
    }
    Ok(Pooled { id, slot, texture, view, reservation, last_used: 0 })
}

fn estimated_bytes(slot: &SlotDesc) -> u64 {
    let desc = slot.desc;
    let texel = u64::from(desc.format.block_copy_size(None).unwrap_or(FALLBACK_TEXEL_BYTES));
    let base = u64::from(desc.width)
        .saturating_mul(u64::from(desc.height))
        .saturating_mul(texel)
        .saturating_mul(u64::from(desc.samples))
        .saturating_mul(u64::from(desc.layers));
    mip_chain_bytes(base, desc.mips)
}

fn mip_chain_bytes(base: u64, mips: u32) -> u64 {
    if mips > 1 { (base / 3).saturating_mul(4) } else { base }
}
