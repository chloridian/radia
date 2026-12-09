use std::ops::RangeInclusive;

use anyhow::Context;
use cvars::{CVar, Config, Level, Registry, ScalabilityConfig, Section};
use render::{Environment, RenderSettings};

pub const FOV_DEGREES: RangeInclusive<f64> = 30.0..=100.0;
pub const MAX_FPS: RangeInclusive<i64> = 0..=1000;

const CONFIG: Config<'static> = Config {
    defaults: include_str!("../config/defaults.cfg"),
    scalability: Some(ScalabilityConfig {
        groups: include_str!("../config/scalability.cfg"),
        presets: [
            include_str!("../config/presets/low.cfg"),
            include_str!("../config/presets/medium.cfg"),
            include_str!("../config/presets/high.cfg"),
            include_str!("../config/presets/ultra.cfg"),
        ],
    }),
};

fn scalability_cvars() -> Vec<CVar<Settings>> {
    vec![
        CVar::enumeration("sg.preset", "Graphics preset: sets every scalability group.", |s| {
            &mut s.scalability.preset
        }),
        CVar::enumeration("sg.shadow", "Shadow quality.", |s| &mut s.scalability.shadow),
        CVar::enumeration("sg.post_process", "Post-processing quality.", |s| {
            &mut s.scalability.post_process
        }),
    ]
}

fn viewer_cvars() -> Vec<CVar<Settings>> {
    vec![
        CVar::float("camera.fov", "Vertical field of view in degrees.", FOV_DEGREES, |s| {
            &mut s.fov_degrees
        }),
        CVar::int("t.max_fps", "Frame rate limit; 0 means unlimited.", MAX_FPS, |s| &mut s.max_fps),
        CVar::bool("r.vsync", "Waits for the display's refresh.", |s| &mut s.vsync),
        CVar::bool("ui.panels", "Shows the tool panels.", |s| &mut s.panels),
        CVar::bool("ui.profiler_window", "Shows the profiler window.", |s| &mut s.profiler_window),
    ]
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scalability {
    pub preset: Level,
    pub shadow: Level,
    pub post_process: Level,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Settings {
    pub scalability: Scalability,
    pub render: RenderSettings,
    pub environment: Environment,
    pub fov_degrees: f32,
    pub max_fps: u32,
    pub vsync: bool,
    pub panels: bool,
    pub profiler_window: bool,
}

impl Settings {
    pub fn fov_y(&self) -> f32 {
        self.fov_degrees.to_radians()
    }

    pub fn frame_limit(&self) -> Option<u32> {
        (self.max_fps != 0).then_some(self.max_fps)
    }
}

pub fn registry() -> anyhow::Result<Registry<Settings>> {
    Registry::new(
        [
            Section::new(scalability_cvars(), |s| s),
            Section::new(render::render_cvars(), |s: &mut Settings| &mut s.render),
            Section::new(render::environment_cvars(), |s: &mut Settings| &mut s.environment),
            Section::new(viewer_cvars(), |s| s),
        ],
        &CONFIG,
    )
    .context("registering the variables")
}

#[cfg(test)]
mod tests {
    use cvars::{Enumeration, Layer, Value};

    use super::*;

    #[test]
    fn registry_builds_from_every_table() {
        let registry = registry().expect("building the registry failed");
        assert_eq!(registry.entries().len(), 27);
    }

    #[test]
    fn zero_max_fps_means_unlimited() {
        let cases = [(0, None), (30, Some(30)), (144, Some(144))];
        let registry = registry().expect("building the registry failed");
        for (max_fps, expected) in cases {
            let settings = Settings { max_fps, ..*registry.defaults() };
            assert_eq!(settings.frame_limit(), expected, "{max_fps}");
        }
    }

    #[test]
    fn graphics_preset_sets_each_group_level() {
        let cases = [
            (Level::Low, 1024, 32, false, false),
            (Level::Medium, 2048, 60, true, true),
            (Level::High, 3072, 96, true, true),
            (Level::Ultra, 4096, 160, true, true),
        ];
        for (level, resolution, steps, contact_shadows, ambient_occlusion) in cases {
            let mut registry = registry().expect("building the registry failed");
            let preset = [("sg.preset", Value::Text(level.name().to_owned()))];
            assert_eq!(registry.set(Layer::Session, preset), Ok(()));
            let render = registry.settings().render;
            let actual = (
                render.shadow_resolution,
                render.contact_shadows.step_count,
                render.contact_shadows.enabled,
                render.ambient_occlusion,
            );
            assert_eq!(
                actual,
                (resolution, steps, contact_shadows, ambient_occlusion),
                "{level:?}"
            );
            assert_eq!(registry.settings().scalability.shadow, level, "{level:?}");
        }
        let registry = registry().expect("building the registry failed");
        let defaults = registry.defaults().render;
        assert_eq!(defaults.shadow_resolution, 2048);
        assert_eq!(defaults.contact_shadows.step_count, 60);
        assert!(defaults.contact_shadows.enabled);
        assert!(defaults.ambient_occlusion);
    }
}
