use std::{array, mem};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, camera::rh::proj::directx};
use thiserror::Error;

use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    pipelines::SCENE_COLOR,
};

pub(crate) const TAA_WORKGROUP_SIZE: u32 = 8;
pub(crate) const DEFAULT_BLEND_FACTOR: f32 = 0.08;
const HALTON_COUNT: usize = 16;
const HISTORY_NAME: &str = "taa history";
const CAMERA_JUMP_DISTANCE_SQ: f32 = 4.0;
const CAMERA_JUMP_ROTATION_DOT: f32 = 0.95;
const HALTON_SAMPLES: [[f32; 2]; HALTON_COUNT] = [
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
pub(crate) struct TaaParams {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) reset: u32,
    pub(crate) blend_factor: f32,
}

impl TaaParams {
    pub(crate) fn new(width: u32, height: u32, reset: bool) -> Self {
        Self { width, height, reset: u32::from(reset), blend_factor: DEFAULT_BLEND_FACTOR }
    }
}

#[derive(Debug, Error)]
pub(crate) enum TaaHistoryError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {HISTORY_NAME} failed: {0}")]
    Create(String),
}

struct HistoryTargets {
    _textures: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    tone_map_groups: [wgpu::BindGroup; 2],
    width: u32,
    height: u32,
    reservation: Reservation,
}

pub(crate) struct TaaHistory {
    targets: Option<HistoryTargets>,
    write_index: usize,
    needs_reset: bool,
}

impl TaaHistory {
    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        tone_map_layout: &wgpu::BindGroupLayout,
        width: u32,
        height: u32,
    ) -> Result<bool, TaaHistoryError> {
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let texel = u64::from(SCENE_COLOR.block_copy_size(None).unwrap_or(8));
        let bytes = u64::from(width) * u64::from(height) * texel * 2;
        let reservation = memory.reserve(HISTORY_NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST;
        let textures: [wgpu::Texture; 2] = array::from_fn(|index| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(if index == 0 { "taa history 0" } else { "taa history 1" }),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SCENE_COLOR,
                usage,
                view_formats: &[],
            })
        });
        let views: [wgpu::TextureView; 2] = array::from_fn(|index| {
            textures[index].create_view(&wgpu::TextureViewDescriptor::default())
        });
        let tone_map_groups: [wgpu::BindGroup; 2] = array::from_fn(|index| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("taa tone map"),
                layout: tone_map_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&views[index]),
                }],
            })
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(TaaHistoryError::Create(error.to_string()));
        }
        let next = HistoryTargets {
            _textures: textures,
            views,
            tone_map_groups,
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

    pub(crate) fn swap(&mut self) {
        self.write_index = 1 - self.write_index;
    }

    pub(crate) fn write_index(&self) -> usize {
        self.write_index
    }

    pub(crate) fn read_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.views[1 - self.write_index])
    }

    pub(crate) fn write_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.views[self.write_index])
    }

    pub(crate) fn write_tone_map_group(&self) -> Option<&wgpu::BindGroup> {
        self.targets.as_ref().map(|targets| &targets.tone_map_groups[self.write_index])
    }
}

impl Default for TaaHistory {
    fn default() -> Self {
        Self { targets: None, write_index: 0, needs_reset: true }
    }
}

pub(crate) fn halton_jitter(frame_index: u64) -> [f32; 2] {
    HALTON_SAMPLES[(frame_index as usize) % HALTON_COUNT]
}

pub(crate) fn jittered_projection(
    aspect: f32,
    fov_y: f32,
    jitter_px: [f32; 2],
    width: u32,
    height: u32,
) -> Mat4 {
    let mut projection = directx::perspective_infinite_reverse(fov_y, aspect, Camera::NEAR);
    if width > 0 && height > 0 {
        let jitter_ndc_x = 2.0 * jitter_px[0] / width as f32;
        let jitter_ndc_y = -2.0 * jitter_px[1] / height as f32;
        // Right-handed clip.w = -view.z, so subtracting from the Z column shifts NDC by +jitter_ndc.
        projection.z_axis.x -= jitter_ndc_x;
        projection.z_axis.y -= jitter_ndc_y;
    }
    projection
}

