use std::{array, mem};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use thiserror::Error;

use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
};

pub(crate) const TAA_WORKGROUP_SIZE: u32 = 8;
pub(crate) const TAA_HISTORY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg8Unorm;
pub(crate) const LINEAR_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;
pub(crate) const HDR_TAA_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(crate) const DEFAULT_DISOCCLUSION_THRESHOLD: f32 = 0.02;

const CAMERA_JUMP_DISTANCE_SQ: f32 = 4.0;
const CAMERA_JUMP_ROTATION_DOT: f32 = 0.95;
const HISTORY_CLAMP_VARIANCE: u32 = 0;
const HISTORY_CLAMP_MIN_MAX: u32 = 1;
const HALTON_PERIOD: u32 = 16;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum HistoryClamp {
    Variance { gamma: f32 },
    MinMax,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TemporalBlend {
    pub(crate) alpha: f32,
    pub(crate) clamp: HistoryClamp,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct TaaParams {
    pub(crate) inv_unjittered_view_projection: [[f32; 4]; 4],
    pub(crate) prev_unjittered_view_projection: [[f32; 4]; 4],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) reset: u32,
    pub(crate) _pad: u32,
}

impl TaaParams {
    #[must_use]
    pub(crate) fn new(
        inv_unjittered_view_projection: Mat4,
        prev_unjittered_view_projection: Mat4,
        width: u32,
        height: u32,
        reset: bool,
    ) -> Self {
        Self {
            inv_unjittered_view_projection: inv_unjittered_view_projection.to_cols_array_2d(),
            prev_unjittered_view_projection: prev_unjittered_view_projection.to_cols_array_2d(),
            width,
            height,
            reset: u32::from(reset),
            _pad: 0,
        }
    }
}

pub(crate) struct TaaViews<'a> {
    pub(crate) current_color: &'a wgpu::TextureView,
    pub(crate) depth: &'a wgpu::TextureView,
    pub(crate) velocity: &'a wgpu::TextureView,
    pub(crate) prev_history: &'a wgpu::TextureView,
    pub(crate) linear_sampler: &'a wgpu::Sampler,
    pub(crate) curr_history: &'a wgpu::TextureView,
    pub(crate) exposure_state: &'a wgpu::Buffer,
}

impl TaaViews<'_> {
    #[must_use]
    pub(crate) fn create_bind_group(
        &self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        uniforms: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let texture = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hdr taa"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                texture(1, self.current_color),
                texture(2, self.depth),
                texture(3, self.velocity),
                texture(4, self.prev_history),
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(self.linear_sampler),
                },
                texture(6, self.curr_history),
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: self.exposure_state.as_entire_binding(),
                },
            ],
        })
    }
}

pub(crate) struct TaaHistory {
    targets: Option<PingPongTargets>,
    write_index: usize,
    needs_reset: bool,
}

impl TaaHistory {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self { targets: None, write_index: 0, needs_reset: true }
    }

    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        width: u32,
        height: u32,
    ) -> Result<bool, ScalarTaaHistoryError> {
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let next =
            PingPongTargets::new(gpu, memory, "hdr taa history", HDR_TAA_FORMAT, width, height)?;
        if let Some(old) = self.targets.replace(next) {
            memory.release_after(old.reservation, last_submitted);
        }
        self.write_index = 0;
        self.needs_reset = true;
        Ok(true)
    }

    pub(crate) fn invalidate(&mut self) {
        self.needs_reset = true;
    }

    pub(crate) fn take_reset(&mut self) -> bool {
        mem::take(&mut self.needs_reset)
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) -> bool {
        let released = self.targets.take().is_some_and(|old| {
            memory.release_after(old.reservation, after);
            true
        });
        self.write_index = 0;
        self.needs_reset = true;
        released
    }

    pub(crate) fn advance(&mut self) {
        self.write_index = 1 - self.write_index;
    }

    #[must_use]
    pub(crate) fn read_index(&self) -> usize {
        1 - self.write_index
    }

    #[must_use]
    pub(crate) fn write_index(&self) -> usize {
        self.write_index
    }

    #[must_use]
    pub(crate) fn views(&self) -> Option<(&wgpu::TextureView, &wgpu::TextureView)> {
        let targets = self.targets.as_ref()?;
        Some((targets.views.get(self.read_index())?, targets.views.get(self.write_index)?))
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct ScalarTaaParams {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) reset: u32,
    pub(crate) write_depth: u32,
    pub(crate) blend_alpha: f32,
    pub(crate) near: f32,
    pub(crate) disocclusion_threshold: f32,
    pub(crate) variance_gamma: f32,
    pub(crate) history_clamp: u32,
    pub(crate) _pad: [u32; 3],
}

