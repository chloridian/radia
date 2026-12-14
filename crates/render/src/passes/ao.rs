use std::{array, mem};

use bytemuck::{Pod, Zeroable};
use glam::{Quat, Vec3, camera::rh::proj::directx};
use thiserror::Error;

use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    frame::SurfaceSize,
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    passes::taa::{DEFAULT_DISOCCLUSION_THRESHOLD, camera_jumped, ping_pong_bytes},
    pipelines::Layouts,
    settings::AoSettings,
};

pub(crate) const AO_WORKGROUP_SIZE: u32 = 8;
pub(crate) const AO_PYRAMID_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;
pub(crate) const AO_TRACE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub(crate) const AO_HISTORY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

const AO_TARGETS_NAME: &str = "ao targets";
const AO_HISTORY_NAME: &str = "ao history";
const AO_FALLBACK_NAME: &str = "ao fallback";
const AO_PYRAMID_MIPS: u32 = 4;
const NOISE_INDEX_PERIOD: u32 = 64;
const FALLBACK_BYTES: u64 = 4;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct AoUniforms {
    pub(crate) full_size: [u32; 2],
    pub(crate) target_size: [u32; 2],
    pub(crate) inv_target_size: [f32; 2],
    pub(crate) tan_half_fov: [f32; 2],
    pub(crate) radius: f32,
    pub(crate) power: f32,
    pub(crate) near: f32,
    pub(crate) rays: u32,
    pub(crate) max_mip: u32,
    pub(crate) frame_index: u32,
    pub(crate) half_res: u32,
    pub(crate) _pad: u32,
    pub(crate) view_rows: [[f32; 4]; 3],
}

impl AoUniforms {
    #[must_use]
    pub(crate) fn new(
        camera: &Camera,
        width: u32,
        height: u32,
        frame_index: u32,
        settings: &AoSettings,
    ) -> Self {
        let (target_w, target_h) = ao_target_size(width, height, settings.half_res);
        let aspect = width.max(1) as f32 / height.max(1) as f32;
        let proj = directx::perspective_infinite_reverse(camera.fov_y, aspect, Camera::NEAR);
        let tan_half_fov_y = (1.0 / proj.y_axis.y).max(1e-5);
        let tan_half_fov_x = (1.0 / proj.x_axis.x).max(1e-5);
        Self {
            full_size: [width, height],
            target_size: [target_w, target_h],
            inv_target_size: [1.0 / target_w.max(1) as f32, 1.0 / target_h.max(1) as f32],
            tan_half_fov: [tan_half_fov_x, tan_half_fov_y],
            radius: settings.radius,
            power: settings.power,
            near: Camera::NEAR,
            rays: settings.rays.clamp(8, 32),
            max_mip: ao_mip_count(target_w, target_h).saturating_sub(1),
            frame_index: frame_index % NOISE_INDEX_PERIOD,
            half_res: u32::from(settings.half_res),
            _pad: 0,
            view_rows: ao_view_rows(camera.rotation),
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Pod, Zeroable)]
pub(crate) struct AoUpsampleParams {
    pub(crate) full_size: [u32; 2],
    pub(crate) trace_size: [u32; 2],
    pub(crate) near: f32,
    pub(crate) temporal_alpha: f32,
    pub(crate) disocclusion_threshold: f32,
    pub(crate) reset: u32,
    pub(crate) half_res: u32,
    pub(crate) _pad: [u32; 3],
}

impl AoUpsampleParams {
    #[must_use]
    pub(crate) fn new(width: u32, height: u32, reset: bool, settings: &AoSettings) -> Self {
        let (trace_w, trace_h) = ao_target_size(width, height, settings.half_res);
        Self {
            full_size: [width, height],
            trace_size: [trace_w, trace_h],
            near: Camera::NEAR,
            temporal_alpha: settings.temporal_alpha,
            disocclusion_threshold: DEFAULT_DISOCCLUSION_THRESHOLD,
            reset: u32::from(reset),
            half_res: u32::from(settings.half_res),
            _pad: [0; 3],
        }
    }
}

pub(crate) struct AoResetState<'a> {
    pub(crate) history_recreated: bool,
    pub(crate) history_needs_reset: bool,
    pub(crate) prev_active: bool,
    pub(crate) prev_camera: Option<&'a Camera>,
    pub(crate) camera: &'a Camera,
}

#[derive(Debug, Error)]
pub(crate) enum AoError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {label} failed: {error}")]
    Create { label: &'static str, error: String },
}

pub(crate) struct AoTargets {
    _pyramid: wgpu::Texture,
    pyramid_mip0_view: wgpu::TextureView,
    pyramid_full_view: wgpu::TextureView,
    downsample_groups: Vec<(wgpu::BindGroup, u32, u32)>,
    _trace: wgpu::Texture,
    trace_view: wgpu::TextureView,
    width: u32,
    height: u32,
    half_res: bool,
    target_width: u32,
    target_height: u32,
    reservation: Reservation,
}

