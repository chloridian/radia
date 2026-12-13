use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use thiserror::Error;

use crate::{
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    pipelines::Layouts,
    settings::{DEFAULT_SUN_ANGULAR_DIAMETER_DEGREES, MAX_CELESTIAL_BODIES, SkyBodies},
};

pub(crate) const TRANSMITTANCE_SIZE: [u32; 2] = [256, 64];
pub(crate) const MULTISCATTER_SIZE: [u32; 2] = [32, 32];
pub(crate) const SKY_VIEW_SIZE: [u32; 2] = [192, 108];
pub(crate) const AERIAL_SIZE: [u32; 3] = [32, 32, 32];
pub(crate) const SKY_WORKGROUP_SIZE: u32 = 8;
pub(crate) const AERIAL_WORKGROUP_SIZE: u32 = 4;
pub(crate) const SOLAR_EXPOSURE_SCALE: f32 = 1.35;
pub(crate) const AERIAL_MAX_DISTANCE_KM: f32 = 32.0;
pub(crate) const DEFAULT_AUREOLE_INTENSITY: f32 = 1.0;
pub(crate) const DEFAULT_AUREOLE_G: f32 = 0.992;
pub(crate) const ATMOSPHERE_LUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

const ATMOSPHERE_NAME: &str = "atmosphere LUTs";
const BOTTOM_RADIUS_KM: f32 = 6360.0;
const TOP_RADIUS_KM: f32 = 6460.0;
const MIN_ALTITUDE_KM: f32 = 0.001;
const MAX_ALTITUDE_KM: f32 = TOP_RADIUS_KM - BOTTOM_RADIUS_KM - 0.001;
const RAYLEIGH_SCATTERING: Vec3 = Vec3::new(5.802e-3, 13.558e-3, 33.1e-3);
const RAYLEIGH_SCALE_HEIGHT_KM: f32 = 8.0;
const MIE_SCATTERING: f32 = 3.996e-3;
const MIE_ABSORPTION: f32 = 4.40e-3;
const MIE_EXTINCTION: f32 = MIE_SCATTERING + MIE_ABSORPTION;
const MIE_SCALE_HEIGHT_KM: f32 = 1.2;
const OZONE_ABSORPTION: Vec3 = Vec3::new(0.650e-3, 1.881e-3, 0.085e-3);
const OZONE_CENTER_KM: f32 = 25.0;
const OZONE_HALF_WIDTH_KM: f32 = 15.0;
const SUN_TRANSMITTANCE_STEPS: usize = 16;
const HORIZON_FADE_HALF_WIDTH: f32 = 0.02;
const SUN_DIR_EPSILON_SQ: f32 = 1e-8;
const IRRADIANCE_EPSILON_SQ: f32 = 1e-4;
const ALTITUDE_EPSILON_KM: f32 = 1e-5;
const VIEW_PROJ_EPSILON: f32 = 1e-6;
const HORIZONTAL_BASIS_EPSILON_SQ: f32 = 1e-8;

pub(crate) const SKY_MODE_PROCEDURAL: u32 = 0;
pub(crate) const SKY_MODE_EQUIRECTANGULAR: u32 = 1;

