use bytemuck::{Pod, Zeroable};

use crate::{
    device::Gpu,
    memory::{GpuMemory, MemoryCategory, Reservation},
    settings::ExposureSettings,
};

pub(crate) const HISTOGRAM_BINS: usize = 64;
pub(crate) const HISTOGRAM_WORKGROUP_SIZE: u32 = 16;

const HISTOGRAM_BYTES: u64 = (HISTOGRAM_BINS * size_of::<u32>()) as u64;
const STATE_BYTES: u64 = size_of::<ExposureState>() as u64;
const BUFFER_BYTES: u64 = HISTOGRAM_BYTES + STATE_BYTES * 2;
const DEFAULT_EV100: f32 = 15.0;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ExposureParams {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) metering_mode: u32,
    pub(crate) reset: u32,
    pub(crate) pre_exposure: f32,
    pub(crate) pre_ev100: f32,
    pub(crate) compensation: f32,
    pub(crate) min_ev: f32,
    pub(crate) max_ev: f32,
    pub(crate) low_percent: f32,
    pub(crate) high_percent: f32,
    pub(crate) speed_up: f32,
    pub(crate) speed_down: f32,
    pub(crate) delta_seconds: f32,
    pub(crate) _pad: [u32; 2],
}

impl ExposureParams {
    #[must_use]
    pub(crate) fn from_settings(
        width: u32,
        height: u32,
        settings: &ExposureSettings,
        delta_seconds: f32,
        reset: bool,
    ) -> Self {
        let (min_ev, max_ev) = settings.clamped_ev_bounds();
        let (low_percent, high_percent) = settings.clamped_percentiles();
        Self {
            width,
            height,
            metering_mode: settings.metering.shader_value(),
            reset: u32::from(reset),
            pre_exposure: settings.pre_exposure(),
            pre_ev100: settings.pre_ev100(),
            compensation: settings.compensation,
            min_ev,
            max_ev,
            low_percent,
            high_percent,
            speed_up: settings.speed_up.max(0.0),
            speed_down: settings.speed_down.max(0.0),
            delta_seconds: delta_seconds.max(0.0),
            _pad: [0; 2],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ExposureState {
    pub(crate) exposure_scale: f32,
    pub(crate) current_ev100: f32,
    pub(crate) target_ev100: f32,
    pub(crate) initialized: u32,
}

pub(crate) struct ExposureResources {
    params_buffer: wgpu::Buffer,
    histogram_buffer: wgpu::Buffer,
    state_buffer: wgpu::Buffer,
    unity_state_buffer: wgpu::Buffer,
    adapt_group: wgpu::BindGroup,
    _reservation: Option<Reservation>,
}

impl ExposureResources {
    pub(crate) fn new(
        gpu: &Gpu,
        adapt_layout: &wgpu::BindGroupLayout,
        memory: &mut GpuMemory,
    ) -> Self {
        let params_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("exposure params"),
            size: size_of::<ExposureParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let histogram_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("exposure histogram"),
            size: HISTOGRAM_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let state_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("exposure state"),
            size: STATE_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let unity_state_buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("exposure unity state"),
            size: STATE_BYTES,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let initial_state = ExposureState {
            exposure_scale: 1.0,
            current_ev100: DEFAULT_EV100,
            target_ev100: DEFAULT_EV100,
            initialized: 0,
        };
        let unity_state = ExposureState {
            exposure_scale: 1.0,
            current_ev100: DEFAULT_EV100,
            target_ev100: DEFAULT_EV100,
            initialized: 1,
        };
        gpu.queue.write_buffer(&histogram_buffer, 0, bytemuck::bytes_of(&[0u32; HISTOGRAM_BINS]));
        gpu.queue.write_buffer(&state_buffer, 0, bytemuck::bytes_of(&initial_state));
        gpu.queue.write_buffer(&unity_state_buffer, 0, bytemuck::bytes_of(&unity_state));
        let adapt_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("exposure adapt"),
            layout: adapt_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: params_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: histogram_buffer.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: state_buffer.as_entire_binding() },
            ],
        });
        let reservation =
            memory.reserve("exposure buffers", MemoryCategory::RenderTargets, BUFFER_BYTES).ok();
        Self {
            params_buffer,
            histogram_buffer,
            state_buffer,
            unity_state_buffer,
            adapt_group,
            _reservation: reservation,
        }
    }

    pub(crate) fn write_params(&self, queue: &wgpu::Queue, params: &ExposureParams) {
        queue.write_buffer(&self.params_buffer, 0, bytemuck::bytes_of(params));
    }

    #[must_use]
    pub(crate) fn params_buffer(&self) -> &wgpu::Buffer {
        &self.params_buffer
    }

    #[must_use]
    pub(crate) fn histogram_buffer(&self) -> &wgpu::Buffer {
        &self.histogram_buffer
    }

    #[must_use]
    pub(crate) fn state_buffer(&self, auto_exposure: bool) -> &wgpu::Buffer {
        if auto_exposure { &self.state_buffer } else { &self.unity_state_buffer }
    }

    #[must_use]
    pub(crate) fn adapt_group(&self) -> &wgpu::BindGroup {
        &self.adapt_group
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposure_uniform_and_state_structs_are_16_byte_aligned() {
        assert_eq!(size_of::<ExposureParams>() % 16, 0);
        assert_eq!(size_of::<ExposureState>() % 16, 0);
    }

    #[test]
    fn exposure_params_clamps_inverted_settings_and_negative_dt() {
        let settings = ExposureSettings {
            min_ev: 14.0,
            max_ev: 6.0,
            low_percent: 0.90,
            high_percent: 0.25,
            speed_up: -1.0,
            speed_down: -2.0,
            ..ExposureSettings::default()
        };
        let params = ExposureParams::from_settings(1920, 1080, &settings, -0.5, true);
        assert_eq!(params.min_ev, 14.0);
        assert_eq!(params.max_ev, 14.0);
        assert!((params.low_percent - 0.90).abs() < 1e-6);
        assert!((params.high_percent - 0.95).abs() < 1e-6);
        assert_eq!(params.speed_up, 0.0);
        assert_eq!(params.speed_down, 0.0);
        assert_eq!(params.delta_seconds, 0.0);
        assert_eq!(params.reset, 1);
    }
}