impl ScalarTaaParams {
    #[must_use]
    pub(crate) fn new(
        width: u32,
        height: u32,
        reset: bool,
        write_depth: bool,
        blend: TemporalBlend,
    ) -> Self {
        let (history_clamp, variance_gamma) = match blend.clamp {
            HistoryClamp::Variance { gamma } => (HISTORY_CLAMP_VARIANCE, gamma),
            HistoryClamp::MinMax => (HISTORY_CLAMP_MIN_MAX, 0.0),
        };
        Self {
            width,
            height,
            reset: u32::from(reset),
            write_depth: u32::from(write_depth),
            blend_alpha: blend.alpha,
            near: Camera::NEAR,
            disocclusion_threshold: DEFAULT_DISOCCLUSION_THRESHOLD,
            variance_gamma,
            history_clamp,
            _pad: [0; 3],
        }
    }
}

pub(crate) struct ScalarTaaViews<'a> {
    pub(crate) current: &'a wgpu::TextureView,
    pub(crate) depth: &'a wgpu::TextureView,
    pub(crate) velocity: &'a wgpu::TextureView,
    pub(crate) prev_value: &'a wgpu::TextureView,
    pub(crate) prev_depth: &'a wgpu::TextureView,
    pub(crate) linear_sampler: &'a wgpu::Sampler,
    pub(crate) curr_value: &'a wgpu::TextureView,
    pub(crate) curr_depth: &'a wgpu::TextureView,
}

impl ScalarTaaViews<'_> {
    #[must_use]
    pub(crate) fn create_bind_group(
        &self,
        device: &wgpu::Device,
        label: &str,
        layout: &wgpu::BindGroupLayout,
        uniforms: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        let texture = |binding, view| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::TextureView(view),
        };
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                texture(1, self.current),
                texture(2, self.depth),
                texture(3, self.velocity),
                texture(4, self.prev_value),
                texture(5, self.prev_depth),
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::Sampler(self.linear_sampler),
                },
                texture(7, self.curr_value),
                texture(8, self.curr_depth),
            ],
        })
    }
}

#[derive(Debug, Error)]
pub(crate) enum ScalarTaaHistoryError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {label} failed: {error}")]
    Create { label: &'static str, error: String },
}

struct PingPongTargets {
    _textures: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    width: u32,
    height: u32,
    reservation: Reservation,
}