#[derive(Debug, Clone, Copy)]
pub(crate) struct SkyParams {
    pub(crate) mode: u32,
    pub(crate) intensity: f32,
    pub(crate) rotation_radians: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct GpuCelestialBody {
    pub(crate) direction: [f32; 3],
    pub(crate) angular_radius: f32,
    pub(crate) irradiance: [f32; 3],
    pub(crate) lit: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct AtmosphereUniforms {
    pub(crate) inv_view_projection: [[f32; 4]; 4],
    pub(crate) camera_position: [f32; 3],
    pub(crate) camera_altitude_km: f32,
    pub(crate) sun_direction: [f32; 3],
    pub(crate) sun_angular_radius: f32,
    pub(crate) solar_irradiance: [f32; 3],
    pub(crate) aerial_max_distance_km: f32,
    pub(crate) sky_view_basis_x: [f32; 3],
    pub(crate) sky_mode: u32,
    pub(crate) sky_view_basis_z: [f32; 3],
    pub(crate) hdri_intensity: f32,
    pub(crate) hdri_rotation_radians: f32,
    pub(crate) aureole_intensity: f32,
    pub(crate) aureole_g: f32,
    pub(crate) celestial_body_count: u32,
    pub(crate) celestial_bodies: [GpuCelestialBody; MAX_CELESTIAL_BODIES],
}

impl AtmosphereUniforms {
    #[must_use]
    pub(crate) fn new(
        inv_view_projection: Mat4,
        camera_position: Vec3,
        sun_direction: Vec3,
        solar_irradiance: Vec3,
        sky_bodies: SkyBodies,
        sky: SkyParams,
    ) -> Self {
        let sun_dir = sun_direction.normalize_or(Vec3::Y);
        let clamped_irradiance = solar_irradiance.max(Vec3::ZERO);
        let (basis_x, basis_z) = sky_view_basis(sun_dir);
        let (celestial_bodies, celestial_body_count) =
            pack_celestial_bodies(sky_bodies, sun_dir, clamped_irradiance);
        let sun_angular_radius = sky_bodies.lit_angular_radius_radians();
        Self {
            inv_view_projection: inv_view_projection.to_cols_array_2d(),
            camera_position: camera_position.to_array(),
            camera_altitude_km: camera_altitude_km(camera_position.y),
            sun_direction: sun_dir.to_array(),
            sun_angular_radius,
            solar_irradiance: clamped_irradiance.to_array(),
            aerial_max_distance_km: AERIAL_MAX_DISTANCE_KM,
            sky_view_basis_x: basis_x.to_array(),
            sky_mode: sky.mode,
            sky_view_basis_z: basis_z.to_array(),
            hdri_intensity: sky.intensity,
            hdri_rotation_radians: sky.rotation_radians,
            aureole_intensity: DEFAULT_AUREOLE_INTENSITY,
            aureole_g: DEFAULT_AUREOLE_G,
            celestial_body_count,
            celestial_bodies,
        }
    }
}

fn pack_celestial_bodies(
    sky_bodies: SkyBodies,
    sun_dir: Vec3,
    solar_irradiance: Vec3,
) -> ([GpuCelestialBody; MAX_CELESTIAL_BODIES], u32) {
    let mut packed = [GpuCelestialBody::zeroed(); MAX_CELESTIAL_BODIES];
    match sky_bodies {
        SkyBodies::DefaultSun => {
            packed[0] = GpuCelestialBody {
                direction: sun_dir.to_array(),
                angular_radius: DEFAULT_SUN_ANGULAR_DIAMETER_DEGREES.to_radians() * 0.5,
                irradiance: solar_irradiance.to_array(),
                lit: 1,
            };
            (packed, 1)
        }
        SkyBodies::Scene { bodies, count } => {
            let mut out = 0usize;
            for body in bodies[..count.min(MAX_CELESTIAL_BODIES)].iter().flatten() {
                let direction =
                    if body.lit { sun_dir } else { body.direction.normalize_or(Vec3::Y) };
                let irradiance = if body.lit { solar_irradiance } else { Vec3::ONE };
                packed[out] = GpuCelestialBody {
                    direction: direction.to_array(),
                    angular_radius: body.angular_radius_radians(),
                    irradiance: irradiance.to_array(),
                    lit: u32::from(body.lit),
                };
                out += 1;
            }
            (packed, out as u32)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AtmosphereDirty {
    pub(crate) transmittance: bool,
    pub(crate) sky_view: bool,
    pub(crate) aerial: bool,
}

impl AtmosphereDirty {
    #[must_use]
    pub(crate) fn any(self) -> bool {
        self.transmittance || self.sky_view || self.aerial
    }
}

#[derive(Debug, Error)]
pub(crate) enum AtmosphereError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {ATMOSPHERE_NAME} failed: {0}")]
    Create(String),
}

pub(crate) struct AtmosphereBindGroups {
    pub(crate) transmittance: wgpu::BindGroup,
    pub(crate) multiscatter: wgpu::BindGroup,
    pub(crate) sky_view: wgpu::BindGroup,
    pub(crate) aerial: wgpu::BindGroup,
}

struct AtmosphereTargets {
    _transmittance: wgpu::Texture,
    _multiscatter: wgpu::Texture,
    _sky_view: wgpu::Texture,
    _aerial: wgpu::Texture,
    transmittance_view: wgpu::TextureView,
    _multiscatter_view: wgpu::TextureView,
    sky_view_view: wgpu::TextureView,
    aerial_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    groups: AtmosphereBindGroups,
    sky_pass_group: Option<wgpu::BindGroup>,
    reservation: Reservation,
}

pub(crate) struct AtmosphereResources {
    targets: Option<AtmosphereTargets>,
    static_dirty: bool,
    sky_view_dirty: bool,
    aerial_dirty: bool,
    last_sun_dir: Option<Vec3>,
    last_solar_irradiance: Option<Vec3>,
    last_altitude_km: Option<f32>,
    last_view_projection: Option<Mat4>,
}

impl AtmosphereResources {
    pub(crate) fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        layouts: &Layouts,
        uniforms: &wgpu::Buffer,
    ) -> Result<bool, AtmosphereError> {
        if self.targets.is_some() {
            return Ok(false);
        }
        let texel = u64::from(ATMOSPHERE_LUT_FORMAT.block_copy_size(None).unwrap_or(8));
        let bytes = (u64::from(TRANSMITTANCE_SIZE[0]) * u64::from(TRANSMITTANCE_SIZE[1])
            + u64::from(MULTISCATTER_SIZE[0]) * u64::from(MULTISCATTER_SIZE[1])
            + u64::from(SKY_VIEW_SIZE[0]) * u64::from(SKY_VIEW_SIZE[1])
            + u64::from(AERIAL_SIZE[0]) * u64::from(AERIAL_SIZE[1]) * u64::from(AERIAL_SIZE[2]))
            * texel;
        let reservation = memory.reserve(ATMOSPHERE_NAME, MemoryCategory::RenderTargets, bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING;
        let make_2d = |label, size: [u32; 2]| {
            gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: ATMOSPHERE_LUT_FORMAT,
                usage,
                view_formats: &[],
            })
        };
        let transmittance = make_2d("sky transmittance lut", TRANSMITTANCE_SIZE);
        let multiscatter = make_2d("sky multiscatter lut", MULTISCATTER_SIZE);
        let sky_view = make_2d("sky view lut", SKY_VIEW_SIZE);
        let aerial = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sky aerial perspective lut"),
            size: wgpu::Extent3d {
                width: AERIAL_SIZE[0],
                height: AERIAL_SIZE[1],
                depth_or_array_layers: AERIAL_SIZE[2],
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: ATMOSPHERE_LUT_FORMAT,
            usage,
            view_formats: &[],
        });
        let transmittance_view = transmittance.create_view(&wgpu::TextureViewDescriptor::default());
        let multiscatter_view = multiscatter.create_view(&wgpu::TextureViewDescriptor::default());
        let sky_view_view = sky_view.create_view(&wgpu::TextureViewDescriptor::default());
        let aerial_view = aerial.create_view(&wgpu::TextureViewDescriptor {
            label: Some("sky aerial perspective view"),
            format: Some(ATMOSPHERE_LUT_FORMAT),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..wgpu::TextureViewDescriptor::default()
        });
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atmosphere lut"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let transmittance_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky transmittance"),
            layout: &layouts.sky_transmittance,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&transmittance_view),
            }],
        });
        let multiscatter_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky multiscatter"),
            layout: &layouts.sky_multiscatter,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&transmittance_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&multiscatter_view),
                },
            ],
        });
        let sky_view_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky view"),
            layout: &layouts.sky_view,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&transmittance_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&multiscatter_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&sky_view_view),
                },
            ],
        });
        let aerial_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky aerial perspective"),
            layout: &layouts.sky_aerial,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&transmittance_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&multiscatter_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(&aerial_view),
                },
            ],
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(AtmosphereError::Create(error.to_string()));
        }
        self.targets = Some(AtmosphereTargets {
            _transmittance: transmittance,
            _multiscatter: multiscatter,
            _sky_view: sky_view,
            _aerial: aerial,
            transmittance_view,
            _multiscatter_view: multiscatter_view,
            sky_view_view,
            aerial_view,
            sampler,
            groups: AtmosphereBindGroups {
                transmittance: transmittance_group,
                multiscatter: multiscatter_group,
                sky_view: sky_view_group,
                aerial: aerial_group,
            },
            sky_pass_group: None,
            reservation,
        });
        self.invalidate();
        Ok(true)
    }

    pub(crate) fn update_sky_pass(
        &mut self,
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        uniforms: &wgpu::Buffer,
        equirect_view: &wgpu::TextureView,
        equirect_sampler: &wgpu::Sampler,
        cloud_view: &wgpu::TextureView,
        cloud_sampler: &wgpu::Sampler,
    ) {
        let Some(targets) = &mut self.targets else {
            return;
        };
        targets.sky_pass_group = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky pass"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&targets.sky_view_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&targets.transmittance_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&targets.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(equirect_view),
                },
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::Sampler(equirect_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(cloud_view),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: wgpu::BindingResource::Sampler(cloud_sampler),
                },
            ],
        }));
    }

    pub(crate) fn prepare(
        &mut self,
        sun_dir: Vec3,
        solar_irradiance: Vec3,
        altitude_km: f32,
        view_projection: Mat4,
    ) -> AtmosphereDirty {
        let sun_changed = self
            .last_sun_dir
            .is_none_or(|prev| (sun_dir - prev).length_squared() > SUN_DIR_EPSILON_SQ);
        let irradiance_changed = self
            .last_solar_irradiance
            .is_none_or(|prev| (solar_irradiance - prev).length_squared() > IRRADIANCE_EPSILON_SQ);
        let altitude_changed = self
            .last_altitude_km
            .is_none_or(|prev| (altitude_km - prev).abs() > ALTITUDE_EPSILON_KM);
        let view_proj_changed =
            self.last_view_projection.is_none_or(|prev| !mat4_approx_eq(prev, view_projection));

        let transmittance = self.static_dirty;
        let sky_view = self.sky_view_dirty
            || transmittance
            || sun_changed
            || irradiance_changed
            || altitude_changed;
        let aerial = self.aerial_dirty || sky_view || view_proj_changed;

        self.static_dirty = false;
        self.sky_view_dirty = false;
        self.aerial_dirty = false;
        if sky_view {
            self.last_sun_dir = Some(sun_dir);
            self.last_solar_irradiance = Some(solar_irradiance);
            self.last_altitude_km = Some(altitude_km);
        }
        if aerial {
            self.last_view_projection = Some(view_projection);
        }

        AtmosphereDirty { transmittance, sky_view, aerial }
    }

    pub(crate) fn invalidate(&mut self) {
        self.static_dirty = true;
        self.sky_view_dirty = true;
        self.aerial_dirty = true;
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
        self.invalidate();
        self.last_sun_dir = None;
        self.last_solar_irradiance = None;
        self.last_altitude_km = None;
        self.last_view_projection = None;
    }

    #[must_use]
    pub(crate) fn groups(&self) -> Option<&AtmosphereBindGroups> {
        self.targets.as_ref().map(|targets| &targets.groups)
    }

    #[must_use]
    pub(crate) fn sky_pass_group(&self) -> Option<&wgpu::BindGroup> {
        self.targets.as_ref()?.sky_pass_group.as_ref()
    }

    #[must_use]
    pub(crate) fn sky_view_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.sky_view_view)
    }

    #[must_use]
    pub(crate) fn transmittance_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.transmittance_view)
    }

    #[must_use]
    pub(crate) fn aerial_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.aerial_view)
    }
}

