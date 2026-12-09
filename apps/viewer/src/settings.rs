use std::ops::RangeInclusive;

use cvars::{CVar, Registry, RegistryError, Section};
use render::{Environment, RenderSettings};

pub const FOV_DEGREES: RangeInclusive<f64> = 30.0..=100.0;
pub const MAX_FPS: RangeInclusive<i64> = 30..=1000;

const VIEWER_CVARS: &[CVar<Settings>] = &[
    CVar::float("camera.fov", "Vertical field of view in degrees.", FOV_DEGREES, |s| {
        &mut s.fov_degrees
    }),
    CVar::int("t.max_fps", "Frame rate limit; 0 means off.", MAX_FPS, |s| &mut s.frame_limit),
    CVar::new("r.vsync", "Waits for the display's refresh.", |s| &mut s.vsync),
    CVar::new("ui.panels", "Shows the tool panels.", |s| &mut s.panels),
    CVar::new("ui.profiler_window", "Shows the profiler window.", |s| &mut s.profiler_window),
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub render: RenderSettings,
    pub environment: Environment,
    pub fov_degrees: f32,
    pub frame_limit: Option<u32>,
    pub vsync: bool,
    pub panels: bool,
    pub profiler_window: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            render: RenderSettings::default(),
            environment: Environment::default(),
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
}

pub fn registry() -> Result<Registry<Settings>, RegistryError> {
    Registry::new(
        Settings::default(),
        [
            Section::new(render::RENDER_CVARS, |s: &mut Settings| &mut s.render),
            Section::new(render::ENVIRONMENT_CVARS, |s: &mut Settings| &mut s.environment),
            Section::new(VIEWER_CVARS, |s| s),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_builds_from_every_table() {
        let registry = registry();
        assert_eq!(registry.map(|registry| registry.entries().len()), Ok(24));
    }
}