pub(crate) fn camera_jumped(previous: Option<&Camera>, current: &Camera) -> bool {
    let Some(previous) = previous else {
        return true;
    };
    let moved_sq = (current.position - previous.position).length_squared();
    let rotation_dot = current.rotation.dot(previous.rotation).abs();
    moved_sq > CAMERA_JUMP_DISTANCE_SQ || rotation_dot < CAMERA_JUMP_ROTATION_DOT
}

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec3, Vec4};

    use super::*;

    #[test]
    fn halton_jitter_produces_sixteen_distinct_in_bounds_offsets() {
        let samples: Vec<[f32; 2]> = (0..16).map(halton_jitter).collect();
        for (index, &[x, y]) in samples.iter().enumerate() {
            assert!(x.is_finite() && y.is_finite(), "sample {index} not finite");
            assert!((-0.5..=0.5).contains(&x), "sample {index} x out of bounds: {x}");
            assert!((-0.5..=0.5).contains(&y), "sample {index} y out of bounds: {y}");
            for (other_index, &other) in samples.iter().enumerate().skip(index + 1) {
                assert_ne!([x, y], other, "samples {index} and {other_index} match");
            }
        }
        assert_eq!(halton_jitter(16), samples[0]);
    }

    #[test]
    fn jittered_projection_matches_unjittered_at_zero_and_shifts_ndc() {
        let width = 1920;
        let height = 1080;
        let aspect = width as f32 / height as f32;
        let fov_y = 60f32.to_radians();
        let unjittered = directx::perspective_infinite_reverse(fov_y, aspect, Camera::NEAR);
        assert_eq!(jittered_projection(aspect, fov_y, [0.0, 0.0], width, height), unjittered);

        let jitter_px = [0.25, -0.375];
        let jittered = jittered_projection(aspect, fov_y, jitter_px, width, height);
        let point = Vec4::new(1.5, -0.75, -4.0, 1.0);
        let base_clip = unjittered * point;
        let jitter_clip = jittered * point;
        let base_ndc = base_clip.truncate() / base_clip.w;
        let jitter_ndc = jitter_clip.truncate() / jitter_clip.w;
        let expected_dx = 2.0 * jitter_px[0] / width as f32;
        let expected_dy = -2.0 * jitter_px[1] / height as f32;
        assert!(((jitter_ndc.x - base_ndc.x) - expected_dx).abs() < 1e-6);
        assert!(((jitter_ndc.y - base_ndc.y) - expected_dy).abs() < 1e-6);
        assert!((jitter_ndc.z - base_ndc.z).abs() < 1e-6);
    }

    #[test]
    fn taa_params_is_16_byte_aligned() {
        assert_eq!(size_of::<TaaParams>() % 16, 0);
        assert_eq!(size_of::<TaaParams>(), 16);
    }

    #[test]
    fn camera_jumped_detects_large_translation_and_rotation() {
        let base = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: 1.0 };
        let small_move = Camera { position: Vec3::new(0.5, 0.0, 0.0), ..base };
        let big_move = Camera { position: Vec3::new(2.5, 0.0, 0.0), ..base };
        let big_turn = Camera { rotation: Quat::from_rotation_y(1.0), ..base };
        let flipped_sign = Camera { rotation: -base.rotation, ..base };
        assert!(camera_jumped(None, &base));
        assert!(!camera_jumped(Some(&base), &small_move));
        assert!(!camera_jumped(Some(&base), &flipped_sign));
        assert!(camera_jumped(Some(&base), &big_move));
        assert!(camera_jumped(Some(&base), &big_turn));
    }
}
