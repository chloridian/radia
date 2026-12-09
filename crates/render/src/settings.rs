use std::ops::RangeInclusive;

use cvars::{CVar, Choice, Field, Kind, Range, Value, ValueError};
use glam::Vec3;

use crate::frame::SurfaceSize;

pub const RENDER_SIDE: RangeInclusive<u32> = 256..=4096;
pub const EV100: RangeInclusive<f64> = -10.0..=24.0;
pub const SUN_ELEVATION_DEGREES: RangeInclusive<f64> = -90.0..=90.0;
pub const SUN_AZIMUTH_DEGREES: RangeInclusive<f64> = 0.0..=360.0;
pub const ILLUMINANCE: RangeInclusive<f64> = 0.0..=200_000.0;
pub const SKY_INTENSITY: RangeInclusive<f64> = 0.0..=100_000.0;
pub const SKY_ROTATION_DEGREES: RangeInclusive<f64> = 0.0..=360.0;
const SATURATION_EXPOSURE_SCALE: f32 = 1.2;

pub const RENDER_CVARS: &[CVar<RenderSettings>] = &[
    CVar::new("r.post_process.tone_mapper", "Tone mapping curve.", |s| &mut s.tone_mapper),
    CVar::float("r.exposure.ev100", "Exposure as EV100.", EV100, |s| &mut s.ev100),
    CVar::new("r.viewmode", "What the frame shows: the lit image or one debug view.", |s| {
        &mut s.view_mode
    }),
    CVar::new("r.shadow.enabled", "Sun shadows.", |s| &mut s.shadows),
    CVar::new("r.shadow.contact.enabled", "Screen-space contact shadows.", |s| {
        &mut s.contact_shadows.enabled
    }),
    CVar::int(
        "r.shadow.contact.step_count",
        "Pixels each contact shadow ray marches toward the sun.",
        16..=188,
        |s| &mut s.contact_shadows.step_count,
    ),
    CVar::float(
        "r.shadow.contact.thickness",
        "Depth thickness assumed behind each surface.",
        0.0001..=0.1,
        |s| &mut s.contact_shadows.thickness,
    ),
    CVar::float(
        "r.shadow.contact.contrast",
        "Edge contrast of contact shadows.",
        1.0..=16.0,
        |s| &mut s.contact_shadows.contrast,
    ),
    CVar::float(
        "r.shadow.contact.bilinear_threshold",
        "Depth difference above which contact shadows sample without bilinear filtering.",
        0.0..=1.0,
        |s| &mut s.contact_shadows.bilinear_threshold,
    ),
    CVar::float(
        "r.shadow.contact.opacity",
        "Contact shadow opacity: 0 is none, 1 is full.",
        0.0..=1.0,
        |s| &mut s.contact_shadows.opacity,
    ),
    CVar::int(
        "r.shadow.csm.resolution",
        "Cascade shadow map resolution in texels.",
        512..=8192,
        |s| &mut s.shadow_resolution,
    ),
    CVar::new("r.ao.enabled", "Ground-truth ambient occlusion.", |s| &mut s.ambient_occlusion),
    CVar::new("r.render_size", "Render resolution: window, or a fixed WIDTHxHEIGHT.", |s| {
        &mut s.render_size
    }),
];

