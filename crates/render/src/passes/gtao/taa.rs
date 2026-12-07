use std::{array, mem};

use bytemuck::{Pod, Zeroable};
use glam::Mat4;
use thiserror::Error;

use super::{GTAO_AO_FORMAT, GTAO_DEPTH_FORMAT};
use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    passes::camera_jumped,
};

pub(crate) const GTAO_TAA_WORKGROUP_SIZE: u32 = 8;
pub(crate) const DEFAULT_GTAO_BLEND_ALPHA: f32 = 0.1;
pub(crate) const DEFAULT_DISOCCLUSION_THRESHOLD: f32 = 0.02;

const HISTORY_NAME: &str = "gtao taa history";

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct GtaoTaaParams {
    pub(crate) inv_view_projection: [[f32; 4]; 4],
    pub(crate) prev_view_projection: [[f32; 4]; 4],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) reset: u32,
    pub(crate) blend_alpha: f32,
    pub(crate) near: f32,
    pub(crate) disocclusion_threshold: f32,
    pub(crate) _pad: [u32; 2],
}

impl GtaoTaaParams {
    #[must_use]
    pub(crate) fn new(
        inv_view_projection: Mat4,
        prev_view_projection: Mat4,
        width: u32,
        height: u32,
        reset: bool,
    ) -> Self {
        Self {
            inv_view_projection: inv_view_projection.to_cols_array_2d(),
            prev_view_projection: prev_view_projection.to_cols_array_2d(),
            width,
            height,
            reset: u32::from(reset),
            blend_alpha: DEFAULT_GTAO_BLEND_ALPHA,
            near: Camera::NEAR,
            disocclusion_threshold: DEFAULT_DISOCCLUSION_THRESHOLD,
            _pad: [0; 2],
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
pub(crate) enum GtaoTaaHistoryError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {HISTORY_NAME} failed: {0}")]
    Create(String),
}

struct HistoryTargets {
    _ao: [wgpu::Texture; 2],
    ao_views: [wgpu::TextureView; 2],
    _depth: [wgpu::Texture; 2],
    depth_views: [wgpu::TextureView; 2],
    width: u32,
    height: u32,
    reservation: Reservation,
}

pub(crate) struct GtaoTaaHistory {
    targets: Option<HistoryTargets>,
    write_index: usize,
    needs_reset: bool,
}

impl GtaoTaaHistory {
    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        width: u32,
        height: u32,
    ) -> Result<bool, GtaoTaaHistoryError> {
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let bytes = gtao_taa_history_bytes(width, height);
        let reservation = memory.reserve(HISTORY_NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let make = |label, format| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let ao = [
            make("gtao taa history 0", GTAO_AO_FORMAT),
            make("gtao taa history 1", GTAO_AO_FORMAT),
        ];
        let depth = [
            make("gtao taa depth 0", GTAO_DEPTH_FORMAT),
            make("gtao taa depth 1", GTAO_DEPTH_FORMAT),
        ];
        let ao_views: [wgpu::TextureView; 2] =
            array::from_fn(|index| ao[index].create_view(&wgpu::TextureViewDescriptor::default()));
        let depth_views: [wgpu::TextureView; 2] = array::from_fn(|index| {
            depth[index].create_view(&wgpu::TextureViewDescriptor::default())
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(GtaoTaaHistoryError::Create(error.to_string()));
        }
        let next = HistoryTargets {
            _ao: ao,
            ao_views,
            _depth: depth,
            depth_views,
            width,
            height,
            reservation,
        };
        if let Some(old) = self.targets.replace(next) {
            memory.release_after(old.reservation, last_submitted);
        }
        self.write_index = 0;
        self.needs_reset = true;
        Ok(true)
    }

    pub(crate) fn mark_reset(&mut self) {
        self.needs_reset = true;
    }

    pub(crate) fn take_reset(&mut self) -> bool {
        mem::take(&mut self.needs_reset)
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
        self.write_index = 0;
        self.needs_reset = true;
    }

    pub(crate) fn advance(&mut self) {
        self.write_index = 1 - self.write_index;
    }

    #[must_use]
    pub(crate) fn write_index(&self) -> usize {
        self.write_index
    }

    #[must_use]
    pub(crate) fn prev_ao_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.ao_views[1 - self.write_index])
    }

    #[must_use]
    pub(crate) fn prev_depth_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.depth_views[1 - self.write_index])
    }

    #[must_use]
    pub(crate) fn curr_ao_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.ao_views[self.write_index])
    }

    #[must_use]
    pub(crate) fn curr_depth_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.depth_views[self.write_index])
    }
}

impl Default for GtaoTaaHistory {
    fn default() -> Self {
        Self { targets: None, write_index: 0, needs_reset: true }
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
pub(crate) fn gtao_taa_history_bytes(width: u32, height: u32) -> u64 {
    let ao_texel = u64::from(GTAO_AO_FORMAT.block_copy_size(None).unwrap_or(4));
    let depth_texel = u64::from(GTAO_DEPTH_FORMAT.block_copy_size(None).unwrap_or(4));
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    pixels.saturating_mul(ao_texel.saturating_add(depth_texel)).saturating_mul(2)
}
