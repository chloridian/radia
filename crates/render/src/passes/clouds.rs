use std::array;

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use thiserror::Error;

use crate::{
    camera::Camera,
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    settings::Clouds,
};

pub(crate) const SHAPE_SIZE: u32 = 128;
pub(crate) const DETAIL_SIZE: u32 = 32;
pub(crate) const WEATHER_SIZE: u32 = 256;
pub(crate) const SHADOW_SIZE: u32 = 256;
pub(crate) const SHADOW_EXTENT_KM: f32 = 16.0;
pub(crate) const NOISE_WORKGROUP_3D: u32 = 4;
pub(crate) const NOISE_WORKGROUP_2D: u32 = 8;
pub(crate) const CLOUD_WORKGROUP_SIZE: u32 = 8;
pub(crate) const CLOUD_TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
pub(crate) const CLOUD_SHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
pub(crate) const CLOUD_NOISE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

const CLOUD_NOISE_LABEL: &str = "cloud noise textures";
const CLOUD_TARGETS_LABEL: &str = "cloud targets";
const MIN_SUN_SHADOW_ELEVATION: f32 = 0.02;
const SHADOW_DEPTH_DISTANCE_M: f32 = 20_000.0;
const HALF_ONE_BITS: u16 = 0x3C00;
const CAMERA_JUMP_DISTANCE_SQ: f32 = 25.0;
const CAMERA_JUMP_ROTATION_DOT: f32 = 0.90;
const CLOUD_PARAM_JUMP_EPSILON: f32 = 0.05;
const SUN_JUMP_DOT: f32 = 0.995;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct CloudUniforms {
    pub(crate) inv_view_projection: [[f32; 4]; 4],
    pub(crate) prev_view_projection: [[f32; 4]; 4],
    pub(crate) shadow_view_projection: [[f32; 4]; 4],
    pub(crate) camera_position: [f32; 3],
    pub(crate) camera_altitude_km: f32,
    pub(crate) sun_direction: [f32; 3],
    pub(crate) coverage: f32,
    pub(crate) solar_irradiance: [f32; 3],
    pub(crate) density: f32,
    pub(crate) wind_offset: [f32; 3],
    pub(crate) shadow_strength: f32,
    pub(crate) trace_size: [u32; 2],
    pub(crate) history_size: [u32; 2],
    pub(crate) full_size: [u32; 2],
    pub(crate) frame_index: u32,
    pub(crate) reset_history: u32,
    pub(crate) enabled: u32,
    pub(crate) shadow_extent_km: f32,
    pub(crate) _pad: [u32; 2],
}

#[derive(Debug, Error)]
pub(crate) enum CloudError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {label} failed: {error}")]
    Create { label: &'static str, error: String },
}

pub(crate) struct CloudNoise {
    _shape: wgpu::Texture,
    pub(crate) shape_view: wgpu::TextureView,
    _detail: wgpu::Texture,
    pub(crate) detail_view: wgpu::TextureView,
    _weather: wgpu::Texture,
    pub(crate) weather_view: wgpu::TextureView,
    _fallback_shadow: wgpu::Texture,
    pub(crate) fallback_shadow_view: wgpu::TextureView,
    _fallback_cloud: wgpu::Texture,
    pub(crate) fallback_cloud_view: wgpu::TextureView,
    pub(crate) repeat_sampler: wgpu::Sampler,
    pub(crate) clamp_sampler: wgpu::Sampler,
    reservation: Reservation,
}

pub(crate) struct CloudTargets {
    pub(crate) full_width: u32,
    pub(crate) full_height: u32,
    pub(crate) half_size: [u32; 2],
    pub(crate) trace_size: [u32; 2],
    _history: [wgpu::Texture; 2],
    pub(crate) history_views: [wgpu::TextureView; 2],
    _trace: wgpu::Texture,
    pub(crate) trace_view: wgpu::TextureView,
    _shadow: wgpu::Texture,
    pub(crate) shadow_view: wgpu::TextureView,
    reservation: Reservation,
}

#[derive(Default)]
pub(crate) struct CloudResources {
    noise: Option<CloudNoise>,
    targets: Option<CloudTargets>,
    pub(crate) noise_dirty: bool,
    pub(crate) history_needs_reset: bool,
}

