use std::ops::RangeInclusive;

use glam::Vec3;
pub use render::RENDER_SIDE;
use render::{DebugView, DirectionalLight, RenderSettings, RenderSize, SurfaceSize, ToneMapper};
use thiserror::Error;

pub const EV100: RangeInclusive<f32> = -10.0..=24.0;
pub const ILLUMINANCE: RangeInclusive<f32> = 0.0..=200_000.0;
pub const SKY_INTENSITY: RangeInclusive<f32> = 0.0..=100_000.0;
pub const SKY_ROTATION_DEGREES: RangeInclusive<f32> = 0.0..=360.0;
pub const FOV_DEGREES: RangeInclusive<f32> = 30.0..=100.0;
pub const FRAME_LIMIT: RangeInclusive<u32> = 30..=1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub render: RenderSettings,
    pub fov_degrees: f32,
    pub frame_limit: Option<u32>,
    pub vsync: bool,
    pub panels: bool,
    pub profiler_window: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SettingsPatch {
    pub ev100: Option<f32>,
    pub light: Option<DirectionalLight>,
    pub fov_degrees: Option<f32>,
    pub render_size: Option<RenderSize>,
    pub frame_limit: Option<Option<u32>>,
    pub vsync: Option<bool>,
    pub tone_mapper: Option<ToneMapper>,
    pub debug_view: Option<DebugView>,
    pub show_ground: Option<bool>,
    pub shadows: Option<bool>,
    pub contact_shadows: Option<bool>,
    pub ambient_occlusion: Option<bool>,
    pub sky_intensity: Option<f32>,
    pub sky_rotation_degrees: Option<f32>,
    pub panels: Option<bool>,
    pub profiler_window: Option<bool>,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum SettingsError {
    #[error("{setting} must be a finite number")]
    NotFinite { setting: &'static str },
    #[error("{setting} must be from {min} to {max}")]
    OutOfRange { setting: &'static str, min: f64, max: f64 },
    #[error("the light direction can't be zero")]
    NoDirection,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            render: RenderSettings::default(),
            fov_degrees: 60.0,
            frame_limit: None,
            vsync: true,
            panels: true,
            profiler_window: false,
        }
    }
}

impl Settings {
    pub fn fov_y(&self) -> f32 {
        self.fov_degrees.to_radians()
    }

    pub fn apply(&mut self, patch: &SettingsPatch) -> Result<(), SettingsError> {
        let mut next = *self;
        let render = &mut next.render;
        if let Some(ev100) = patch.ev100 {
            render.ev100 = within("EV100", ev100, EV100)?;
        }
        if let Some(light) = patch.light {
            render.light = DirectionalLight {
                to_light: direction(light.to_light)?,
                color: color("the light color", light.color)?,
                illuminance: within("the light's illuminance", light.illuminance, ILLUMINANCE)?,
            };
        }
        if let Some(size) = patch.render_size {
            render.render_size = render_size(size)?;
        }
        if let Some(tone_mapper) = patch.tone_mapper {
            render.tone_mapper = tone_mapper;
        }
        if let Some(debug_view) = patch.debug_view {
            render.debug_view = debug_view;
        }
        if let Some(show_ground) = patch.show_ground {
            render.show_ground = show_ground;
        }
        if let Some(shadows) = patch.shadows {
            render.shadows = shadows;
        }
        if let Some(contact_shadows) = patch.contact_shadows {
            render.contact_shadows = contact_shadows;
        }
        if let Some(ambient_occlusion) = patch.ambient_occlusion {
            render.ambient_occlusion = ambient_occlusion;
        }
        if let Some(sky_intensity) = patch.sky_intensity {
            render.sky_intensity = within("the sky intensity", sky_intensity, SKY_INTENSITY)?;
        }
        if let Some(sky_rotation_degrees) = patch.sky_rotation_degrees {
            render.sky_rotation_degrees =
                within("the sky rotation", sky_rotation_degrees, SKY_ROTATION_DEGREES)?;
        }
        if let Some(fov) = patch.fov_degrees {
            next.fov_degrees = within("the field of view", fov, FOV_DEGREES)?;
        }
        if let Some(limit) = patch.frame_limit {
            next.frame_limit =
                limit.map(|fps| within("the frame limit", fps, FRAME_LIMIT)).transpose()?;
        }
        if let Some(vsync) = patch.vsync {
            next.vsync = vsync;
        }
        if let Some(panels) = patch.panels {
            next.panels = panels;
        }
        if let Some(open) = patch.profiler_window {
            next.profiler_window = open;
        }
        *self = next;
        Ok(())
    }

    pub fn patch_to(&self, other: &Self) -> SettingsPatch {
        let (from, to) = (&self.render, &other.render);
        SettingsPatch {
            ev100: changed(from.ev100, to.ev100),
            light: changed(from.light, to.light),
            fov_degrees: changed(self.fov_degrees, other.fov_degrees),
            render_size: changed(from.render_size, to.render_size),
            frame_limit: changed(self.frame_limit, other.frame_limit),
            vsync: changed(self.vsync, other.vsync),
            tone_mapper: changed(from.tone_mapper, to.tone_mapper),
            debug_view: changed(from.debug_view, to.debug_view),
            show_ground: changed(from.show_ground, to.show_ground),
            shadows: changed(from.shadows, to.shadows),
            contact_shadows: changed(from.contact_shadows, to.contact_shadows),
            ambient_occlusion: changed(from.ambient_occlusion, to.ambient_occlusion),
            sky_intensity: changed(from.sky_intensity, to.sky_intensity),
            sky_rotation_degrees: changed(from.sky_rotation_degrees, to.sky_rotation_degrees),
            panels: changed(self.panels, other.panels),
            profiler_window: changed(self.profiler_window, other.profiler_window),
        }
    }
}

fn changed<T: PartialEq>(from: T, to: T) -> Option<T> {
    (from != to).then_some(to)
}

fn within<T>(setting: &'static str, value: T, range: RangeInclusive<T>) -> Result<T, SettingsError>
where
    T: Copy + PartialOrd + Into<f64>,
{
    if !value.into().is_finite() {
        return Err(SettingsError::NotFinite { setting });
    }
    if !range.contains(&value) {
        let (min, max) = ((*range.start()).into(), (*range.end()).into());
        return Err(SettingsError::OutOfRange { setting, min, max });
    }
    Ok(value)
}

fn color(setting: &'static str, color: Vec3) -> Result<Vec3, SettingsError> {
    for channel in color.to_array() {
        within(setting, channel, 0.0..=1.0)?;
    }
    Ok(color)
}

fn direction(direction: Vec3) -> Result<Vec3, SettingsError> {
    if !direction.is_finite() {
        return Err(SettingsError::NotFinite { setting: "the light direction" });
    }
    direction.try_normalize().ok_or(SettingsError::NoDirection)
}

fn render_size(size: RenderSize) -> Result<RenderSize, SettingsError> {
    if let RenderSize::Fixed(SurfaceSize { width, height }) = size {
        within("the render width", width.get(), RENDER_SIDE)?;
        within("the render height", height.get(), RENDER_SIDE)?;
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_patch_applies_nothing() {
        let light = DirectionalLight { to_light: Vec3::ZERO, ..RenderSettings::default().light };
        let cases = [
            SettingsPatch { ev100: Some(f32::NAN), ..SettingsPatch::default() },
            SettingsPatch { fov_degrees: Some(29.0), ..SettingsPatch::default() },
            SettingsPatch { light: Some(light), ..SettingsPatch::default() },
            SettingsPatch { frame_limit: Some(Some(20)), ..SettingsPatch::default() },
            SettingsPatch {
                render_size: SurfaceSize::new(256, 8192).map(RenderSize::Fixed),
                ..SettingsPatch::default()
            },
            SettingsPatch { sky_intensity: Some(-1.0), ..SettingsPatch::default() },
            SettingsPatch { sky_intensity: Some(100_001.0), ..SettingsPatch::default() },
            SettingsPatch { sky_rotation_degrees: Some(-0.1), ..SettingsPatch::default() },
            SettingsPatch { sky_rotation_degrees: Some(360.1), ..SettingsPatch::default() },
        ];
        for invalid in cases {
            let mut settings = Settings::default();
            let ev100 = invalid.ev100.or(Some(10.0));
            let patch = SettingsPatch { ev100, vsync: Some(false), ..invalid };
            assert!(settings.apply(&patch).is_err(), "{patch:?}");
            assert_eq!(settings, Settings::default());
        }
    }

    #[test]
    fn patch_to_reproduces_changes() {
        let from = Settings::default();
        let mut to = from;
        to.render.light.to_light = Vec3::new(0.0, 2.0, 0.0);
        to.fov_degrees = 90.0;
        to.frame_limit = Some(144);
        let mut applied = from;
        applied.apply(&from.patch_to(&to)).unwrap();
        to.render.light.to_light = Vec3::Y;
        assert_eq!(applied, to);
    }

    #[test]
    fn shadow_toggles_round_trip_through_patch_to() {
        let cases = [(true, false), (false, true), (false, false), (true, true)];
        let from = Settings::default();
        assert!(from.render.shadows);
        assert!(from.render.contact_shadows);
        for (shadows, contact_shadows) in cases {
            let mut to = from;
            to.render.shadows = shadows;
            to.render.contact_shadows = contact_shadows;
            let patch = from.patch_to(&to);
            let mut applied = from;
            applied.apply(&patch).unwrap();
            assert_eq!(applied.render.shadows, shadows);
            assert_eq!(applied.render.contact_shadows, contact_shadows);
        }
    }

    #[test]
    fn ambient_occlusion_and_debug_view_round_trip_through_patch_to() {
        let from = Settings::default();
        assert!(from.render.ambient_occlusion);
        let mut to = from;
        to.render.ambient_occlusion = false;
        to.render.debug_view = DebugView::AmbientOcclusion;
        let patch = from.patch_to(&to);
        assert_eq!(patch.ambient_occlusion, Some(false));
        assert_eq!(patch.debug_view, Some(DebugView::AmbientOcclusion));
        let mut applied = from;
        applied.apply(&patch).unwrap();
        assert!(!applied.render.ambient_occlusion);
        assert_eq!(applied.render.debug_view, DebugView::AmbientOcclusion);
    }
}
