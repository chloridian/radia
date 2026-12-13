use std::{f32::consts::TAU, ops::RangeInclusive};

use cvars::{CVar, Enumeration};
use glam::Vec3;

use crate::frame::SurfaceSize;

pub const RENDER_SIDE: RangeInclusive<u32> = 256..=4096;
pub const RENDER_SCALE: RangeInclusive<f64> = 0.5..=2.0;
pub const EV100: RangeInclusive<f64> = -10.0..=24.0;
pub const EXPOSURE_COMPENSATION: RangeInclusive<f64> = -8.0..=8.0;
pub const EXPOSURE_MIN_EV: RangeInclusive<f64> = -10.0..=20.0;
pub const EXPOSURE_MAX_EV: RangeInclusive<f64> = -10.0..=24.0;
pub const EXPOSURE_LOW_PERCENT: RangeInclusive<f64> = 0.0..=0.95;
pub const EXPOSURE_HIGH_PERCENT: RangeInclusive<f64> = 0.05..=1.0;
pub const EXPOSURE_SPEED: RangeInclusive<f64> = 0.1..=20.0;
pub const SUN_ELEVATION_DEGREES: RangeInclusive<f64> = -90.0..=90.0;
pub const SUN_AZIMUTH_DEGREES: RangeInclusive<f64> = 0.0..=360.0;
pub const DEFAULT_SUN_ANGULAR_DIAMETER_DEGREES: f32 = 0.533;
pub const MAX_CELESTIAL_BODIES: usize = 4;
pub const ILLUMINANCE: RangeInclusive<f64> = 0.0..=200_000.0;
pub const HDRI_INTENSITY: RangeInclusive<f64> = 0.0..=100_000.0;
pub const HDRI_ROTATION_DEGREES: RangeInclusive<f64> = 0.0..=360.0;
pub const TAA_SHARPNESS: RangeInclusive<f64> = 0.0..=1.0;
const SATURATION_EXPOSURE_SCALE: f32 = 1.2;
const AUTO_PRE_EXPOSURE_EV100: f32 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AntiAliasingMode {
    Off,
    #[default]
    Taa,
}

impl Enumeration for AntiAliasingMode {
    const NAMES: &'static [(&'static str, Self)] = &[("off", Self::Off), ("taa", Self::Taa)];
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TaaSettings {
    pub sharpness: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToneMapper {
    #[default]
    AgX,
    PbrNeutral,
}

impl ToneMapper {
    pub(crate) fn shader_value(self) -> u32 {
        match self {
            Self::AgX => 0,
            Self::PbrNeutral => 1,
        }
    }
}

impl Enumeration for ToneMapper {
    const NAMES: &'static [(&'static str, Self)] =
        &[("agx", Self::AgX), ("pbr_neutral", Self::PbrNeutral)];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewMode {
    #[default]
    Lit,
    BaseColor,
    WorldNormal,
    Roughness,
    Metallic,
    Depth,
    Luminance,
    Wireframe,
    ShadowCascades,
    ContactShadows,
    AmbientOcclusion,
}

impl ViewMode {
    pub(crate) fn shader_value(self) -> u32 {
        match self {
            Self::Lit => 0,
            Self::BaseColor => 1,
            Self::WorldNormal => 2,
            Self::Roughness => 3,
            Self::Metallic => 4,
            Self::Depth => 5,
            Self::Luminance => 6,
            Self::Wireframe => 7,
            Self::ShadowCascades => 8,
            Self::ContactShadows => 9,
            Self::AmbientOcclusion => 10,
        }
    }
}