impl CloudResources {
    pub(crate) fn ensure_noise(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
    ) -> Result<bool, CloudError> {
        if self.noise.is_some() {
            return Ok(false);
        }
        let reservation =
            memory.reserve(CLOUD_NOISE_LABEL, MemoryCategory::Textures, noise_bytes())?;
        let scope = ErrorScope::push(&gpu.device);
        let noise_usage =
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
        let shape = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cloud shape noise"),
            size: wgpu::Extent3d {
                width: SHAPE_SIZE,
                height: SHAPE_SIZE,
                depth_or_array_layers: SHAPE_SIZE,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: CLOUD_NOISE_FORMAT,
            usage: noise_usage,
            view_formats: &[],
        });
        let detail = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cloud detail noise"),
            size: wgpu::Extent3d {
                width: DETAIL_SIZE,
                height: DETAIL_SIZE,
                depth_or_array_layers: DETAIL_SIZE,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: CLOUD_NOISE_FORMAT,
            usage: noise_usage,
            view_formats: &[],
        });
        let weather = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cloud weather noise"),
            size: wgpu::Extent3d {
                width: WEATHER_SIZE,
                height: WEATHER_SIZE,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: CLOUD_NOISE_FORMAT,
            usage: noise_usage,
            view_formats: &[],
        });
        let fallback_usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let fallback_shadow = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cloud fallback shadow"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: CLOUD_SHADOW_FORMAT,
            usage: fallback_usage,
            view_formats: &[],
        });
        let fallback_cloud = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cloud fallback"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: CLOUD_TARGET_FORMAT,
            usage: fallback_usage,
            view_formats: &[],
        });
        let shadow_pixel: [u8; 4] = [255, 255, 255, 255];
        gpu.queue.write_texture(
            fallback_shadow.as_image_copy(),
            &shadow_pixel,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let clear_cloud: [u16; 4] = [0, 0, 0, HALF_ONE_BITS];
        gpu.queue.write_texture(
            fallback_cloud.as_image_copy(),
            bytemuck::bytes_of(&clear_cloud),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(8),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let shape_view = shape.create_view(&wgpu::TextureViewDescriptor {
            label: Some("cloud shape noise view"),
            format: Some(CLOUD_NOISE_FORMAT),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..wgpu::TextureViewDescriptor::default()
        });
        let detail_view = detail.create_view(&wgpu::TextureViewDescriptor {
            label: Some("cloud detail noise view"),
            format: Some(CLOUD_NOISE_FORMAT),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..wgpu::TextureViewDescriptor::default()
        });
        let weather_view = weather.create_view(&wgpu::TextureViewDescriptor::default());
        let fallback_shadow_view =
            fallback_shadow.create_view(&wgpu::TextureViewDescriptor::default());
        let fallback_cloud_view =
            fallback_cloud.create_view(&wgpu::TextureViewDescriptor::default());
        let repeat_sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("cloud repeat"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let clamp_sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("cloud clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(CloudError::Create { label: CLOUD_NOISE_LABEL, error: error.to_string() });
        }
        self.noise = Some(CloudNoise {
            _shape: shape,
            shape_view,
            _detail: detail,
            detail_view,
            _weather: weather,
            weather_view,
            _fallback_shadow: fallback_shadow,
            fallback_shadow_view,
            _fallback_cloud: fallback_cloud,
            fallback_cloud_view,
            repeat_sampler,
            clamp_sampler,
            reservation,
        });
        self.noise_dirty = true;
        Ok(true)
    }

    pub(crate) fn ensure_targets(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
        width: u32,
        height: u32,
    ) -> Result<bool, CloudError> {
        if let Some(targets) = &self.targets
            && targets.full_width == width
            && targets.full_height == height
        {
            return Ok(false);
        }
        let half_size = half_resolution(width, height);
        let trace_size = half_resolution(half_size[0], half_size[1]);
        let reservation = memory.reserve(
            CLOUD_TARGETS_LABEL,
            MemoryCategory::RenderTargets,
            targets_bytes(half_size, trace_size),
        )?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
        let make_2d = |label: &str, size: [u32; 2], format: wgpu::TextureFormat| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let history = [
            make_2d("cloud history 0", half_size, CLOUD_TARGET_FORMAT),
            make_2d("cloud history 1", half_size, CLOUD_TARGET_FORMAT),
        ];
        let history_views: [wgpu::TextureView; 2] = array::from_fn(|index| {
            history[index].create_view(&wgpu::TextureViewDescriptor::default())
        });
        let trace = make_2d("cloud trace", trace_size, CLOUD_TARGET_FORMAT);
        let trace_view = trace.create_view(&wgpu::TextureViewDescriptor::default());
        let shadow = make_2d("cloud shadow", [SHADOW_SIZE, SHADOW_SIZE], CLOUD_SHADOW_FORMAT);
        let shadow_view = shadow.create_view(&wgpu::TextureViewDescriptor::default());
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(CloudError::Create {
                label: CLOUD_TARGETS_LABEL,
                error: error.to_string(),
            });
        }
        let next = CloudTargets {
            full_width: width,
            full_height: height,
            half_size,
            trace_size,
            _history: history,
            history_views,
            _trace: trace,
            trace_view,
            _shadow: shadow,
            shadow_view,
            reservation,
        };
        if let Some(old) = self.targets.replace(next) {
            memory.release_after(old.reservation, last_submitted);
        }
        self.history_needs_reset = true;
        Ok(true)
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
        if let Some(old) = self.noise.take() {
            memory.release_after(old.reservation, after);
        }
        self.noise_dirty = true;
        self.history_needs_reset = true;
    }

    #[must_use]
    pub(crate) fn noise(&self) -> Option<&CloudNoise> {
        self.noise.as_ref()
    }

    #[must_use]
    pub(crate) fn targets(&self) -> Option<&CloudTargets> {
        self.targets.as_ref()
    }
}

