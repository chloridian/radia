use std::{array, mem};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use thiserror::Error;

use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    pipelines::SHADOW_MASK,
};

pub(crate) const SHADOW_TAA_WORKGROUP_SIZE: u32 = 8;
pub(crate) const DEFAULT_SHADOW_BLEND_ALPHA: f32 = 0.12;
pub(crate) const DEFAULT_DISOCCLUSION_THRESHOLD: f32 = 0.02;

const HALTON_COUNT: usize = 16;
const SUBTEXEL_JITTER_SCALE: f32 = 0.7;
const HISTORY_NAME: &str = "shadow taa history";
const CAMERA_JUMP_DISTANCE_SQ: f32 = 4.0;
const CAMERA_JUMP_ROTATION_DOT: f32 = 0.95;
const HALTON_CENTERED: [[f32; 2]; HALTON_COUNT] = [
    [0.0, 1.0 / 3.0 - 0.5],
    [1.0 / 4.0 - 0.5, 2.0 / 3.0 - 0.5],
    [3.0 / 4.0 - 0.5, 1.0 / 9.0 - 0.5],
    [1.0 / 8.0 - 0.5, 4.0 / 9.0 - 0.5],
    [5.0 / 8.0 - 0.5, 7.0 / 9.0 - 0.5],
    [3.0 / 8.0 - 0.5, 2.0 / 9.0 - 0.5],
    [7.0 / 8.0 - 0.5, 5.0 / 9.0 - 0.5],
    [1.0 / 16.0 - 0.5, 8.0 / 9.0 - 0.5],
    [9.0 / 16.0 - 0.5, 1.0 / 27.0 - 0.5],
    [5.0 / 16.0 - 0.5, 10.0 / 27.0 - 0.5],
    [13.0 / 16.0 - 0.5, 19.0 / 27.0 - 0.5],
    [3.0 / 16.0 - 0.5, 4.0 / 27.0 - 0.5],
    [11.0 / 16.0 - 0.5, 13.0 / 27.0 - 0.5],
    [7.0 / 16.0 - 0.5, 22.0 / 27.0 - 0.5],
    [15.0 / 16.0 - 0.5, 7.0 / 27.0 - 0.5],
    [1.0 / 32.0 - 0.5, 16.0 / 27.0 - 0.5],
];

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowMaskParams {
    pub(crate) inv_view_projection: [[f32; 4]; 4],
    pub(crate) camera_position: [f32; 3],
    pub(crate) width: u32,
    pub(crate) jitter_texels: [f32; 2],
    pub(crate) height: u32,
    pub(crate) _pad: u32,
}

impl ShadowMaskParams {
    #[must_use]
    pub(crate) fn new(
        inv_view_projection: Mat4,
        camera_position: Vec3,
        width: u32,
        height: u32,
        jitter_texels: [f32; 2],
    ) -> Self {
        Self {
            inv_view_projection: inv_view_projection.to_cols_array_2d(),
            camera_position: camera_position.to_array(),
            width,
            jitter_texels,
            height,
            _pad: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowTaaParams {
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

impl ShadowTaaParams {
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
            blend_alpha: DEFAULT_SHADOW_BLEND_ALPHA,
            near: Camera::NEAR,
            disocclusion_threshold: DEFAULT_DISOCCLUSION_THRESHOLD,
            _pad: [0; 2],
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum ShadowTaaHistoryError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {HISTORY_NAME} failed: {0}")]
    Create(String),
}

struct HistoryTargets {
    _shadow: [wgpu::Texture; 2],
    shadow_views: [wgpu::TextureView; 2],
    _depth: [wgpu::Texture; 2],
    depth_views: [wgpu::TextureView; 2],
    width: u32,
    height: u32,
    reservation: Reservation,
}

pub(crate) struct ShadowTaaHistory {
    targets: Option<HistoryTargets>,
    write_index: usize,
    needs_reset: bool,
}

impl ShadowTaaHistory {
    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        width: u32,
        height: u32,
    ) -> Result<bool, ShadowTaaHistoryError> {
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let texel = u64::from(SHADOW_MASK.block_copy_size(None).unwrap_or(4));
        let bytes = u64::from(width) * u64::from(height) * texel * 4;
        let reservation = memory.reserve(HISTORY_NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let make = |label| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SHADOW_MASK,
                usage,
                view_formats: &[],
            })
        };
        let shadow = [make("shadow taa history 0"), make("shadow taa history 1")];
        let depth = [make("shadow taa depth 0"), make("shadow taa depth 1")];
        let shadow_views: [wgpu::TextureView; 2] = array::from_fn(|index| {
            shadow[index].create_view(&wgpu::TextureViewDescriptor::default())
        });
        let depth_views: [wgpu::TextureView; 2] = array::from_fn(|index| {
            depth[index].create_view(&wgpu::TextureViewDescriptor::default())
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(ShadowTaaHistoryError::Create(error.to_string()));
        }
        let next = HistoryTargets {
            _shadow: shadow,
            shadow_views,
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
    pub(crate) fn prev_shadow_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.shadow_views[1 - self.write_index])
    }

    #[must_use]
    pub(crate) fn prev_depth_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.depth_views[1 - self.write_index])
    }

