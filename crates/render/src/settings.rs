use std::ops::RangeInclusive;

use cvars::{CVar, Choice, Field, Kind, Range, Value, ValueError};
use glam::Vec3;

use crate::frame::SurfaceSize;

pub const RENDER_SIDE: RangeInclusive<u32> = 256..=4096;
const SATURATION_EXPOSURE_SCALE: f32 = 1.2;

pub const RENDER_CVARS: &[CVar<RenderSettings>] = &[
    CVar::new("r.tone_mapper", "Tone mapping curve.", |s| &mut s.tone_mapper),
    CVar::new("r.viewmode", "What the frame shows: the lit image or one debug view.", |s| {
        &mut s.debug_view
    }),
    CVar::new("r.shadow.enabled", "Sun shadows.", |s| &mut s.shadows),
    CVar::new("r.shadow.contact", "Screen-space contact shadows.", |s| &mut s.contact_shadows),
    CVar::new("r.ambient_occlusion", "Ground-truth ambient occlusion.", |s| {
        &mut s.ambient_occlusion
    }),
    CVar::new("r.render_size", "Render resolution: window, or a fixed WIDTHxHEIGHT.", |s| {
        &mut s.render_size
    }),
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
pub enum DebugView {
    Lit,
    BaseColor,
    Normal,
    Roughness,
    Metallic,
    Depth,
    Brightness,
    Wireframe,
    ShadowCascades,
    ContactShadows,
    AmbientOcclusion,
}

impl DebugView {
    pub(crate) fn shader_value(self) -> u32 {
        match self {
            Self::Lit => 0,
            Self::BaseColor => 1,
            Self::Normal => 2,
            Self::Roughness => 3,
            Self::Metallic => 4,
            Self::Depth => 5,
            Self::Brightness => 6,
            Self::Wireframe => 7,
            Self::ShadowCascades => 8,
            Self::ContactShadows => 9,
            Self::AmbientOcclusion => 10,
        }
    }
}

impl Choice for DebugView {
    const CHOICES: &'static [(&'static str, Self)] = &[
        ("lit", Self::Lit),
        ("base_color", Self::BaseColor),
        ("normal", Self::Normal),
        ("roughness", Self::Roughness),
        ("metallic", Self::Metallic),
        ("depth", Self::Depth),
        ("brightness", Self::Brightness),
        ("wireframe", Self::Wireframe),
        ("shadow_cascades", Self::ShadowCascades),
        ("contact_shadows", Self::ContactShadows),
        ("ambient_occlusion", Self::AmbientOcclusion),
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
pub struct DirectionalLight {
    pub to_light: Vec3,
    pub color: Vec3,
    pub illuminance: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lighting {
    pub ev100: f32,
    pub light: DirectionalLight,
    pub sky_intensity: f32,
    pub sky_rotation_degrees: f32,
}

impl Lighting {
    pub fn exposure(&self) -> f32 {
        1.0 / (SATURATION_EXPOSURE_SCALE * 2f32.powf(self.ev100))
    }
}

impl Default for Lighting {
    fn default() -> Self {
        Self {
            ev100: 15.0,
            light: DirectionalLight {
                to_light: Vec3::new(0.4, 1.0, 0.3).normalize(),
                color: Vec3::ONE,
                illuminance: 100_000.0,
            },
            sky_intensity: 1.0,
            sky_rotation_degrees: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSettings {
    pub tone_mapper: ToneMapper,
    pub debug_view: DebugView,
    pub shadows: bool,
    pub contact_shadows: bool,
    pub ambient_occlusion: bool,
    pub render_size: RenderSize,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            tone_mapper: ToneMapper::AgX,
            debug_view: DebugView::Lit,
            shadows: true,
            contact_shadows: true,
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
    fn default_enables_ambient_occlusion_and_maps_debug_view() {
        assert!(RenderSettings::default().ambient_occlusion);
        assert_eq!(DebugView::AmbientOcclusion.shader_value(), 10);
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
}