#[must_use]
pub(crate) fn half_resolution(width: u32, height: u32) -> [u32; 2] {
    [width.div_ceil(2).max(1), height.div_ceil(2).max(1)]
}

#[must_use]
pub(crate) fn noise_bytes() -> u64 {
    let shape = u64::from(SHAPE_SIZE).pow(3) * 4;
    let detail = u64::from(DETAIL_SIZE).pow(3) * 4;
    let weather = u64::from(WEATHER_SIZE).pow(2) * 4;
    let fallbacks = 4 + 8;
    shape + detail + weather + fallbacks
}

#[must_use]
pub(crate) fn targets_bytes(half_size: [u32; 2], trace_size: [u32; 2]) -> u64 {
    let history = u64::from(half_size[0]) * u64::from(half_size[1]) * 8 * 2;
    let trace = u64::from(trace_size[0]) * u64::from(trace_size[1]) * 8;
    let shadow = u64::from(SHADOW_SIZE) * u64::from(SHADOW_SIZE) * 4;
    history + trace + shadow
}

#[must_use]
pub(crate) fn should_reset_cloud_history(
    history_needs_reset: bool,
    prev_active: bool,
    prev_camera: Option<&Camera>,
    camera: &Camera,
    prev_clouds: Option<Clouds>,
    clouds: Clouds,
    prev_sun: Option<Vec3>,
    sun: Vec3,
) -> bool {
    if history_needs_reset || !prev_active {
        return true;
    }
    let Some(prev_cam) = prev_camera else {
        return true;
    };
    if (camera.position - prev_cam.position).length_squared() > CAMERA_JUMP_DISTANCE_SQ {
        return true;
    }
    if camera.rotation.dot(prev_cam.rotation).abs() < CAMERA_JUMP_ROTATION_DOT {
        return true;
    }
    if let Some(prev) = prev_clouds
        && ((clouds.coverage - prev.coverage).abs() > CLOUD_PARAM_JUMP_EPSILON
            || (clouds.density - prev.density).abs() > CLOUD_PARAM_JUMP_EPSILON)
    {
        return true;
    }
    if let Some(prev) = prev_sun
        && prev.normalize_or(Vec3::Y).dot(sun.normalize_or(Vec3::Y)) < SUN_JUMP_DOT
    {
        return true;
    }
    false
}