impl PingPongTargets {
    fn new(
        gpu: &Gpu,
        memory: &mut GpuMemory,
        label: &'static str,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
    ) -> Result<Self, ScalarTaaHistoryError> {
        let bytes = ping_pong_bytes(width, height, format);
        let reservation = memory.reserve(label, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let make = |texture_label: &str| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(texture_label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let textures = [make(&format!("{label} 0")), make(&format!("{label} 1"))];
        let views: [wgpu::TextureView; 2] = array::from_fn(|index| {
            textures[index].create_view(&wgpu::TextureViewDescriptor::default())
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(ScalarTaaHistoryError::Create { label, error: error.to_string() });
        }
        Ok(Self { _textures: textures, views, width, height, reservation })
    }
}

pub(crate) struct LinearDepthHistory {
    targets: Option<PingPongTargets>,
    write_index: usize,
}

impl LinearDepthHistory {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self { targets: None, write_index: 0 }
    }

    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        width: u32,
        height: u32,
    ) -> Result<bool, ScalarTaaHistoryError> {
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let next = PingPongTargets::new(
            gpu,
            memory,
            "shared linear depth history",
            LINEAR_DEPTH_FORMAT,
            width,
            height,
        )?;
        if let Some(old) = self.targets.replace(next) {
            memory.release_after(old.reservation, last_submitted);
        }
        self.write_index = 0;
        Ok(true)
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
        self.write_index = 0;
    }

    pub(crate) fn advance(&mut self) {
        self.write_index = 1 - self.write_index;
    }

    #[must_use]
    pub(crate) fn read_index(&self) -> usize {
        1 - self.write_index
    }

    #[must_use]
    pub(crate) fn write_index(&self) -> usize {
        self.write_index
    }

    #[must_use]
    pub(crate) fn views(&self) -> Option<(&wgpu::TextureView, &wgpu::TextureView)> {
        let targets = self.targets.as_ref()?;
        Some((targets.views.get(self.read_index())?, targets.views.get(self.write_index)?))
    }
}

pub(crate) struct ScalarTaaHistory {
    label: &'static str,
    targets: Option<PingPongTargets>,
    write_index: usize,
    needs_reset: bool,
}

impl ScalarTaaHistory {
    #[must_use]
    pub(crate) fn new(label: &'static str) -> Self {
        Self { label, targets: None, write_index: 0, needs_reset: true }
    }

    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        width: u32,
        height: u32,
    ) -> Result<bool, ScalarTaaHistoryError> {
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let next =
            PingPongTargets::new(gpu, memory, self.label, TAA_HISTORY_FORMAT, width, height)?;
        if let Some(old) = self.targets.replace(next) {
            memory.release_after(old.reservation, last_submitted);
        }
        self.write_index = 0;
        self.needs_reset = true;
        Ok(true)
    }

    pub(crate) fn invalidate(&mut self) {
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
    pub(crate) fn read_index(&self) -> usize {
        1 - self.write_index
    }

    #[must_use]
    pub(crate) fn write_index(&self) -> usize {
        self.write_index
    }

    #[must_use]
    pub(crate) fn views(&self) -> Option<(&wgpu::TextureView, &wgpu::TextureView)> {
        let targets = self.targets.as_ref()?;
        Some((targets.views.get(self.read_index())?, targets.views.get(self.write_index)?))
    }
}

fn halton(mut index: u32, base: u32) -> f32 {
    let mut factor = 1.0_f32;
    let mut result = 0.0_f32;
    let base_f = base as f32;
    while index > 0 {
        factor /= base_f;
        result += factor * (index % base) as f32;
        index /= base;
    }
    result
}

#[must_use]
pub(crate) fn halton_jitter(frame_index: u32, width: u32, height: u32) -> (f32, f32) {
    let sample = (frame_index % HALTON_PERIOD) + 1;
    let jx = halton(sample, 2) - 0.5;
    let jy = halton(sample, 3) - 0.5;
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    (2.0 * jx / w, -2.0 * jy / h)
}

#[must_use]
pub(crate) fn apply_projection_jitter(view_projection: Mat4, jitter_ndc: (f32, f32)) -> Mat4 {
    if jitter_ndc == (0.0, 0.0) {
        return view_projection;
    }
    Mat4::from_translation(Vec3::new(jitter_ndc.0, jitter_ndc.1, 0.0)) * view_projection
}

#[must_use]
pub(crate) fn camera_jumped(prev: &Camera, curr: &Camera) -> bool {
    let moved_sq = (curr.position - prev.position).length_squared();
    let rotation_dot = curr.rotation.dot(prev.rotation).abs();
    moved_sq > CAMERA_JUMP_DISTANCE_SQ || rotation_dot < CAMERA_JUMP_ROTATION_DOT
}

#[must_use]
pub(crate) fn ping_pong_bytes(width: u32, height: u32, format: wgpu::TextureFormat) -> u64 {
    let texel = u64::from(format.block_copy_size(None).unwrap_or(4));
    u64::from(width).saturating_mul(u64::from(height)).saturating_mul(texel).saturating_mul(2)
}

#[cfg(test)]
#[must_use]
pub(crate) fn scalar_taa_history_bytes(width: u32, height: u32) -> u64 {
    ping_pong_bytes(width, height, TAA_HISTORY_FORMAT)
}

#[cfg(test)]
#[must_use]
pub(crate) fn linear_depth_history_bytes(width: u32, height: u32) -> u64 {
    ping_pong_bytes(width, height, LINEAR_DEPTH_FORMAT)
}

#[cfg(test)]
mod tests {
    use glam::{Quat, Vec3};

