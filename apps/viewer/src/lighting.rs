use std::ops::RangeInclusive;

use glam::Vec3;
use render::{DirectionalLight, Lighting};
use thiserror::Error;

pub const EV100: RangeInclusive<f32> = -10.0..=24.0;
pub const ILLUMINANCE: RangeInclusive<f32> = 0.0..=200_000.0;
pub const SKY_INTENSITY: RangeInclusive<f32> = 0.0..=100_000.0;
pub const SKY_ROTATION_DEGREES: RangeInclusive<f32> = 0.0..=360.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LightingPatch {
    pub ev100: Option<f32>,
    pub light: Option<DirectionalLight>,
    pub sky_intensity: Option<f32>,
    pub sky_rotation_degrees: Option<f32>,
}

impl From<Lighting> for LightingPatch {
    fn from(lighting: Lighting) -> Self {
        Self {
            ev100: Some(lighting.ev100),
            light: Some(lighting.light),
            sky_intensity: Some(lighting.sky_intensity),
            sky_rotation_degrees: Some(lighting.sky_rotation_degrees),
        }
    }
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum LightingError {
    #[error("{setting} must be a finite number")]
    NotFinite { setting: &'static str },
    #[error("{setting} must be from {min} to {max}")]
    OutOfRange { setting: &'static str, min: f64, max: f64 },
    #[error("the light direction can't be zero")]
    NoDirection,
}

pub fn apply(lighting: &mut Lighting, patch: &LightingPatch) -> Result<(), LightingError> {
    let mut next = *lighting;
    if let Some(ev100) = patch.ev100 {
        next.ev100 = within("EV100", ev100, EV100)?;
    }
    if let Some(light) = patch.light {
        next.light = DirectionalLight {
            to_light: direction(light.to_light)?,
            color: color("the light color", light.color)?,
            illuminance: within("the light's illuminance", light.illuminance, ILLUMINANCE)?,
        };
    }
    if let Some(sky_intensity) = patch.sky_intensity {
        next.sky_intensity = within("the sky intensity", sky_intensity, SKY_INTENSITY)?;
    }
    if let Some(sky_rotation_degrees) = patch.sky_rotation_degrees {
        next.sky_rotation_degrees =
            within("the sky rotation", sky_rotation_degrees, SKY_ROTATION_DEGREES)?;
    }
    *lighting = next;
    Ok(())
}

fn within(
    setting: &'static str,
    value: f32,
    range: RangeInclusive<f32>,
) -> Result<f32, LightingError> {
    if !value.is_finite() {
        return Err(LightingError::NotFinite { setting });
    }
    if !range.contains(&value) {
        let (min, max) = (f64::from(*range.start()), f64::from(*range.end()));
        return Err(LightingError::OutOfRange { setting, min, max });
    }
    Ok(value)
}

fn color(setting: &'static str, color: Vec3) -> Result<Vec3, LightingError> {
    for channel in color.to_array() {
        within(setting, channel, 0.0..=1.0)?;
    }
    Ok(color)
}

fn direction(direction: Vec3) -> Result<Vec3, LightingError> {
    if !direction.is_finite() {
        return Err(LightingError::NotFinite { setting: "the light direction" });
    }
    direction.try_normalize().ok_or(LightingError::NoDirection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_lighting_patch_applies_nothing() {
        let light = DirectionalLight { to_light: Vec3::ZERO, ..Lighting::default().light };
        let cases = [
            LightingPatch { ev100: Some(f32::NAN), ..LightingPatch::default() },
            LightingPatch { light: Some(light), ..LightingPatch::default() },
            LightingPatch { sky_intensity: Some(-1.0), ..LightingPatch::default() },
            LightingPatch { sky_intensity: Some(100_001.0), ..LightingPatch::default() },
            LightingPatch { sky_rotation_degrees: Some(-0.1), ..LightingPatch::default() },
            LightingPatch { sky_rotation_degrees: Some(360.1), ..LightingPatch::default() },
        ];
        for invalid in cases {
            let mut lighting = Lighting::default();
            let ev100 = invalid.ev100.or(Some(10.0));
            let patch = LightingPatch { ev100, ..invalid };
            assert!(apply(&mut lighting, &patch).is_err(), "{patch:?}");
            assert_eq!(lighting, Lighting::default());
        }
    }

    #[test]
    fn lighting_patch_normalizes_direction() {
        let mut lighting = Lighting::default();
        let light = DirectionalLight { to_light: Vec3::new(0.0, 2.0, 0.0), ..lighting.light };
        let patch = LightingPatch { light: Some(light), ..LightingPatch::default() };
        assert_eq!(apply(&mut lighting, &patch), Ok(()));
        assert_eq!(lighting.light.to_light, Vec3::Y);
    }
}