#[must_use]
pub(crate) fn shadow_view_projection(
    camera_position: Vec3,
    sun_direction: Vec3,
    extent_km: f32,
    resolution: u32,
) -> Mat4 {
    let to_sun = sun_direction.normalize_or_zero();
    if to_sun.length_squared() < 0.5 || to_sun.y <= MIN_SUN_SHADOW_ELEVATION || resolution == 0 {
        return Mat4::IDENTITY;
    }
    let extent_m = (extent_km * 1000.0).max(1.0);
    let half_extent = extent_m * 0.5;
    let up_hint = if to_sun.y.abs() > 0.99 { Vec3::Z } else { Vec3::Y };
    let right = up_hint.cross(to_sun).normalize();
    let up = to_sun.cross(right).normalize();
    let texel_size = extent_m / resolution as f32;
    let snapped_x = (camera_position.dot(right) / texel_size).floor() * texel_size;
    let snapped_y = (camera_position.dot(up) / texel_size).floor() * texel_size;
    let center_z = camera_position.dot(to_sun);
    let inv_half = 1.0 / half_extent;
    let inv_depth = 1.0 / (SHADOW_DEPTH_DISTANCE_M * 2.0);
    Mat4::from_rows(
        Vec4::new(
            right.x * inv_half,
            right.y * inv_half,
            right.z * inv_half,
            -snapped_x * inv_half,
        ),
        Vec4::new(up.x * inv_half, up.y * inv_half, up.z * inv_half, -snapped_y * inv_half),
        Vec4::new(
            -to_sun.x * inv_depth,
            -to_sun.y * inv_depth,
            -to_sun.z * inv_depth,
            0.5 + center_z * inv_depth,
        ),
        Vec4::new(0.0, 0.0, 0.0, 1.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_uniforms_size_is_16_byte_aligned() {
        assert_eq!(size_of::<CloudUniforms>() % 16, 0);
        assert_eq!(size_of::<CloudUniforms>(), 304);
    }

    #[test]
    fn noise_budget_is_about_8_4_mib() {
        assert_eq!(noise_bytes(), 8_781_836);
    }

    #[test]
    fn shadow_view_projection_returns_identity_below_horizon() {
        let low = shadow_view_projection(Vec3::ZERO, Vec3::new(1.0, 0.01, 0.0), 16.0, 256);
        assert_eq!(low, Mat4::IDENTITY);
        let below = shadow_view_projection(Vec3::ZERO, Vec3::new(0.0, -0.5, 1.0), 16.0, 256);
        assert_eq!(below, Mat4::IDENTITY);
    }

    #[test]
    fn shadow_view_projection_snaps_to_texels() {
        let sun = Vec3::new(0.3, 0.8, 0.5).normalize();
        let texel_m = (SHADOW_EXTENT_KM * 1000.0) / SHADOW_SIZE as f32;
        let base = Vec3::new(12.0, 2.0, -7.0);
        let first = shadow_view_projection(base, sun, SHADOW_EXTENT_KM, SHADOW_SIZE);

        let up_hint = Vec3::Y;
        let right = up_hint.cross(sun).normalize();
        let up = sun.cross(right).normalize();
        let world_point = Vec3::new(100.0, 0.0, -40.0);

        let small_shift = base + right * (texel_m * 0.25) + up * (texel_m * 0.25);
        let second = shadow_view_projection(small_shift, sun, SHADOW_EXTENT_KM, SHADOW_SIZE);
        let clip_a = first * Vec4::from((world_point, 1.0));
        let clip_b = second * Vec4::from((world_point, 1.0));
        let delta_texels_x = (clip_b.x - clip_a.x) * 0.5 * SHADOW_SIZE as f32;
        let delta_texels_y = (clip_b.y - clip_a.y) * 0.5 * SHADOW_SIZE as f32;
        assert!(
            (delta_texels_x - delta_texels_x.round()).abs() < 1e-4,
            "non-integer x shift: {delta_texels_x}"
        );
        assert!(
            (delta_texels_y - delta_texels_y.round()).abs() < 1e-4,
            "non-integer y shift: {delta_texels_y}"
        );

        let big_shift = base + right * (texel_m * 3.7) - up * (texel_m * 2.3);
        let third = shadow_view_projection(big_shift, sun, SHADOW_EXTENT_KM, SHADOW_SIZE);
        let clip_c = third * Vec4::from((world_point, 1.0));
        let big_dx = (clip_c.x - clip_a.x) * 0.5 * SHADOW_SIZE as f32;
        let big_dy = (clip_c.y - clip_a.y) * 0.5 * SHADOW_SIZE as f32;
        assert!((big_dx - big_dx.round()).abs() < 1e-4, "non-integer big x shift: {big_dx}");
        assert!((big_dy - big_dy.round()).abs() < 1e-4, "non-integer big y shift: {big_dy}");
    }

    #[test]
    fn shadow_view_projection_projects_sun_aligned_points_to_same_uv() {
        let sun = Vec3::new(-0.4, 0.75, 0.5).normalize();
        let vp = shadow_view_projection(Vec3::new(5.0, 2.0, -3.0), sun, SHADOW_EXTENT_KM, 256);
        let ground = Vec3::new(10.0, 0.0, -20.0);
        let cloud_point = ground + sun * 2500.0;
        let clip_ground = vp * Vec4::from((ground, 1.0));
        let clip_cloud = vp * Vec4::from((cloud_point, 1.0));
        assert!((clip_ground.x - clip_cloud.x).abs() < 1e-4);
        assert!((clip_ground.y - clip_cloud.y).abs() < 1e-4);
    }
}