    #[must_use]
    pub(crate) fn curr_shadow_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.shadow_views[self.write_index])
    }

    #[must_use]
    pub(crate) fn curr_depth_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.depth_views[self.write_index])
    }
}

impl Default for ShadowTaaHistory {
    fn default() -> Self {
        Self { targets: None, write_index: 0, needs_reset: true }
    }
}

#[must_use]
pub(crate) fn subtexel_jitter(frame_index: u32) -> [f32; 2] {
    let [x, y] = HALTON_CENTERED[(frame_index as usize) % HALTON_COUNT];
    [x * SUBTEXEL_JITTER_SCALE, y * SUBTEXEL_JITTER_SCALE]
}

#[must_use]
pub(crate) fn camera_jumped(prev: &Camera, curr: &Camera) -> bool {
    let moved_sq = (curr.position - prev.position).length_squared();
    let rotation_dot = curr.rotation.dot(prev.rotation).abs();
    moved_sq > CAMERA_JUMP_DISTANCE_SQ || rotation_dot < CAMERA_JUMP_ROTATION_DOT
}

#[cfg(test)]
mod tests {
    use glam::Quat;

    use super::*;

    #[test]
    fn gpu_params_are_16_byte_aligned_with_expected_sizes() {
        assert_eq!(size_of::<ShadowMaskParams>() % 16, 0);
        assert_eq!(size_of::<ShadowMaskParams>(), 96);
        assert_eq!(size_of::<ShadowTaaParams>() % 16, 0);
        assert_eq!(size_of::<ShadowTaaParams>(), 160);
    }

    #[test]
    fn subtexel_jitter_produces_sixteen_distinct_bounded_samples() {
        let samples: Vec<[f32; 2]> = (0..16).map(subtexel_jitter).collect();
        for (index, &[x, y]) in samples.iter().enumerate() {
            assert!(x.is_finite() && y.is_finite(), "sample {index} not finite");
            assert!((-0.35..=0.35).contains(&x), "sample {index} x out of bounds: {x}");
            assert!((-0.35..=0.35).contains(&y), "sample {index} y out of bounds: {y}");
            for (other_index, &other) in samples.iter().enumerate().skip(index + 1) {
                assert_ne!([x, y], other, "samples {index} and {other_index} match");
            }
        }
        assert_eq!(subtexel_jitter(16), samples[0]);
    }

    #[test]
    fn camera_jumped_detects_large_translation_and_rotation() {
        let base = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 1.0 };
        let small_move = Camera { position: Vec3::new(0.5, 0.0, 0.0), ..base };
        let big_move = Camera { position: Vec3::new(2.5, 0.0, 0.0), ..base };
        let big_turn = Camera { rotation: Quat::from_rotation_y(1.0), ..base };
        let flipped_sign = Camera { rotation: -base.rotation, ..base };
        assert!(!camera_jumped(&base, &small_move));
        assert!(!camera_jumped(&base, &flipped_sign));
        assert!(camera_jumped(&base, &big_move));
        assert!(camera_jumped(&base, &big_turn));
    }
}