impl AoTargets {
    #[must_use]
    pub(crate) fn create_pack_group(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        uniforms: &wgpu::Buffer,
        depth: &wgpu::TextureView,
        depth_normals: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ao pack mip0"),
            layout: &layouts.ao_pack_mip0,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(depth_normals),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&self.pyramid_mip0_view),
                },
            ],
        })
    }

    #[must_use]
    pub(crate) fn create_trace_group(
        &self,
        device: &wgpu::Device,
        layouts: &Layouts,
        uniforms: &wgpu::Buffer,
        stbn_vec2: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ao trace"),
            layout: &layouts.ao_trace,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.pyramid_full_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(stbn_vec2),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&self.trace_view),
                },
            ],
        })
    }

    #[must_use]
    pub(crate) fn downsample_groups(&self) -> &[(wgpu::BindGroup, u32, u32)] {
        &self.downsample_groups
    }

    #[must_use]
    pub(crate) fn trace_view(&self) -> &wgpu::TextureView {
        &self.trace_view
    }

    #[must_use]
    pub(crate) fn target_size(&self) -> (u32, u32) {
        (self.target_width, self.target_height)
    }
}

pub(crate) struct AoResources {
    _fallback: wgpu::Texture,
    fallback_view: wgpu::TextureView,
    fallback_reservation: Option<Reservation>,
    targets: Option<AoTargets>,
}

impl AoResources {
    pub(crate) fn new(gpu: &Gpu, memory: &mut GpuMemory) -> Self {
        let size = wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 };
        let fallback = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ao fallback"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: AO_HISTORY_FORMAT,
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
            &[128u8, 128, 128, 255],
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(FALLBACK_BYTES as u32),
                rows_per_image: None,
            },
            size,
        );
        let fallback_view = fallback.create_view(&wgpu::TextureViewDescriptor::default());
        let fallback_reservation =
            memory.reserve(AO_FALLBACK_NAME, MemoryCategory::RenderTargets, FALLBACK_BYTES).ok();
        Self { _fallback: fallback, fallback_view, fallback_reservation, targets: None }
    }

    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        layouts: &Layouts,
        size: SurfaceSize,
        half_res: bool,
    ) -> Result<bool, AoError> {
        let (width, height) = (size.width.get(), size.height.get());
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
            && targets.half_res == half_res
        {
            return Ok(false);
        }
        let (target_width, target_height) = ao_target_size(width, height, half_res);
        let mips = ao_mip_count(target_width, target_height);
        let bytes = ao_targets_bytes(width, height, half_res);
        let reservation = memory.reserve(AO_TARGETS_NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
        let pyramid = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ao depth normal pyramid"),
            size: wgpu::Extent3d {
                width: target_width,
                height: target_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: AO_PYRAMID_FORMAT,
            usage,
            view_formats: &[],
        });
        let trace = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("ao trace"),
            size: wgpu::Extent3d {
                width: target_width,
                height: target_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: AO_TRACE_FORMAT,
            usage,
            view_formats: &[],
        });
        let pyramid_full_view = pyramid.create_view(&wgpu::TextureViewDescriptor::default());
        let mip_views: Vec<wgpu::TextureView> = (0..mips)
            .map(|level| {
                pyramid.create_view(&wgpu::TextureViewDescriptor {
                    label: Some("ao depth normal mip"),
                    format: Some(AO_PYRAMID_FORMAT),
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_mip_level: level,
                    mip_level_count: Some(1),
                    base_array_layer: 0,
                    array_layer_count: Some(1),
                    ..wgpu::TextureViewDescriptor::default()
                })
            })
            .collect();
        let mut downsample_groups = Vec::with_capacity(mips.saturating_sub(1) as usize);
        for level in 1..mips {
            let (mip_w, mip_h) = ao_mip_size(target_width, target_height, level);
            let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ao pyramid downsample"),
                layout: &layouts.ao_pack_downsample,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(
                            &mip_views[(level - 1) as usize],
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(&mip_views[level as usize]),
                    },
                ],
            });
            downsample_groups.push((group, mip_w, mip_h));
        }
        let pyramid_mip0_view = mip_views.into_iter().next().unwrap_or_else(|| {
            pyramid.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: 0,
                mip_level_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        });
        let trace_view = trace.create_view(&wgpu::TextureViewDescriptor::default());

        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(AoError::Create { label: AO_TARGETS_NAME, error: error.to_string() });
        }

        let next = AoTargets {
            _pyramid: pyramid,
            pyramid_mip0_view,
            pyramid_full_view,
            downsample_groups,
            _trace: trace,
            trace_view,
            width,
            height,
            half_res,
            target_width,
            target_height,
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
    pub(crate) fn targets(&self) -> Option<&AoTargets> {
        self.targets.as_ref()
    }

    #[must_use]
    pub(crate) fn fallback_view(&self) -> &wgpu::TextureView {
        &self.fallback_view
    }
}