impl Default for AtmosphereResources {
    fn default() -> Self {
        Self {
            targets: None,
            static_dirty: true,
            sky_view_dirty: true,
            aerial_dirty: true,
            last_sun_dir: None,
            last_solar_irradiance: None,
            last_altitude_km: None,
            last_view_projection: None,
        }
    }
}

#[must_use]
pub(crate) fn camera_altitude_km(camera_y_meters: f32) -> f32 {
    if !camera_y_meters.is_finite() {
        return MIN_ALTITUDE_KM;
    }
    (camera_y_meters * 0.001).clamp(MIN_ALTITUDE_KM, MAX_ALTITUDE_KM)
}

#[must_use]
pub(crate) fn sun_transmittance(altitude_km: f32, sun_cos_zenith: f32) -> Vec3 {
    if !altitude_km.is_finite() || !sun_cos_zenith.is_finite() {
        return Vec3::ZERO;
    }
    let alt = altitude_km.clamp(MIN_ALTITUDE_KM, MAX_ALTITUDE_KM);
    let radius = BOTTOM_RADIUS_KM + alt;
    let mu = sun_cos_zenith.clamp(-1.0, 1.0);
    let horizon_cos =
        -((radius * radius - BOTTOM_RADIUS_KM * BOTTOM_RADIUS_KM).max(0.0)).sqrt() / radius;
    let fade_start = horizon_cos - HORIZON_FADE_HALF_WIDTH;
    let fade_end = horizon_cos + HORIZON_FADE_HALF_WIDTH;
    if mu <= fade_start {
        return Vec3::ZERO;
    }
    let horizon_fade = smoothstep(fade_start, fade_end, mu);

    let march_mu = mu.max(horizon_cos);
    let discriminant =
        (radius * radius * (march_mu * march_mu - 1.0) + TOP_RADIUS_KM * TOP_RADIUS_KM).max(0.0);
    let distance = (-radius * march_mu + discriminant.sqrt()).max(0.0);
    if distance <= 0.0 {
        return Vec3::splat(horizon_fade);
    }

    let mut optical_depth = Vec3::ZERO;
    let mut prev_t = 0.0_f32;
    let inv_steps = 1.0 / SUN_TRANSMITTANCE_STEPS as f32;
    for step in 0..SUN_TRANSMITTANCE_STEPS {
        let next_u = (step + 1) as f32 * inv_steps;
        let next_t = next_u * next_u * distance;
        let dt = next_t - prev_t;
        let mid_t = prev_t + dt * 0.5;
        prev_t = next_t;

        let sample_r =
            (radius * radius + mid_t * mid_t + 2.0 * radius * mid_t * march_mu).max(0.0).sqrt();
        let h = (sample_r - BOTTOM_RADIUS_KM).max(0.0);
        let rayleigh = RAYLEIGH_SCATTERING * (-h / RAYLEIGH_SCALE_HEIGHT_KM).exp();
        let mie = Vec3::splat(MIE_EXTINCTION * (-h / MIE_SCALE_HEIGHT_KM).exp());
        let ozone_density = (1.0 - (h - OZONE_CENTER_KM).abs() / OZONE_HALF_WIDTH_KM).max(0.0);
        let ozone = OZONE_ABSORPTION * ozone_density;
        optical_depth += (rayleigh + mie + ozone) * dt;
    }

    Vec3::new((-optical_depth.x).exp(), (-optical_depth.y).exp(), (-optical_depth.z).exp())
        * horizon_fade
}