    use super::*;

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

    #[test]
    fn scalar_taa_params_is_16_byte_aligned_with_expected_defaults() {
        assert_eq!(size_of::<ScalarTaaParams>() % 16, 0);
        assert_eq!(size_of::<ScalarTaaParams>(), 48);

        let cases = [
            (HistoryClamp::Variance { gamma: 1.5 }, HISTORY_CLAMP_VARIANCE, 1.5),
            (HistoryClamp::MinMax, HISTORY_CLAMP_MIN_MAX, 0.0),
        ];
        for (clamp, history_clamp, variance_gamma) in cases {
            let blend = TemporalBlend { alpha: 0.12, clamp };
            let reset_params = ScalarTaaParams::new(1920, 1080, true, true, blend);
            assert_eq!(reset_params.width, 1920);
            assert_eq!(reset_params.height, 1080);
            assert_eq!(reset_params.reset, 1);
            assert_eq!(reset_params.write_depth, 1);
            assert_eq!(reset_params.blend_alpha, 0.12);
            assert_eq!(reset_params.history_clamp, history_clamp);
            assert_eq!(reset_params.variance_gamma, variance_gamma);
            assert_eq!(reset_params.near, Camera::NEAR);
            assert_eq!(reset_params.disocclusion_threshold, DEFAULT_DISOCCLUSION_THRESHOLD);

            let steady_params = ScalarTaaParams::new(1920, 1080, false, false, blend);
            assert_eq!(steady_params.reset, 0);
            assert_eq!(steady_params.write_depth, 0);
        }
    }

    #[test]
    fn scalar_taa_history_ping_pongs_and_tracks_reset_flag() {
        let mut history = ScalarTaaHistory::new("test taa history");
        assert_eq!(history.write_index(), 0);
        assert_eq!(history.read_index(), 1);
        assert!(history.take_reset());
        assert!(!history.take_reset());
        history.advance();
        assert_eq!(history.write_index(), 1);
        assert_eq!(history.read_index(), 0);
        history.advance();
        assert_eq!(history.write_index(), 0);
        assert_eq!(history.read_index(), 1);
        history.invalidate();
        assert!(history.take_reset());

        assert_eq!(scalar_taa_history_bytes(1920, 1080), 1920 * 1080 * 2 * 2);
        assert_eq!(linear_depth_history_bytes(1920, 1080), 1920 * 1080 * 2 * 2);
    }

    #[test]
    fn halton_jitter_stays_within_half_pixel_and_repeats_at_period_16() {
        let width = 1920;
        let height = 1080;
        let half_ndc_x = 1.0 / width as f32;
        let half_ndc_y = 1.0 / height as f32;
        for frame in 0..HALTON_PERIOD {
            let (ox, oy) = halton_jitter(frame, width, height);
            assert!(ox.abs() <= half_ndc_x, "frame {frame}: ox {ox} exceeded {half_ndc_x}");
            assert!(oy.abs() <= half_ndc_y, "frame {frame}: oy {oy} exceeded {half_ndc_y}");
            assert_eq!(halton_jitter(frame + HALTON_PERIOD, width, height), (ox, oy));
        }
        assert_ne!(halton_jitter(0, width, height), halton_jitter(1, width, height));
    }
}