impl Enumeration for ViewMode {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("lit", Self::Lit),
        ("base_color", Self::BaseColor),
        ("world_normal", Self::WorldNormal),
        ("roughness", Self::Roughness),
        ("metallic", Self::Metallic),
        ("depth", Self::Depth),
        ("luminance", Self::Luminance),
        ("wireframe", Self::Wireframe),
        ("shadow_cascades", Self::ShadowCascades),
        ("contact_shadows", Self::ContactShadows),
        ("ao", Self::AmbientOcclusion),
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderSize {
    Window,
    Fixed(SurfaceSize),
}

impl RenderSize {
    #[must_use]
    pub fn resolve(self, scale: f32, window: SurfaceSize) -> SurfaceSize {
        let base = match self {
            Self::Window => window,
            Self::Fixed(size) => size,
        };
        let side = |side: u32| {
            (((side as f32) * scale).round() as u32).clamp(*RENDER_SIDE.start(), *RENDER_SIDE.end())
        };
        SurfaceSize::new(side(base.width.get()), side(base.height.get())).unwrap_or(window)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Sun {
    pub elevation_degrees: f32,
    pub azimuth_degrees: f32,
    pub color: Vec3,
    pub illuminance: f32,
}

impl Sun {
    #[must_use]
    pub fn to_light(&self) -> Vec3 {
        let (elevation, azimuth) =
            (self.elevation_degrees.to_radians(), self.azimuth_degrees.to_radians());
        Vec3::new(elevation.cos() * azimuth.sin(), elevation.sin(), elevation.cos() * azimuth.cos())
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CelestialBody {
    pub direction: Vec3,
    pub angular_diameter_degrees: f32,
    pub lit: bool,
}

impl CelestialBody {
    #[must_use]
    pub fn angular_radius_radians(&self) -> f32 {
        (self.angular_diameter_degrees.to_radians() * 0.5).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SkyBodies {
    #[default]
    DefaultSun,
    Scene {
        bodies: [Option<CelestialBody>; MAX_CELESTIAL_BODIES],
        count: usize,
    },
}

impl SkyBodies {
    #[must_use]
    pub fn from_scene(iter: impl IntoIterator<Item = CelestialBody>) -> Self {
        let mut lit = [None; MAX_CELESTIAL_BODIES];
        let mut lit_count = 0;
        let mut unlit = [None; MAX_CELESTIAL_BODIES];
        let mut unlit_count = 0;
        for body in iter {
            if body.lit {
                if lit_count < MAX_CELESTIAL_BODIES {
                    lit[lit_count] = Some(body);
                    lit_count += 1;
                }
            } else if unlit_count < MAX_CELESTIAL_BODIES {
                unlit[unlit_count] = Some(body);
                unlit_count += 1;
            }
        }
        let mut bodies = [None; MAX_CELESTIAL_BODIES];
        let mut count = 0;
        for body in lit[..lit_count]
            .iter()
            .chain(&unlit[..unlit_count])
            .flatten()
            .take(MAX_CELESTIAL_BODIES)
        {
            bodies[count] = Some(*body);
            count += 1;
        }
        Self::Scene { bodies, count }
    }

    #[must_use]
    pub fn lit_angular_radius_radians(&self) -> f32 {
        let default_radius = DEFAULT_SUN_ANGULAR_DIAMETER_DEGREES.to_radians() * 0.5;
        match self {
            Self::DefaultSun => default_radius,
            Self::Scene { bodies, count } => bodies[..*count]
                .iter()
                .flatten()
                .find(|body| body.lit)
                .map_or(default_radius, CelestialBody::angular_radius_radians),
        }
    }

    #[must_use]
    pub fn has_lit_body(&self) -> bool {
        match self {
            Self::DefaultSun => true,
            Self::Scene { bodies, count } => bodies[..*count].iter().flatten().any(|body| body.lit),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clouds {
    pub coverage: f32,
    pub density: f32,
    pub wind_speed: f32,
    pub shadow_strength: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Environment {
    pub sun: Sun,
    pub celestial_bodies: SkyBodies,
    pub clouds: Option<Clouds>,
    pub hdri_intensity: f32,
    pub hdri_rotation_degrees: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ContactShadowSettings {
    pub enabled: bool,
    pub step_count: u32,
    pub thickness: f32,
    pub contrast: f32,
    pub bilinear_threshold: f32,
    pub opacity: f32,
    pub length: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CascadeSettings {
    pub resolution: u32,
    pub max_cascades: u32,
    pub distance: f32,
    pub split_lambda: f32,
    pub blend_fraction: f32,
    pub fade_fraction: f32,
    pub caster_padding: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShadowFilterSettings {
    pub blocker_samples: u32,
    pub pcf_samples: u32,
    pub penumbra_scale: f32,
    pub max_penumbra: f32,
    pub min_texels: f32,
    pub cone_angle: f32,
    pub blocker_distance_scale: f32,
    pub max_compare_offset: f32,
    pub max_compare_offset_fraction: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShadowBiasSettings {
    pub normal: f32,
    pub normal_slope: f32,
    pub depth: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShadowTemporalSettings {
    pub alpha: f32,
    pub variance_gamma: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ShadowSettings {
    pub enabled: bool,
    pub csm: CascadeSettings,
    pub filter: ShadowFilterSettings,
    pub bias: ShadowBiasSettings,
    pub temporal: ShadowTemporalSettings,
    pub contact: ContactShadowSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AoTemporalSettings {
    pub alpha: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AoSettings {
    pub enabled: bool,
    pub slices: u32,
    pub steps_per_slice: u32,
    pub radius: f32,
    pub falloff_range: f32,
    pub power: f32,
    pub sample_distribution_power: f32,
    pub thin_occluder_compensation: f32,
    pub depth_mip_offset: f32,
    pub denoise_blur_beta: f32,
    pub temporal: AoTemporalSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BloomSettings {
    pub enabled: bool,
    pub intensity: f32,
    pub threshold: f32,
    pub knee: f32,
    pub radius: f32,
    pub mip_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LensFlareSettings {
    pub enabled: bool,
    pub intensity: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExposureMode {
    #[default]
    Auto,
    Manual,
}

impl Enumeration for ExposureMode {
    const NAMES: &'static [(&'static str, Self)] =
        &[("auto", Self::Auto), ("manual", Self::Manual)];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MeteringMode {
    #[default]
    CenterWeighted,
    Average,
}

impl MeteringMode {
    pub(crate) fn shader_value(self) -> u32 {
        match self {
            Self::CenterWeighted => 0,
            Self::Average => 1,
        }
    }
}

impl Enumeration for MeteringMode {
    const NAMES: &'static [(&'static str, Self)] =
        &[("center_weighted", Self::CenterWeighted), ("average", Self::Average)];
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ExposureSettings {
    pub mode: ExposureMode,
    pub metering: MeteringMode,
    pub ev100: f32,
    pub compensation: f32,
    pub min_ev: f32,
    pub max_ev: f32,
    pub low_percent: f32,
    pub high_percent: f32,
    pub speed_up: f32,
    pub speed_down: f32,
}

impl ExposureSettings {
    #[must_use]
    pub fn pre_ev100(&self) -> f32 {
        match self.mode {
            ExposureMode::Auto => AUTO_PRE_EXPOSURE_EV100,
            ExposureMode::Manual => self.ev100,
        }
    }

    #[must_use]
    pub fn pre_exposure(&self) -> f32 {
        1.0 / (SATURATION_EXPOSURE_SCALE * 2f32.powf(self.pre_ev100()))
    }

    #[must_use]
    pub fn clamped_ev_bounds(&self) -> (f32, f32) {
        let min_ev = self.min_ev;
        let max_ev = self.max_ev.max(min_ev);
        (min_ev, max_ev)
    }

    #[must_use]
    pub fn clamped_percentiles(&self) -> (f32, f32) {
        let low = self.low_percent.clamp(0.0, 0.95);
        let high = self.high_percent.clamp((low + 0.05).min(1.0), 1.0);
        (low, high)
    }

    #[must_use]
    pub fn target_ev100(&self, average_ev100: f32) -> f32 {
        let (min_ev, max_ev) = self.clamped_ev_bounds();
        (average_ev100 - self.compensation).clamp(min_ev, max_ev)
    }

    #[must_use]
    pub fn post_exposure_scale(pre_ev100: f32, current_ev100: f32) -> f32 {
        (pre_ev100 - current_ev100).exp2()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RenderSettings {
    pub anti_aliasing: AntiAliasingMode,
    pub taa: TaaSettings,
    pub tone_mapper: ToneMapper,
    pub exposure: ExposureSettings,
    pub view_mode: ViewMode,
    pub shadow: ShadowSettings,
    pub ao: AoSettings,
    pub bloom: BloomSettings,
    pub lens_flare: LensFlareSettings,
    pub render_scale: f32,
}

impl RenderSettings {
    #[must_use]
    pub fn exposure(&self) -> f32 {
        self.exposure.pre_exposure()
    }
}

#[must_use]
pub fn time_of_day_hours_at(unix_secs_utc: f64, scale: f32) -> f32 {
    let hours = (unix_secs_utc * f64::from(scale) / 60.0).rem_euclid(24.0) as f32;
    if hours >= 24.0 { 0.0 } else { hours }
}

#[must_use]
pub fn sun_direction_for_time(hours: f32, tilt_degrees: f32) -> Vec3 {
    let angle = ((hours - 6.0) / 24.0) * TAU;
    let tilt = tilt_degrees.to_radians();
    let (sin_angle, cos_angle) = angle.sin_cos();
    let (sin_tilt, cos_tilt) = tilt.sin_cos();
    Vec3::new(cos_angle, sin_angle * cos_tilt, sin_angle * sin_tilt).normalize()
}

#[must_use]
pub fn sun_angles_for_time(hours: f32, tilt_degrees: f32) -> (f32, f32) {
    let to_light = sun_direction_for_time(hours, tilt_degrees);
    let elevation = to_light.y.clamp(-1.0, 1.0).asin().to_degrees();
    let azimuth = to_light.x.atan2(to_light.z).to_degrees().rem_euclid(360.0);
    (elevation, azimuth)
}

#[must_use]
pub fn render_cvars() -> Vec<CVar<RenderSettings>> {
    vec![
        CVar::enumeration("r.anti_aliasing", "Anti-aliasing mode: off or taa.", |s| {
            &mut s.anti_aliasing
        }),
        CVar::float(
            "r.taa.sharpness",
            "Contrast adaptive sharpening strength applied after TAA.",
            TAA_SHARPNESS,
            |s| &mut s.taa.sharpness,
        ),
        CVar::enumeration("r.post_process.tone_mapper", "Tone mapping curve.", |s| {
            &mut s.tone_mapper
        }),
        CVar::bool("r.post_process.bloom.enabled", "HDR bloom pyramid.", |s| &mut s.bloom.enabled),
        CVar::float(
            "r.post_process.bloom.intensity",
            "Additive HDR bloom strength before tone mapping.",
            0.0..=1.0,
            |s| &mut s.bloom.intensity,
        ),
        CVar::float(
            "r.post_process.bloom.threshold",
            "Exposed luminance threshold above which bloom begins.",
            0.0..=10.0,
            |s| &mut s.bloom.threshold,
        ),
        CVar::float(
            "r.post_process.bloom.knee",
            "Soft transition width around the bloom threshold.",
            0.0..=1.0,
            |s| &mut s.bloom.knee,
        ),
        CVar::float(
            "r.post_process.bloom.radius",
            "Upsample tent filter radius in texels.",
            0.25..=4.0,
            |s| &mut s.bloom.radius,
        ),
        CVar::int(
            "r.post_process.bloom.mip_count",
            "Number of downsample mips in the bloom pyramid.",
            1..=6,
            |s| &mut s.bloom.mip_count,
        ),
        CVar::bool("r.post_process.lens_flare.enabled", "Analytic sun lens flare.", |s| {
            &mut s.lens_flare.enabled
        }),
        CVar::float(
            "r.post_process.lens_flare.intensity",
            "Strength of the analytic sun lens flare.",
            0.0..=1.0,
            |s| &mut s.lens_flare.intensity,
        ),
        CVar::enumeration("r.exposure.mode", "Exposure control mode: auto or manual.", |s| {
            &mut s.exposure.mode
        }),
        CVar::enumeration(
            "r.exposure.metering",
            "Auto exposure metering weight: center_weighted or average.",
            |s| &mut s.exposure.metering,
        ),
        CVar::float(
            "r.exposure.ev100",
            "Manual exposure and pre-exposure reference as EV100.",
            EV100,
            |s| &mut s.exposure.ev100,
        ),
        CVar::float(
            "r.exposure.compensation",
            "Auto exposure bias in EV; positive values brighten the image.",
            EXPOSURE_COMPENSATION,
            |s| &mut s.exposure.compensation,
        ),
        CVar::float(
            "r.exposure.min_ev",
            "Lowest EV100 auto exposure can adapt down to.",
            EXPOSURE_MIN_EV,
            |s| &mut s.exposure.min_ev,
        ),
        CVar::float(
            "r.exposure.max_ev",
            "Highest EV100 auto exposure can adapt up to.",
            EXPOSURE_MAX_EV,
            |s| &mut s.exposure.max_ev,
        ),
        CVar::float(
            "r.exposure.low_percent",
            "Lower histogram percentile excluded from the auto exposure mean.",
            EXPOSURE_LOW_PERCENT,
            |s| &mut s.exposure.low_percent,
        ),
        CVar::float(
            "r.exposure.high_percent",
            "Upper histogram percentile excluded from the auto exposure mean.",
            EXPOSURE_HIGH_PERCENT,
            |s| &mut s.exposure.high_percent,
        ),
        CVar::float(
            "r.exposure.speed_up",
            "Eye adaptation rate in EV per second when adapting from dark to bright.",
            EXPOSURE_SPEED,
            |s| &mut s.exposure.speed_up,
        ),
        CVar::float(
            "r.exposure.speed_down",
            "Eye adaptation rate in EV per second when adapting from bright to dark.",
            EXPOSURE_SPEED,
            |s| &mut s.exposure.speed_down,
        ),
        CVar::enumeration(
            "r.view_mode",
            "What the frame shows: the lit image or one debug view.",
            |s| &mut s.view_mode,
        ),
        CVar::bool("r.shadow.enabled", "Sun shadows.", |s| &mut s.shadow.enabled),
        CVar::bool("r.shadow.contact.enabled", "Screen-space contact shadows.", |s| {
            &mut s.shadow.contact.enabled
        }),
        CVar::int(
            "r.shadow.contact.step_count",
            "Pixels each contact shadow ray marches toward the sun.",
            16..=188,
            |s| &mut s.shadow.contact.step_count,
        ),
        CVar::float(
            "r.shadow.contact.thickness",
            "Depth thickness assumed behind each surface.",
            0.0001..=0.1,
            |s| &mut s.shadow.contact.thickness,
        ),
        CVar::float(
            "r.shadow.contact.contrast",
            "Edge contrast of contact shadows.",
            1.0..=16.0,
            |s| &mut s.shadow.contact.contrast,
        ),
        CVar::float(
            "r.shadow.contact.bilinear_threshold",
            "Depth difference above which contact shadows sample without bilinear filtering.",
            0.0..=1.0,
            |s| &mut s.shadow.contact.bilinear_threshold,
        ),
        CVar::float(
            "r.shadow.contact.opacity",
            "Contact shadow opacity: 0 is none, 1 is full.",
            0.0..=1.0,
            |s| &mut s.shadow.contact.opacity,
        ),
        CVar::float(
            "r.shadow.contact.length",
            "Longest contact shadow in meters; longer shadows come from the shadow maps.",
            0.05..=10.0,
            |s| &mut s.shadow.contact.length,
        ),
        CVar::int(
            "r.shadow.csm.resolution",
            "Cascade shadow map resolution in texels.",
            512..=8192,
            |s| &mut s.shadow.csm.resolution,
        ),
        CVar::int(
            "r.shadow.csm.max_cascades",
            "Maximum number of sun shadow cascades.",
            1..=4,
            |s| &mut s.shadow.csm.max_cascades,
        ),
        CVar::float(
            "r.shadow.csm.distance",
            "Distance in meters that cascade shadows cover.",
            20.0..=1000.0,
            |s| &mut s.shadow.csm.distance,
        ),
        CVar::float(
            "r.shadow.csm.split_lambda",
            "Cascade split distribution: 0 is uniform, 1 is logarithmic.",
            0.0..=1.0,
            |s| &mut s.shadow.csm.split_lambda,
        ),
        CVar::float(
            "r.shadow.csm.blend_fraction",
            "Fraction of each cascade blended into the next.",
            0.0..=0.5,
            |s| &mut s.shadow.csm.blend_fraction,
        ),
        CVar::float(
            "r.shadow.csm.fade_fraction",
            "Fraction of the shadow distance over which cascade shadows fade out.",
            0.0..=0.5,
            |s| &mut s.shadow.csm.fade_fraction,
        ),
        CVar::float(
            "r.shadow.csm.caster_padding",
            "Distance in meters toward the sun beyond each cascade from which casters still cast shadows.",
            0.0..=1000.0,
            |s| &mut s.shadow.csm.caster_padding,
        ),
        CVar::int(
            "r.shadow.filter.blocker_samples",
            "Shadow map samples per pixel in the soft shadow blocker search.",
            4..=64,
            |s| &mut s.shadow.filter.blocker_samples,
        ),
        CVar::int(
            "r.shadow.filter.pcf_samples",
            "Shadow map comparisons per pixel in the soft shadow filter.",
            4..=64,
            |s| &mut s.shadow.filter.pcf_samples,
        ),
        CVar::float(
            "r.shadow.filter.penumbra_scale",
            "Scale applied to the sun angular radius for soft shadow penumbrae.",
            0.1..=10.0,
            |s| &mut s.shadow.filter.penumbra_scale,
        ),
        CVar::float(
            "r.shadow.filter.max_penumbra",
            "Widest soft shadow penumbra in meters.",
            0.0..=4.0,
            |s| &mut s.shadow.filter.max_penumbra,
        ),
        CVar::float(
            "r.shadow.filter.min_texels",
            "Smallest soft shadow filter radius in shadow map texels.",
            0.5..=8.0,
            |s| &mut s.shadow.filter.min_texels,
        ),
        CVar::float(
            "r.shadow.filter.cone_angle",
            "Half angle in degrees of the receiver cone that separates blockers from the receiving surface.",
            1.0..=45.0,
            |s| &mut s.shadow.filter.cone_angle,
        ),
        CVar::float(
            "r.shadow.filter.blocker_distance_scale",
            "Scale on the estimated blocker distance; lower values give tighter penumbrae.",
            0.1..=1.0,
            |s| &mut s.shadow.filter.blocker_distance_scale,
        ),
        CVar::float(
            "r.shadow.filter.max_compare_offset",
            "Largest depth offset in meters that the soft shadow filter applies to a comparison.",
            0.0..=2.0,
            |s| &mut s.shadow.filter.max_compare_offset,
        ),
        CVar::float(
            "r.shadow.filter.max_compare_offset_fraction",
            "Largest comparison depth offset as a fraction of the blocker distance.",
            0.0..=1.0,
            |s| &mut s.shadow.filter.max_compare_offset_fraction,
        ),
        CVar::float(
            "r.shadow.bias.normal",
            "Receiver offset along the surface normal in shadow map texels.",
            0.0..=4.0,
            |s| &mut s.shadow.bias.normal,
        ),
        CVar::float(
            "r.shadow.bias.normal_slope",
            "Extra normal offset in shadow map texels at grazing sun angles.",
            0.0..=8.0,
            |s| &mut s.shadow.bias.normal_slope,
        ),
        CVar::float(
            "r.shadow.bias.depth",
            "Receiver depth offset toward the sun in shadow map texels.",
            0.0..=4.0,
            |s| &mut s.shadow.bias.depth,
        ),
        CVar::float(
            "r.shadow.temporal.alpha",
            "Weight of the current frame in the sun shadow history.",
            0.01..=1.0,
            |s| &mut s.shadow.temporal.alpha,
        ),
        CVar::float(
            "r.shadow.temporal.variance_gamma",
            "Width of the sun shadow history clamp in standard deviations.",
            0.5..=4.0,
            |s| &mut s.shadow.temporal.variance_gamma,
        ),
        CVar::bool("r.ao.enabled", "Ground-truth ambient occlusion.", |s| &mut s.ao.enabled),
        CVar::int(
            "r.ao.slices",
            "Directions per pixel that ambient occlusion searches.",
            1..=16,
            |s| &mut s.ao.slices,
        ),
        CVar::int(
            "r.ao.steps_per_slice",
            "Depth samples along each ambient occlusion direction.",
            1..=8,
            |s| &mut s.ao.steps_per_slice,
        ),
        CVar::float("r.ao.radius", "Ambient occlusion search radius in meters.", 0.05..=5.0, |s| {
            &mut s.ao.radius
        }),
        CVar::float(
            "r.ao.falloff_range",
            "Fraction of the radius over which occlusion fades out.",
            0.05..=1.0,
            |s| &mut s.ao.falloff_range,
        ),
        CVar::float(
            "r.ao.power",
            "Exponent on visibility; higher values darken occlusion.",
            0.5..=5.0,
            |s| &mut s.ao.power,
        ),
        CVar::float(
            "r.ao.sample_distribution_power",
            "Concentration of samples near the pixel; 1 is uniform.",
            1.0..=3.0,
            |s| &mut s.ao.sample_distribution_power,
        ),
        CVar::float(
            "r.ao.thin_occluder_compensation",
            "How much thin occluders are treated as open behind; reduces haloing.",
            0.0..=0.7,
            |s| &mut s.ao.thin_occluder_compensation,
        ),
        CVar::float(
            "r.ao.depth_mip_offset",
            "Bias toward finer depth mips when sampling; higher is sharper and slower.",
            0.0..=30.0,
            |s| &mut s.ao.depth_mip_offset,
        ),
        CVar::float(
            "r.ao.denoise_blur_beta",
            "Strength of the edge-aware ambient occlusion blur.",
            0.0..=4.0,
            |s| &mut s.ao.denoise_blur_beta,
        ),
        CVar::float(
            "r.ao.temporal.alpha",
            "Weight of the current frame in the ambient occlusion history.",
            0.01..=1.0,
            |s| &mut s.ao.temporal.alpha,
        ),
        CVar::float(
            "r.render_scale",
            "Render resolution as a multiple of the output size.",
            RENDER_SCALE,
            |s| &mut s.render_scale,
        ),
    ]
}

#[must_use]
pub fn environment_cvars() -> Vec<CVar<Environment>> {
    vec![
        CVar::float(
            "env.sun.elevation",
            "Sun height above the horizon in degrees.",
            SUN_ELEVATION_DEGREES,
            |s: &mut Environment| &mut s.sun.elevation_degrees,
        )
        .scene(),
        CVar::float(
            "env.sun.azimuth",
            "Sun compass direction in degrees.",
            SUN_AZIMUTH_DEGREES,
            |s: &mut Environment| &mut s.sun.azimuth_degrees,
        )
        .scene(),
        CVar::color("env.sun.color", "Sun color, 0 to 1 per channel.", |s: &mut Environment| {
            &mut s.sun.color
        })
        .scene(),
        CVar::float(
            "env.sun.illuminance",
            "Sun illuminance in lux.",
            ILLUMINANCE,
            |s: &mut Environment| &mut s.sun.illuminance,
        )
        .scene(),
        CVar::float(
            "env.hdri.intensity",
            "Environment map intensity multiplier.",
            HDRI_INTENSITY,
            |s: &mut Environment| &mut s.hdri_intensity,
        )
        .scene(),
        CVar::float(
            "env.hdri.rotation",
            "Environment map rotation in degrees.",
            HDRI_ROTATION_DEGREES,
            |s: &mut Environment| &mut s.hdri_rotation_degrees,
        )
        .scene(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_occlusion_view_mode_maps_to_shader_value() {
        assert_eq!(ViewMode::AmbientOcclusion.shader_value(), 10);
    }

    #[test]
    fn render_size_resolves_scale_and_clamps() {
        let size = |width, height| SurfaceSize::new(width, height).unwrap();
        let cases = [
            (RenderSize::Window, 1.0, size(1920, 1080), size(1920, 1080)),
            (RenderSize::Window, 0.5, size(1920, 1080), size(960, 540)),
            (RenderSize::Window, 2.0, size(1920, 1080), size(3840, 2160)),
            (RenderSize::Window, 2.0, size(2560, 1440), size(4096, 2880)),
            (RenderSize::Fixed(size(1920, 1080)), 0.5, size(800, 600), size(960, 540)),
            (RenderSize::Window, 0.5, size(300, 300), size(256, 256)),
        ];
        for (render_size, scale, window, expected) in cases {
            assert_eq!(render_size.resolve(scale, window), expected, "{render_size:?} {scale}");
        }
    }

    #[test]
    fn sun_angles_point_toward_the_sun() {
        let cases = [(90.0, 0.0, Vec3::Y), (0.0, 0.0, Vec3::Z), (0.0, 90.0, Vec3::X)];
        for (elevation_degrees, azimuth_degrees, expected) in cases {
            let sun =
                Sun { elevation_degrees, azimuth_degrees, color: Vec3::ONE, illuminance: 1.0 };
            let to_light = sun.to_light();
            assert!(
                to_light.abs_diff_eq(expected, 1e-5),
                "{elevation_degrees} {azimuth_degrees}: {to_light}"
            );
        }
    }

    #[test]
    fn time_of_day_hours_at_handles_utc_scale_wrap_and_precision() {
        assert_eq!(time_of_day_hours_at(1_797_169_046.0, 0.0), 0.0);

        let noon = time_of_day_hours_at(12.0 * 60.0, 1.0);
        assert!((noon - 12.0).abs() < 1e-5, "{noon}");

        let wrapped = time_of_day_hours_at(25.0 * 60.0, 1.0);
        assert!((wrapped - 1.0).abs() < 1e-5, "{wrapped}");

        let reverse = time_of_day_hours_at(60.0, -2.0);
        assert!((reverse - 22.0).abs() < 1e-5, "{reverse}");

        let base_unix = 1_797_169_046.0_f64;
        let t0 = time_of_day_hours_at(base_unix, 60.0);
        let t1 = time_of_day_hours_at(base_unix + 0.5, 60.0);
        let delta = (t1 - t0).rem_euclid(24.0);
        assert!((delta - 0.5).abs() < 1e-5, "expected 0.5h delta, got {delta}");
    }

    #[test]
    fn sun_direction_for_time_matches_cardinal_hours_and_tilt() {
        let sunrise = sun_direction_for_time(6.0, 23.4);
        assert!(sunrise.abs_diff_eq(Vec3::X, 1e-5), "{sunrise}");
        let sunset = sun_direction_for_time(18.0, 23.4);
        assert!(sunset.abs_diff_eq(Vec3::NEG_X, 1e-5), "{sunset}");
        let zenith_noon = sun_direction_for_time(12.0, 0.0);
        assert!(zenith_noon.abs_diff_eq(Vec3::Y, 1e-5), "{zenith_noon}");
        let tilted_noon = sun_direction_for_time(12.0, 23.4);
        let (elev, azim) = sun_angles_for_time(12.0, 23.4);
        assert!((elev - (90.0 - 23.4)).abs() < 1e-3, "{elev}");
        assert!(azim.abs() < 1e-3 || (azim - 360.0).abs() < 1e-3, "{azim}");
        let round_trip = Sun {
            elevation_degrees: elev,
            azimuth_degrees: azim,
            color: Vec3::ONE,
            illuminance: 1.0,
        }
        .to_light();
        assert!(round_trip.abs_diff_eq(tilted_noon, 1e-5), "{round_trip} vs {tilted_noon}");
        let midnight = sun_direction_for_time(0.0, 0.0);
        assert!(midnight.abs_diff_eq(Vec3::NEG_Y, 1e-5), "{midnight}");
    }

    #[test]
    fn sky_bodies_from_scene_preserves_lit_body_when_over_limit() {
        let mut input =
            vec![
                CelestialBody { direction: Vec3::X, angular_diameter_degrees: 1.0, lit: false };
                MAX_CELESTIAL_BODIES
            ];
        input.push(CelestialBody { direction: Vec3::Y, angular_diameter_degrees: 2.0, lit: true });
        let bodies = SkyBodies::from_scene(input);
        assert!(bodies.has_lit_body());
        let expected = 2.0_f32.to_radians() * 0.5;
        assert!((bodies.lit_angular_radius_radians() - expected).abs() < 1e-6);
    }

    #[test]
    fn exposure_bounds_and_percentiles_clamp_inverted_ranges() {
        let inverted = ExposureSettings {
            min_ev: 12.0,
            max_ev: 4.0,
            low_percent: 0.80,
            high_percent: 0.20,
            ..ExposureSettings::default()
        };
        assert_eq!(inverted.clamped_ev_bounds(), (12.0, 12.0));
        let (low, high) = inverted.clamped_percentiles();
        assert!((low - 0.80).abs() < 1e-6);
        assert!((high - 0.85).abs() < 1e-6);
        assert!(low < high);

        let high_edge = ExposureSettings {
            low_percent: 0.95,
            high_percent: 0.10,
            ..ExposureSettings::default()
        };
        assert_eq!(high_edge.clamped_percentiles(), (0.95, 1.0));
    }

    #[test]
    fn exposure_compensation_brightens_and_scales_consistently() {
        let settings = ExposureSettings {
            ev100: 15.0,
            compensation: 1.0,
            min_ev: 1.0,
            max_ev: 16.0,
            ..ExposureSettings::default()
        };
        let target_ev = settings.target_ev100(15.0);
        assert!((target_ev - 14.0).abs() < 1e-6);

        let scale = ExposureSettings::post_exposure_scale(settings.pre_ev100(), target_ev);
        let combined = settings.pre_exposure() * scale;
        let direct = ExposureSettings { mode: ExposureMode::Manual, ev100: target_ev, ..settings }
            .pre_exposure();
        assert!((combined - direct).abs() < 1e-9);

        let manual = ExposureSettings { mode: ExposureMode::Manual, ev100: 24.0, ..settings };
        assert_eq!(manual.pre_ev100(), 24.0);
        let auto_high_manual =
            ExposureSettings { mode: ExposureMode::Auto, ev100: 24.0, ..settings };
        assert_eq!(auto_high_manual.pre_ev100(), AUTO_PRE_EXPOSURE_EV100);
        assert!(auto_high_manual.pre_exposure() > 1e-3);

        let clamped_low = settings.target_ev100(-2.0);
        assert_eq!(clamped_low, 1.0);
        let clamped_high = ExposureSettings { compensation: -4.0, ..settings }.target_ev100(15.0);
        assert_eq!(clamped_high, 16.0);
    }

    #[test]
    fn anti_aliasing_cvar_parses_off_and_taa() {
        assert_eq!(AntiAliasingMode::default(), AntiAliasingMode::Taa);
        assert_eq!(
            AntiAliasingMode::NAMES,
            &[("off", AntiAliasingMode::Off), ("taa", AntiAliasingMode::Taa)]
        );
    }
}