fn sky_view_basis(sun_dir: Vec3) -> (Vec3, Vec3) {
    let horizontal = Vec3::new(sun_dir.x, 0.0, sun_dir.z);
    let basis_x = if horizontal.length_squared() > HORIZONTAL_BASIS_EPSILON_SQ {
        horizontal.normalize()
    } else {
        Vec3::X
    };
    let basis_z = Vec3::Y.cross(basis_x);
    (basis_x, basis_z)
}

fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mat4_approx_eq(a: Mat4, b: Mat4) -> bool {
    a.to_cols_array()
        .into_iter()
        .zip(b.to_cols_array())
        .all(|(lhs, rhs)| (lhs - rhs).abs() <= VIEW_PROJ_EPSILON)
}

#[cfg(test)]
mod tests {
    use glam::Quat;

    use super::*;
    use crate::{camera::Camera, settings::CelestialBody};

    #[test]
    fn atmosphere_uniforms_is_16_byte_aligned() {
        assert_eq!(size_of::<GpuCelestialBody>() % 16, 0);
        assert_eq!(size_of::<AtmosphereUniforms>() % 16, 0);
        assert_eq!(size_of::<AtmosphereUniforms>(), 288);
    }

    #[test]
    fn pack_celestial_bodies_handles_default_lit_unlit_and_empty_scene() {
        let sun = Vec3::new(0.0, 1.0, 0.0);
        let irradiance = Vec3::splat(100_000.0);

        let (default_packed, default_count) =
            pack_celestial_bodies(SkyBodies::DefaultSun, sun, irradiance);
        assert_eq!(default_count, 1);
        assert_eq!(default_packed[0].lit, 1);

        let empty_scene = SkyBodies::from_scene([]);
        let (_, empty_count) = pack_celestial_bodies(empty_scene, sun, irradiance);
        assert_eq!(empty_count, 0);

        let mixed = SkyBodies::from_scene([
            CelestialBody { direction: Vec3::Z, angular_diameter_degrees: 1.5, lit: true },
            CelestialBody { direction: Vec3::X, angular_diameter_degrees: 3.0, lit: false },
        ]);
        let (mixed_packed, mixed_count) = pack_celestial_bodies(mixed, sun, irradiance);
        assert_eq!(mixed_count, 2);
        assert_eq!(mixed_packed[0].lit, 1);
        assert_eq!(mixed_packed[0].direction, sun.to_array());
        assert_eq!(mixed_packed[1].lit, 0);
        assert_eq!(mixed_packed[1].direction, Vec3::X.to_array());
    }