pub const ENVIRONMENT_CVARS: &[CVar<Environment>] = &[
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
    CVar::float(
        "env.sun.color",
        "Sun color, 0 to 1 per channel.",
        0.0..=1.0,
        |s: &mut Environment| &mut s.sun.color,
    )
    .scene(),
    CVar::float(
        "env.sun.illuminance",
        "Sun illuminance in lux.",
        ILLUMINANCE,
        |s: &mut Environment| &mut s.sun.illuminance,
    )
    .scene(),
    CVar::float(
        "env.sky.intensity",
        "Environment map intensity multiplier.",
        SKY_INTENSITY,
        |s: &mut Environment| &mut s.sky_intensity,
    )
    .scene(),
    CVar::float(
        "env.sky.rotation",
        "Environment map rotation in degrees.",
        SKY_ROTATION_DEGREES,
        |s: &mut Environment| &mut s.sky_rotation_degrees,
    )
    .scene(),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneMapper {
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

impl Choice for ToneMapper {
    const CHOICES: &'static [(&'static str, Self)] =
        &[("agx", Self::AgX), ("pbr_neutral", Self::PbrNeutral)];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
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

impl Choice for ViewMode {
    const CHOICES: &'static [(&'static str, Self)] = &[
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderSize {
    Window,
    Fixed(SurfaceSize),
}

impl Field for RenderSize {
    fn kind(&self) -> Kind {
        Kind::Text("window or WIDTHxHEIGHT")
    }

    fn value(&self) -> Value {
        Value::Text(match self {
            Self::Window => "window".to_owned(),
            Self::Fixed(size) => format!("{}x{}", size.width, size.height),
        })
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        if *range != Range::Any {
            return Err(ValueError::RangeMismatch);
        }
        let Value::Text(text) = value else {
            return Err(ValueError::WrongType("window or WIDTHxHEIGHT"));
        };
        *self = parse_render_size(text).ok_or_else(|| {
            ValueError::Invalid(format!(
                "must be window or WIDTHxHEIGHT, each side from {} to {}",
                RENDER_SIDE.start(),
                RENDER_SIDE.end()
            ))
        })?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sun {
    pub elevation_degrees: f32,
    pub azimuth_degrees: f32,
    pub color: Vec3,
    pub illuminance: f32,
}

impl Sun {
    pub fn to_light(&self) -> Vec3 {
        let (elevation, azimuth) =
            (self.elevation_degrees.to_radians(), self.azimuth_degrees.to_radians());
        Vec3::new(elevation.cos() * azimuth.sin(), elevation.sin(), elevation.cos() * azimuth.cos())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
    pub sun: Sun,
    pub sky_intensity: f32,
    pub sky_rotation_degrees: f32,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            sun: Sun {
                elevation_degrees: 63.4,
                azimuth_degrees: 53.1,
                color: Vec3::ONE,
                illuminance: 100_000.0,
            },
            sky_intensity: 1.0,
            sky_rotation_degrees: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContactShadows {
    pub enabled: bool,
    pub step_count: u32,
    pub thickness: f32,
    pub contrast: f32,
    pub bilinear_threshold: f32,
    pub opacity: f32,
}

impl Default for ContactShadows {
    fn default() -> Self {
        Self {
            enabled: true,
            step_count: 60,
            thickness: 0.0015,
            contrast: 4.0,
            bilinear_threshold: 0.02,
            opacity: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSettings {
    pub tone_mapper: ToneMapper,
    pub ev100: f32,
    pub view_mode: ViewMode,
    pub shadows: bool,
    pub contact_shadows: ContactShadows,
    pub shadow_resolution: u32,
    pub ambient_occlusion: bool,
    pub render_size: RenderSize,
}

impl RenderSettings {
    pub fn exposure(&self) -> f32 {
        1.0 / (SATURATION_EXPOSURE_SCALE * 2f32.powf(self.ev100))
    }
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            tone_mapper: ToneMapper::AgX,
            ev100: 15.0,
            view_mode: ViewMode::Lit,
            shadows: true,
            contact_shadows: ContactShadows::default(),
            shadow_resolution: 2048,
            ambient_occlusion: true,
            render_size: RenderSize::Window,
        }
    }
}

fn parse_render_size(text: &str) -> Option<RenderSize> {
    if text == "window" {
        return Some(RenderSize::Window);
    }
    let (width, height) = text.split_once('x')?;
    let (width, height) = (width.parse::<u32>().ok()?, height.parse::<u32>().ok()?);
    if !RENDER_SIDE.contains(&width) || !RENDER_SIDE.contains(&height) {
        return None;
    }
    SurfaceSize::new(width, height).map(RenderSize::Fixed)
}

#[cfg(test)]
mod tests {
    use cvars::{Registry, Section};

    use super::*;

    #[test]
    fn default_enables_ambient_occlusion_and_maps_view_mode() {
        assert!(RenderSettings::default().ambient_occlusion);
        assert_eq!(ViewMode::AmbientOcclusion.shader_value(), 10);
    }

    #[test]
    fn render_size_parses_window_and_fixed_sizes() {
        let cases = [
            ("window", Some(RenderSize::Window)),
            ("1920x1080", SurfaceSize::new(1920, 1080).map(RenderSize::Fixed)),
            ("256x4096", SurfaceSize::new(256, 4096).map(RenderSize::Fixed)),
            ("255x1080", None),
            ("1920x0", None),
            ("1920", None),
            ("x", None),
            ("big", None),
        ];
        for (text, expected) in cases {
            let mut size = RenderSize::Window;
            let result = size.set(&Value::Text(text.to_owned()), &Range::Any);
            match expected {
                Some(expected) => {
                    assert_eq!(result, Ok(()), "{text}");
                    assert_eq!(size, expected, "{text}");
                    assert_eq!(size.value(), Value::Text(text.to_owned()), "{text}");
                }
                None => assert!(result.is_err(), "{text} was accepted"),
            }
        }
    }

    #[test]
    fn render_cvars_build_a_registry() {
        assert!(
            Registry::new(RenderSettings::default(), [Section::new(RENDER_CVARS, |s| s)]).is_ok()
        );
    }

    #[test]
    fn environment_cvars_build_a_registry() {
        assert!(
            Registry::new(Environment::default(), [Section::new(ENVIRONMENT_CVARS, |s| s)]).is_ok()
        );
    }

    #[test]
    fn sun_angles_point_toward_the_sun() {
        let cases = [(90.0, 0.0, Vec3::Y), (0.0, 0.0, Vec3::Z), (0.0, 90.0, Vec3::X)];
        for (elevation_degrees, azimuth_degrees, expected) in cases {
            let sun = Sun { elevation_degrees, azimuth_degrees, ..Environment::default().sun };
            let to_light = sun.to_light();
            assert!(
                to_light.abs_diff_eq(expected, 1e-5),
                "{elevation_degrees} {azimuth_degrees}: {to_light}"
            );
        }
    }
}
