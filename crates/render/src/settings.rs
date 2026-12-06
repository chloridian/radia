use std::ops::RangeInclusive;

use glam::Vec3;

use crate::frame::SurfaceSize;

pub const RENDER_SIDE: RangeInclusive<u32> = 256..=4096;
const SATURATION_EXPOSURE_SCALE: f32 = 1.2;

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
    Velocity,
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
            Self::Velocity => 10,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderSize {
    Window,
    Fixed(SurfaceSize),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLight {
    pub to_light: Vec3,
    pub color: Vec3,
    pub illuminance: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Radiance {
    pub color: Vec3,
    pub luminance: f32,
}

impl Radiance {
    pub(crate) fn value(self) -> Vec3 {
        self.color * self.luminance
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderSettings {
    pub ev100: f32,
    pub light: DirectionalLight,
    pub ambient: Radiance,
    pub background: Radiance,
    pub tone_mapper: ToneMapper,
    pub debug_view: DebugView,
    pub show_ground: bool,
    pub shadows: bool,
    pub contact_shadows: bool,
    pub taa: bool,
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
            ev100: 15.0,
            light: DirectionalLight {
                to_light: Vec3::new(0.4, 1.0, 0.3).normalize(),
                color: Vec3::ONE,
                illuminance: 100_000.0,
            },
            ambient: Radiance { color: Vec3::ONE, luminance: 5_000.0 },
            background: Radiance { color: Vec3::new(0.45, 0.6, 0.85), luminance: 8_000.0 },
            tone_mapper: ToneMapper::AgX,
            debug_view: DebugView::Lit,
            show_ground: true,
            shadows: true,
            contact_shadows: true,
            taa: true,
            render_size: RenderSize::Window,
        }
    }
}