    #[test]
    fn sun_transmittance_is_bright_at_noon_warm_at_sunset_and_dark_below_horizon() {
        let noon = sun_transmittance(0.001, 1.0);
        assert!(noon.x > 0.85 && noon.y > 0.75 && noon.z > 0.65, "noon: {noon:?}");
        assert!(noon.x <= 1.0 && noon.y <= 1.0 && noon.z <= 1.0, "noon out of range: {noon:?}");

        let sunset = sun_transmittance(0.001, 0.03);
        assert!(sunset.x > 0.1, "sunset red too dark: {sunset:?}");
        assert!(
            sunset.x > sunset.y * 2.0 && sunset.y > sunset.z * 2.0,
            "sunset should shift strongly warm: {sunset:?}"
        );
        assert!(sunset.x < noon.x, "sunset should attenuate below noon: {sunset:?}");

        let below = sun_transmittance(0.001, -0.1);
        assert_eq!(below, Vec3::ZERO, "below horizon must be dark");
    }

    #[test]
    fn dirty_flags_skip_rebuilds_on_steady_frames_and_trigger_on_sun_change() {
        let mut atmosphere = AtmosphereResources::default();
        let sun = Vec3::new(0.4, 0.8, 0.3).normalize();
        let irradiance = Vec3::splat(135_000.0);
        let altitude = 0.002;
        let camera =
            Camera { position: Vec3::new(0.0, 2.0, 5.0), rotation: Quat::IDENTITY, fov_y: 1.0 };
        let vp = camera.view_projection(16.0 / 9.0);

        let first = atmosphere.prepare(sun, irradiance, altitude, vp);
        assert_eq!(first, AtmosphereDirty { transmittance: true, sky_view: true, aerial: true });

        let steady = atmosphere.prepare(sun, irradiance, altitude, vp);
        assert_eq!(
            steady,
            AtmosphereDirty { transmittance: false, sky_view: false, aerial: false }
        );
        assert!(!steady.any());

        let rotated = Camera { rotation: Quat::from_rotation_y(0.25), ..camera };
        let camera_only =
            atmosphere.prepare(sun, irradiance, altitude, rotated.view_projection(16.0 / 9.0));
        assert_eq!(
            camera_only,
            AtmosphereDirty { transmittance: false, sky_view: false, aerial: true }
        );

        let lower_sun = Vec3::new(0.8, 0.2, 0.3).normalize();
        let sun_moved = atmosphere.prepare(
            lower_sun,
            irradiance,
            altitude,
            rotated.view_projection(16.0 / 9.0),
        );
        assert_eq!(
            sun_moved,
            AtmosphereDirty { transmittance: false, sky_view: true, aerial: true }
        );
    }

    #[test]
    fn prepare_accumulates_small_sun_steps_until_threshold() {
        let mut atmosphere = AtmosphereResources::default();
        let irradiance = Vec3::splat(135_000.0);
        let altitude = 0.002;
        let camera =
            Camera { position: Vec3::new(0.0, 2.0, 5.0), rotation: Quat::IDENTITY, fov_y: 1.0 };
        let vp = camera.view_projection(16.0 / 9.0);

        let initial_angle = 0.2_f32;
        let sun_at = |angle: f32| Vec3::new(angle.cos(), angle.sin(), 0.0).normalize();
        let first = atmosphere.prepare(sun_at(initial_angle), irradiance, altitude, vp);
        assert!(first.sky_view);

        let step = 3.6e-5_f32;
        let mut angle = initial_angle;
        let mut triggered_step = None;
        for iteration in 1..=10 {
            angle += step;
            let dirty = atmosphere.prepare(sun_at(angle), irradiance, altitude, vp);
            if dirty.sky_view {
                triggered_step = Some(iteration);
                break;
            }
        }
        assert_eq!(triggered_step, Some(3));
    }
}
