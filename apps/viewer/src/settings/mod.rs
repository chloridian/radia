mod file;

use std::ops::RangeInclusive;

use anyhow::Context;
use cvars::{CVar, Config, Layer, Level, Registry, ScalabilityConfig, Section};
pub use file::Saver;
use render::{Environment, RenderSettings};
use tracing::warn;

pub const FOV_DEGREES: RangeInclusive<f64> = 30.0..=100.0;
pub const MAX_FPS: RangeInclusive<i64> = 0..=1000;

const CONFIG: Config<'static> = Config {
    defaults: include_str!("../../config/defaults.cfg"),
    scalability: Some(ScalabilityConfig {
        groups: include_str!("../../config/scalability.cfg"),
        presets: [
            include_str!("../../config/presets/low.cfg"),
            include_str!("../../config/presets/medium.cfg"),
            include_str!("../../config/presets/high.cfg"),
            include_str!("../../config/presets/ultra.cfg"),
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

pub fn open_user_file(cvars: &mut Registry<Settings>) -> Option<Saver> {
    let Some(dir) = file::config_dir() else {
        warn!("no usable config folder, so settings won't be saved");
        return None;
    };
    if let Some(text) = file::read(&dir) {
        for issue in cvars.load_user(&text) {
            warn!(line = issue.line, reason = %issue.reason, "skipped an entry in the settings file");
        }
    }
    match Saver::start(dir) {
        Ok(saver) => Some(saver),
        Err(error) => {
            warn!(%error, "couldn't start saving settings");
            None
        }
    }
}

pub fn apply_overrides(cvars: &mut Registry<Settings>, entries: &[String]) -> anyhow::Result<()> {
    for entry in entries {
        let (name, value) = entry
            .split_once('=')
            .with_context(|| format!("--set entry {entry:?} must be name=value"))?;
        cvars
            .set_text(Layer::Session, [(name, value)])
            .with_context(|| format!("--set {entry}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use cvars::{Enumeration, Source, Value};
    use render::{
        AoSettings, AoTemporalSettings, ShadowBiasSettings, ShadowFilterSettings,
        ShadowTemporalSettings,
    };

    use super::*;

    #[test]
    fn registry_builds_from_every_table() {
        registry().expect("building the registry failed");
    }

    #[test]
    fn overrides_set_the_session_layer() {
        let mut cvars = registry().expect("building the registry failed");
        let entries = ["r.vsync=false".to_owned(), "camera.fov=90".to_owned()];
        assert!(apply_overrides(&mut cvars, &entries).is_ok());
        assert!(!cvars.settings().vsync);
        assert_eq!(cvars.settings().fov_degrees, 90.0);
        let entries = cvars.entries();
        let source = entries.iter().find(|entry| entry.name == "r.vsync").map(|e| e.source);
        assert_eq!(source, Some(Source::Session));
        assert_eq!(cvars.user_revision(), 0);
    }

    #[test]
    fn overrides_split_on_the_first_equals_sign() {
        let mut cvars = registry().expect("building the registry failed");
        let entries = ["sg.preset=high=low".to_owned()];
        let error = apply_overrides(&mut cvars, &entries).expect_err("the entry was accepted");
        let message = format!("{error:#}");
        assert!(message.contains("sg.preset=high=low"), "{message}");
        assert!(message.contains("must be one of"), "{message}");
    }

    #[test]
    fn bad_override_fails_and_names_the_entry() {
        let cases = [
            ("r.vsync", "must be name=value"),
            ("", "must be name=value"),
            ("r.vsync=", "r.vsync"),
            ("r.vsync=maybe", "r.vsync=maybe"),
            ("camera.fov=500", "camera.fov=500"),
            ("camera.nope=1", "camera.nope=1"),
        ];
        for (entry, detail) in cases {
            let mut cvars = registry().expect("building the registry failed");
            let defaults = *cvars.settings();
            let error = apply_overrides(&mut cvars, &[entry.to_owned()])
                .expect_err("the entry was accepted");
            let message = format!("{error:#}");
            assert!(message.contains(detail), "{entry:?}: {message}");
            assert!(message.contains("--set"), "{entry:?}: {message}");
            assert_eq!(*cvars.settings(), defaults, "{entry:?}");
        }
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
            (Level::Low, 1024, 2, 100.0, 32, false, false),
            (Level::Medium, 2048, 4, 160.0, 60, true, true),
            (Level::High, 3072, 4, 200.0, 96, true, true),
            (Level::Ultra, 4096, 4, 250.0, 160, true, true),
        ];
        for (level, resolution, cascades, distance, steps, contact, ao) in cases {
            let mut registry = registry().expect("building the registry failed");
            let preset = [("sg.preset", Value::Text(level.name().to_owned()))];
            assert_eq!(registry.set(Layer::Session, preset), Ok(()));
            let render = registry.settings().render;
            let actual = (
                render.shadow.csm.resolution,
                render.shadow.csm.max_cascades,
                render.shadow.csm.distance,
                render.shadow.contact.step_count,
                render.shadow.contact.enabled,
                render.ao.enabled,
            );
            assert_eq!(actual, (resolution, cascades, distance, steps, contact, ao), "{level:?}");
            assert_eq!(registry.settings().scalability.shadow, level, "{level:?}");
        }
        let registry = registry().expect("building the registry failed");
        let defaults = registry.defaults().render;
        assert_eq!(defaults.shadow.csm.resolution, 2048);
        assert_eq!(defaults.shadow.csm.max_cascades, 4);
        assert_eq!(defaults.shadow.csm.distance, 160.0);
        assert_eq!(defaults.shadow.csm.split_lambda, 0.85);
        assert_eq!(defaults.shadow.csm.blend_fraction, 0.15);
        assert_eq!(
            defaults.shadow.filter,
            ShadowFilterSettings {
                blocker_samples: 16,
                pcf_samples: 12,
                max_penumbra: 0.56,
                min_texels: 1.5,
                cone_angle: 6.0,
                blocker_distance_scale: 0.9,
                max_compare_offset: 0.5,
                max_compare_offset_fraction: 0.25,
            }
        );
        assert_eq!(
            defaults.shadow.bias,
            ShadowBiasSettings { normal: 0.25, normal_slope: 1.5, depth: 0.35 }
        );
        assert_eq!(
            defaults.shadow.temporal,
            ShadowTemporalSettings { alpha: 0.12, variance_gamma: 1.25 }
        );
        assert_eq!(defaults.shadow.csm.fade_fraction, 0.15);
        assert!(defaults.shadow.csm.cache);
        assert_eq!(defaults.shadow.csm.cache_margin, 1.2);
        assert_eq!(defaults.shadow.csm.caster_padding, 150.0);
        assert_eq!(defaults.shadow.contact.step_count, 60);
        assert!(defaults.shadow.contact.enabled);
        assert_eq!(
            defaults.ao,
            AoSettings {
                enabled: true,
                slices: 3,
                steps_per_slice: 3,
                radius: 0.7285,
                falloff_range: 0.615,
                power: 2.2,
                sample_distribution_power: 2.0,
                thin_occluder_compensation: 0.0,
                depth_mip_offset: 3.3,
                denoise_blur_beta: 1.2,
                temporal: AoTemporalSettings { alpha: 0.05 },
            }
        );
    }
}