struct AoHistoryTargets {
    _textures: [wgpu::Texture; 2],
    views: [wgpu::TextureView; 2],
    width: u32,
    height: u32,
    reservation: Reservation,
}

pub(crate) struct AoHistory {
    targets: Option<AoHistoryTargets>,
    write_index: usize,
    needs_reset: bool,
}

impl AoHistory {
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
    ) -> Result<bool, AoError> {
        if let Some(targets) = &self.targets
            && targets.width == width
            && targets.height == height
        {
            return Ok(false);
        }
        let bytes = ping_pong_bytes(width, height, AO_HISTORY_FORMAT);
        let reservation = memory.reserve(AO_HISTORY_NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::STORAGE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let make = |label: &str| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: AO_HISTORY_FORMAT,
                usage,
                view_formats: &[],
            })
        };
        let textures = [make("ao history 0"), make("ao history 1")];
        let views: [wgpu::TextureView; 2] = array::from_fn(|index| {
            textures[index].create_view(&wgpu::TextureViewDescriptor::default())
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(AoError::Create { label: AO_HISTORY_NAME, error: error.to_string() });
        }
        let next = AoHistoryTargets { _textures: textures, views, width, height, reservation };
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
        Some((targets.views.get(self.read_index())?, targets.views.get(self.write_index())?))
    }
}

pub(crate) struct AoUpsampleViews<'a> {
    pub(crate) depth: &'a wgpu::TextureView,
    pub(crate) depth_normals: &'a wgpu::TextureView,
    pub(crate) velocity: &'a wgpu::TextureView,
    pub(crate) prev_depth: &'a wgpu::TextureView,
    pub(crate) trace: &'a wgpu::TextureView,
    pub(crate) prev_history: &'a wgpu::TextureView,
    pub(crate) linear_sampler: &'a wgpu::Sampler,
    pub(crate) curr_history: &'a wgpu::TextureView,
    pub(crate) curr_depth: &'a wgpu::TextureView,
}

impl AoUpsampleViews<'_> {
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
            label: Some("ao upsample"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                texture(1, self.depth),
                texture(2, self.depth_normals),
                texture(3, self.velocity),
                texture(4, self.prev_depth),
                texture(5, self.trace),
                texture(6, self.prev_history),
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::Sampler(self.linear_sampler),
                },
                texture(8, self.curr_history),
                texture(9, self.curr_depth),
            ],
        })
    }
}

#[must_use]
pub(crate) fn should_reset_ao_history(state: &AoResetState<'_>) -> bool {
    state.history_recreated
        || state.history_needs_reset
        || !state.prev_active
        || state.prev_camera.is_none_or(|prev| camera_jumped(prev, state.camera))
}

#[must_use]
pub(crate) fn ao_view_rows(rotation: Quat) -> [[f32; 4]; 3] {
    let right = rotation * Vec3::X;
    let up = rotation * Vec3::Y;
    let forward = rotation * Vec3::NEG_Z;
    [right.extend(0.0).to_array(), up.extend(0.0).to_array(), forward.extend(0.0).to_array()]
}

#[must_use]
pub(crate) fn ao_target_size(width: u32, height: u32, half_res: bool) -> (u32, u32) {
    if half_res {
        (width.div_ceil(2).max(1), height.div_ceil(2).max(1))
    } else {
        (width.max(1), height.max(1))
    }
}

#[must_use]
pub(crate) fn ao_mip_count(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height).max(1);
    (u32::BITS - max_dim.leading_zeros()).min(AO_PYRAMID_MIPS)
}

#[must_use]
pub(crate) fn ao_mip_size(width: u32, height: u32, level: u32) -> (u32, u32) {
    ((width >> level).max(1), (height >> level).max(1))
}

#[must_use]
pub(crate) fn ao_targets_bytes(width: u32, height: u32, half_res: bool) -> u64 {
    let (target_w, target_h) = ao_target_size(width, height, half_res);
    let pyramid_texel = u64::from(AO_PYRAMID_FORMAT.block_copy_size(None).unwrap_or(4));
    let trace_texel = u64::from(AO_TRACE_FORMAT.block_copy_size(None).unwrap_or(4));
    let mips = ao_mip_count(target_w, target_h);
    let mut pyramid_bytes = 0u64;
    for level in 0..mips {
        let (mip_w, mip_h) = ao_mip_size(target_w, target_h, level);
        pyramid_bytes =
            pyramid_bytes.saturating_add(u64::from(mip_w) * u64::from(mip_h) * pyramid_texel);
    }
    let trace_bytes = u64::from(target_w) * u64::from(target_h) * trace_texel;
    pyramid_bytes.saturating_add(trace_bytes)
}

#[cfg(test)]
#[path = "ao_tests.rs"]
mod tests;
