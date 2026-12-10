use glam::{Vec2, Vec3, Vec4};

use super::*;
use crate::{
    config::ScalabilityConfig,
    field::{Enumeration, Level},
};

fn cvars() -> Vec<CVar<Settings>> {
    vec![
        CVar::bool("a.enabled", "Enabled.", |s| &mut s.enabled),
        CVar::int("a.count", "Count.", 1..=8, |s| &mut s.count),
        CVar::float("a.scale", "Scale.", 0.0..=2.0, |s| &mut s.scale),
        CVar::enumeration("a.mode", "Mode.", |s| &mut s.mode),
        CVar::vec3("a.tint", "Tint.", 0.0..=1.0, |s| &mut s.tint),
        CVar::vec2("a.offset", "Offset.", 0.0..=1.0, |s| &mut s.offset),
        CVar::vec4("a.rect", "Rect.", 0.0..=1.0, |s| &mut s.rect),
        CVar::color("a.color", "Color.", |s| &mut s.color),
    ]
}

fn scene() -> Vec<CVar<Settings>> {
    vec![CVar::float("env.level", "Level.", 0.0..=10.0, |s: &mut Settings| &mut s.level).scene()]
}

fn scalability_cvars() -> Vec<CVar<Settings>> {
    vec![
        CVar::enumeration("sg.preset", "Preset.", |s| &mut s.preset),
        CVar::enumeration("sg.group", "Group.", |s| &mut s.group),
        CVar::enumeration("sg.second", "Second group.", |s| &mut s.second),
    ]
}

const DEFAULTS: &str = "a.enabled true
a.count 1
a.scale 1
a.mode fast
a.tint 1 1 1
a.offset 0.5 0.5
a.rect 0 0 1 1
a.color 1 0.5 0
env.level 1
";

const SCALABLE_DEFAULTS: &str = "sg.preset medium
sg.group medium
sg.second medium
a.enabled true
a.mode fast
a.tint 1 1 1
a.offset 0.5 0.5
a.rect 0 0 1 1
a.color 1 0.5 0
env.level 1
";

const GROUPS: &str = "[sg.group low]
a.count 2
[sg.group medium]
a.count 4
[sg.group high]
a.count 6
[sg.group ultra]
a.count 8
[sg.second low]
a.scale 0.5
[sg.second medium]
a.scale 1
[sg.second high]
a.scale 1.5
[sg.second ultra]
a.scale 2
";

const PRESETS: [&str; 4] =
    ["sg.group low\n", "sg.group medium\n", "sg.group high\n", "sg.group ultra\n"];

type ExpectedError = fn(&RegistryError) -> bool;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Mode {
    #[default]
    Fast,
    Slow,
}

impl Enumeration for Mode {
    const NAMES: &'static [(&'static str, Self)] = &[("fast", Mode::Fast), ("slow", Mode::Slow)];
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Settings {
    enabled: bool,
    count: u32,
    scale: f32,
    mode: Mode,
    tint: Vec3,
    offset: Vec2,
    rect: Vec4,
    color: Vec3,
    level: f32,
    preset: Level,
    group: Level,
    second: Level,
}

fn declared() -> Settings {
    Settings {
        enabled: true,
        count: 1,
        scale: 1.0,
        mode: Mode::Fast,
        tint: Vec3::ONE,
        offset: Vec2::new(0.5, 0.5),
        rect: Vec4::new(0.0, 0.0, 1.0, 1.0),
        color: Vec3::new(1.0, 0.5, 0.0),
        level: 1.0,
        preset: Level::Medium,
        group: Level::Medium,
        second: Level::Medium,
    }
}

#[derive(Clone)]
struct Files {
    defaults: String,
    groups: String,
    presets: [String; 4],
}

impl Files {
    fn valid() -> Self {
        Self {
            defaults: SCALABLE_DEFAULTS.to_owned(),
            groups: GROUPS.to_owned(),
            presets: PRESETS.map(String::from),
        }
    }

    fn changed(change: impl FnOnce(&mut Self)) -> Self {
        let mut files = Self::valid();
        change(&mut files);
        files
    }

    fn build(&self) -> Result<Registry<Settings>, RegistryError> {
        let [low, medium, high, ultra] = &self.presets;
        let config = Config {
            defaults: &self.defaults,
            scalability: Some(ScalabilityConfig {
                groups: &self.groups,
                presets: [low, medium, high, ultra],
            }),
        };
        Registry::new(
            [
                Section::new(scalability_cvars(), |s| s),
                Section::new(cvars(), |s| s),
                Section::new(scene(), |s| s),
            ],
            &config,
        )
    }
}

fn registry() -> Registry<Settings> {
    build([Section::new(cvars(), |s| s), Section::new(scene(), |s| s)], DEFAULTS)
}

fn loaded() -> Registry<Settings> {
    match Files::valid().build() {
        Ok(registry) => registry,
        Err(error) => panic!("test files are invalid: {error}"),
    }
}

fn build(
    sections: impl IntoIterator<Item = Section<Settings>>,
    defaults: &str,
) -> Registry<Settings> {
    match Registry::new(sections, &Config { defaults, scalability: None }) {
        Ok(registry) => registry,
        Err(error) => panic!("test table is invalid: {error}"),
    }
}

fn source(registry: &Registry<Settings>, name: &str) -> Option<Source> {
    registry.entries().into_iter().find(|entry| entry.name == name).map(|entry| entry.source)
}

#[test]
fn config_defaults_overwrite_the_seed() {
    let registry = registry();
    assert_eq!(*registry.settings(), declared());
    assert_eq!(*registry.defaults(), declared());
    let registry = loaded();
    let scaled = Settings { count: 4, ..declared() };
    assert_eq!(*registry.settings(), scaled);
    assert_eq!(*registry.defaults(), scaled);
}

#[test]
fn entries_report_the_declared_kind() {
    let registry = registry();
    let entries = registry.entries();
    let kind = |name: &str| entries.iter().find(|entry| entry.name == name).map(|e| e.kind.clone());
    assert_eq!(kind("a.tint"), Some(Kind::Vec3));
    assert_eq!(kind("a.color"), Some(Kind::Color));
    assert_eq!(kind("a.offset"), Some(Kind::Vec2));
    assert_eq!(kind("a.rect"), Some(Kind::Vec4));
    assert_eq!(kind("a.mode"), Some(Kind::Enumeration(vec!["fast", "slow"])));
}

#[test]
fn invalid_batch_applies_nothing() {
    let cases = [
        ("a.count", Value::Int(9)),
        ("a.scale", Value::Float(f64::NAN)),
        ("a.mode", Value::Text("medium".to_owned())),
        ("a.enabled", Value::Int(1)),
        ("a.unknown", Value::Bool(true)),
    ];
    for (name, value) in cases {
        let mut registry = registry();
        let settings = *registry.settings();
        let entries = registry.entries();
        let batch = [("a.enabled", Value::Bool(false)), (name, value)];
        assert!(registry.set(Layer::Session, batch).is_err(), "{name} was accepted");
        assert_eq!(*registry.settings(), settings, "{name} changed the settings");
        assert_eq!(registry.entries(), entries, "{name} changed the entries");
    }
}

#[test]
fn session_overrides_user_until_cleared() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::User, [("a.count", Value::Int(2))]), Ok(()));
    assert_eq!(registry.set(Layer::Session, [("a.count", Value::Int(3))]), Ok(()));
    assert_eq!(registry.settings().count, 3);
    assert_eq!(source(&registry, "a.count"), Some(Source::Session));

    assert_eq!(registry.clear(Layer::Session), Ok(()));
    assert_eq!(registry.settings().count, 2);
    assert_eq!(source(&registry, "a.count"), Some(Source::User));

    assert_eq!(registry.clear(Layer::User), Ok(()));
    assert_eq!(registry.settings().count, registry.defaults().count);
    assert_eq!(source(&registry, "a.count"), Some(Source::Default));
}

#[test]
fn user_write_clears_session_value() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::Session, [("a.count", Value::Int(3))]), Ok(()));
    assert_eq!(registry.set(Layer::User, [("a.count", Value::Int(4))]), Ok(()));
    assert_eq!(registry.settings().count, 4);
    assert_eq!(source(&registry, "a.count"), Some(Source::User));
}

#[test]
fn restored_layer_matches_saved_layer() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::Session, [("a.count", Value::Int(3))]), Ok(()));
    let settings = *registry.settings();
    let entries = registry.entries();
    let saved = registry.layer(Layer::Session);

    let changes = [("a.scale", Value::Float(0.5)), ("a.mode", Value::Text("slow".to_owned()))];
    assert_eq!(registry.set(Layer::Session, changes), Ok(()));
    assert_ne!(*registry.settings(), settings);

    assert_eq!(registry.restore(Layer::Session, saved), Ok(()));
    assert_eq!(*registry.settings(), settings);
    assert_eq!(registry.entries(), entries);
}

#[test]
fn set_changed_writes_only_changed_variables() {
    let mut registry = registry();
    let edited = Settings { scale: 1.5, ..*registry.settings() };
    assert_eq!(registry.set_changed(Layer::User, &edited), Ok(()));
    assert_eq!(*registry.settings(), edited);
    for entry in registry.entries() {
        let expected = if entry.name == "a.scale" { Source::User } else { Source::Default };
        assert_eq!(entry.source, expected, "{}", entry.name);
    }
}

#[test]
fn float_accepts_whole_numbers() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::Session, [("a.scale", Value::Int(1))]), Ok(()));
    assert_eq!(registry.settings().scale, 1.0);
}

#[test]
fn registry_rejects_bad_tables() {
    fn named(name: &'static str) -> Vec<CVar<Settings>> {
        vec![CVar::bool(name, "", |s| &mut s.enabled)]
    }
    let cases: [(Vec<CVar<Settings>>, ExpectedError); 5] = [
        (named("nodots"), |error| matches!(error, RegistryError::InvalidName("nodots"))),
        (named("A.b"), |error| matches!(error, RegistryError::InvalidName("A.b"))),
        (named("a..b"), |error| matches!(error, RegistryError::InvalidName("a..b"))),
        (named("a.b-c"), |error| matches!(error, RegistryError::InvalidName("a.b-c"))),
        (
            vec![
                CVar::bool("a.x", "", |s| &mut s.enabled),
                CVar::bool("a.x", "", |s| &mut s.enabled),
            ],
            |error| matches!(error, RegistryError::DuplicateName("a.x")),
        ),
    ];
    for (table, expected) in cases {
        match Registry::new(
            [Section::new(table, |s| s)],
            &Config { defaults: "", scalability: None },
        ) {
            Ok(_) => panic!("a bad table was accepted"),
            Err(error) => assert!(expected(&error), "unexpected error: {error}"),
        }
    }
}

#[test]
fn vec3_field_validates_each_component() {
    let cases = [
        (Value::Vec3([0.0, 0.5, 1.0]), Ok(Vec3::new(0.0, 0.5, 1.0))),
        (Value::Vec3([0.0, 1.5, 1.0]), Err(ValueError::OutOfRange { min: 0.0, max: 1.0 })),
        (Value::Vec3([-0.5, 0.5, 0.5]), Err(ValueError::OutOfRange { min: 0.0, max: 1.0 })),
        (Value::Vec3([0.5, f64::NAN, 0.5]), Err(ValueError::NotFinite)),
        (Value::Vec3([0.5, 0.5, f64::INFINITY]), Err(ValueError::NotFinite)),
        (Value::Float(0.5), Err(ValueError::WrongType("three numbers"))),
    ];
    for (value, expected) in cases {
        let mut registry = registry();
        let result = registry.set(Layer::Session, [("a.tint", value.clone())]);
        match expected {
            Ok(tint) => {
                assert_eq!(result, Ok(()), "{value:?}");
                assert_eq!(registry.settings().tint, tint, "{value:?}");
            }
            Err(error) => {
                assert_eq!(result, Err(SetError::Invalid { name: "a.tint", error }), "{value:?}");
                assert_eq!(registry.settings().tint, registry.defaults().tint, "{value:?}");
            }
        }
    }
}

#[test]
fn vec2_and_vec4_fields_validate_each_component() {
    let cases = [
        ("a.offset", Value::Vec2([0.0, 1.0]), Ok(())),
        ("a.offset", Value::Vec2([0.0, 1.5]), Err(ValueError::OutOfRange { min: 0.0, max: 1.0 })),
        ("a.offset", Value::Vec2([f64::NAN, 0.5]), Err(ValueError::NotFinite)),
        ("a.offset", Value::Vec3([0.0, 0.5, 0.5]), Err(ValueError::WrongType("two numbers"))),
        ("a.rect", Value::Vec4([0.0, 0.25, 0.5, 1.0]), Ok(())),
        (
            "a.rect",
            Value::Vec4([0.0, 0.25, 0.5, -1.0]),
            Err(ValueError::OutOfRange { min: 0.0, max: 1.0 }),
        ),
        ("a.rect", Value::Vec4([0.0, f64::INFINITY, 0.5, 1.0]), Err(ValueError::NotFinite)),
        ("a.rect", Value::Vec2([0.0, 0.5]), Err(ValueError::WrongType("four numbers"))),
    ];
    for (name, value, expected) in cases {
        let mut registry = registry();
        let result = registry.set(Layer::Session, [(name, value.clone())]);
        match expected {
            Ok(()) => assert_eq!(result, Ok(()), "{name} {value:?}"),
            Err(error) => {
                assert_eq!(result, Err(SetError::Invalid { name, error }));
                assert_eq!(*registry.settings(), declared(), "{name} {value:?}");
            }
        }
    }
}

#[test]
fn open_scene_sets_scene_values_and_drops_scene_tweaks() {
    let mut registry = registry();
    let tweaks = [("env.level", Value::Float(2.0)), ("a.count", Value::Int(2))];
    assert_eq!(registry.set(Layer::User, tweaks.clone()), Ok(()));
    let tweaks = [("env.level", Value::Float(3.0)), ("a.count", Value::Int(3))];
    assert_eq!(registry.set(Layer::Session, tweaks), Ok(()));

    assert_eq!(registry.open_scene([("env.level", Value::Float(5.0))]), Ok(()));
    assert_eq!(registry.settings().level, 5.0);
    assert_eq!(source(&registry, "env.level"), Some(Source::Scene));
    assert_eq!(registry.settings().count, 3);
    assert_eq!(source(&registry, "a.count"), Some(Source::Session));

    assert_eq!(registry.set(Layer::User, [("env.level", Value::Float(7.0))]), Ok(()));
    assert_eq!(registry.settings().level, 7.0);
    assert_eq!(source(&registry, "env.level"), Some(Source::User));
}

#[test]
fn open_scene_rejects_non_scene_names() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::User, [("env.level", Value::Float(2.0))]), Ok(()));
    let entries = registry.entries();
    let values = [("env.level", Value::Float(5.0)), ("a.count", Value::Int(4))];
    assert_eq!(registry.open_scene(values), Err(SetError::NotScene("a.count".to_owned())));
    assert_eq!(registry.entries(), entries);
}

#[test]
fn open_scene_rejects_an_unflagged_var() {
    let mixed = vec![
        CVar::float("env.level", "Level.", 0.0..=10.0, |s: &mut Settings| &mut s.level).scene(),
        CVar::float("env.other", "Other.", 0.0..=10.0, |s| &mut s.scale),
    ];
    let mut registry = build([Section::new(mixed, |s| s)], "env.level 1\nenv.other 1\n");
    let entries = registry.entries();
    let values = [("env.level", Value::Float(5.0)), ("env.other", Value::Float(5.0))];
    assert_eq!(registry.open_scene(values), Err(SetError::NotScene("env.other".to_owned())));
    assert_eq!(registry.entries(), entries);
}

#[test]
fn scalability_follows_preset_and_groups_until_overridden() {
    let mut registry = loaded();
    let count = |registry: &Registry<Settings>| registry.settings().count;
    assert_eq!(count(&registry), 4);
    assert_eq!(registry.settings().scale, 1.0);
    assert_eq!(source(&registry, "a.count"), Some(Source::Scalability));
    assert_eq!(source(&registry, "sg.preset"), Some(Source::Default));
    assert_eq!(source(&registry, "sg.group"), Some(Source::Scalability));
    assert_eq!(registry.defaults().count, 4);

    assert_eq!(registry.set(Layer::User, [("sg.preset", Value::Text("ultra".to_owned()))]), Ok(()));
    assert_eq!(count(&registry), 8);
    assert_eq!(registry.settings().group, Level::Ultra);
    assert_eq!(registry.settings().second, Level::Medium);

    assert_eq!(registry.set(Layer::Session, [("sg.group", Value::Text("low".to_owned()))]), Ok(()));
    assert_eq!(count(&registry), 2);

    assert_eq!(registry.set(Layer::User, [("a.count", Value::Int(5))]), Ok(()));
    assert_eq!(count(&registry), 5);
    assert_eq!(source(&registry, "a.count"), Some(Source::User));

    assert_eq!(registry.clear(Layer::Session), Ok(()));
    assert_eq!(registry.clear(Layer::User), Ok(()));
    assert_eq!(count(&registry), 4);
    assert_eq!(source(&registry, "a.count"), Some(Source::Scalability));
}

#[test]
fn preset_direct_value_beats_group_section() {
    let files = Files::changed(|files| {
        files.presets[1] = "sg.group high\na.count 3\n".to_owned();
    });
    let registry = match files.build() {
        Ok(registry) => registry,
        Err(error) => panic!("test files are invalid: {error}"),
    };
    assert_eq!(registry.settings().count, 3);
    assert_eq!(registry.settings().group, Level::High);
}

#[test]
fn registry_without_a_preset_variable_rejects_scalability_files() {
    let [low, medium, high, ultra] = PRESETS;
    let config = Config {
        defaults: DEFAULTS,
        scalability: Some(ScalabilityConfig {
            groups: GROUPS,
            presets: [low, medium, high, ultra],
        }),
    };
    let result =
        Registry::new([Section::new(cvars(), |s| s), Section::new(scene(), |s| s)], &config);
    assert_eq!(result.err(), Some(RegistryError::Config(ConfigError::MissingPreset)));
}

#[test]
fn config_rejects_bad_files() {
    let with_entry = |entry: &str| GROUPS.replace("a.count 4\n", &format!("a.count 4\n{entry}\n"));
    let defaults = |change: &dyn Fn(&str) -> String| {
        Files::changed(|files| files.defaults = change(SCALABLE_DEFAULTS))
    };
    let groups = |text: String| Files::changed(|files| files.groups = text);
    let medium_preset = |text: &str| Files::changed(|files| files.presets[1] = text.to_owned());
    let defaults_file = "defaults.cfg";
    let groups_file = "scalability.cfg";
    let preset_file = "presets/medium.cfg";
    let cases: Vec<(&str, Files, ConfigError)> = vec![
        (
            "section in defaults",
            defaults(&|text| format!("{text}[a b]\n")),
            ConfigError::Syntax {
                file: defaults_file,
                line: 11,
                reason: "defaults can't have sections".to_owned(),
            },
        ),
        (
            "unknown name in defaults",
            defaults(&|text| format!("{text}a.nope 1\n")),
            ConfigError::UnknownName { file: defaults_file, line: 11, name: "a.nope".to_owned() },
        ),
        (
            "wrong type in defaults",
            defaults(&|text| text.replace("a.enabled true", "a.enabled maybe")),
            ConfigError::Invalid {
                file: defaults_file,
                line: 4,
                name: "a.enabled",
                error: ValueError::WrongType("true or false"),
            },
        ),
        (
            "out of range in defaults",
            defaults(&|text| text.replace("env.level 1", "env.level 11")),
            ConfigError::Invalid {
                file: defaults_file,
                line: 10,
                name: "env.level",
                error: ValueError::OutOfRange { min: 0.0, max: 10.0 },
            },
        ),
        (
            "repeated name in defaults",
            defaults(&|text| format!("{text}a.enabled false\n")),
            ConfigError::DuplicateDefault {
                file: defaults_file,
                line: 11,
                name: "a.enabled".to_owned(),
            },
        ),
        (
            "ungrouped variable without a default",
            defaults(&|text| text.replace("a.mode fast\n", "")),
            ConfigError::MissingDefault { name: "a.mode" },
        ),
        (
            "group variable without a default",
            defaults(&|text| text.replace("sg.group medium\n", "")),
            ConfigError::MissingDefault { name: "sg.group" },
        ),
        (
            "preset variable without a default",
            defaults(&|text| text.replace("sg.preset medium\n", "")),
            ConfigError::MissingDefault { name: "sg.preset" },
        ),
        (
            "grouped variable also in defaults",
            defaults(&|text| format!("{text}a.count 1\n")),
            ConfigError::DuplicateDefault {
                file: groups_file,
                line: 2,
                name: "a.count".to_owned(),
            },
        ),
        (
            "variable set by two groups",
            groups(GROUPS.replace("a.scale 0.5", "a.count 3")),
            ConfigError::DuplicateDefault {
                file: groups_file,
                line: 10,
                name: "a.count".to_owned(),
            },
        ),
        (
            "repeated name in a group section",
            groups(with_entry("a.count 4")),
            ConfigError::DuplicateDefault {
                file: groups_file,
                line: 5,
                name: "a.count".to_owned(),
            },
        ),
        (
            "levels set different variables",
            groups(GROUPS.replace("[sg.group high]\na.count 6\n", "[sg.group high]\n")),
            ConfigError::InconsistentGroup {
                file: groups_file,
                line: 5,
                group: "sg.group".to_owned(),
                level: "high",
            },
        ),
        (
            "oversized groups",
            groups("x".repeat(70_000)),
            ConfigError::Syntax {
                file: groups_file,
                line: 1,
                reason: "the file is longer than 65536 bytes".to_owned(),
            },
        ),
        (
            "entry outside a section",
            groups("a.count 2\n".to_owned()),
            ConfigError::Syntax {
                file: groups_file,
                line: 1,
                reason: "the entry is outside any section".to_owned(),
            },
        ),
        (
            "unknown group",
            groups("[sg.nope low]\n".to_owned()),
            ConfigError::UnknownGroup {
                file: groups_file,
                line: 1,
                header: "sg.nope low".to_owned(),
            },
        ),
        (
            "unknown level",
            groups("[sg.group extreme]\n".to_owned()),
            ConfigError::UnknownGroup {
                file: groups_file,
                line: 1,
                header: "sg.group extreme".to_owned(),
            },
        ),
        (
            "missing level",
            groups(GROUPS.replace("[sg.group ultra]\na.count 8\n", "")),
            ConfigError::MissingLevel {
                file: groups_file,
                group: "sg.group".to_owned(),
                level: "ultra",
            },
        ),
        (
            "no sections at all",
            groups(String::new()),
            ConfigError::MissingLevel {
                file: groups_file,
                group: "sg.group".to_owned(),
                level: "low",
            },
        ),
        (
            "duplicate section",
            groups(format!("{GROUPS}[sg.group low]\n")),
            ConfigError::DuplicateSection {
                file: groups_file,
                line: 17,
                group: "sg.group".to_owned(),
                level: "low",
            },
        ),
        (
            "unknown name in a group",
            groups(with_entry("a.nope 1")),
            ConfigError::UnknownName { file: groups_file, line: 5, name: "a.nope".to_owned() },
        ),
        (
            "invalid value in a group",
            groups(with_entry("a.mode warp")),
            ConfigError::Invalid {
                file: groups_file,
                line: 5,
                name: "a.mode",
                error: ValueError::UnknownName(vec!["fast", "slow"]),
            },
        ),
        (
            "nested group",
            groups(with_entry("sg.group low")),
            ConfigError::NestedScalability { file: groups_file, line: 5, name: "sg.group" },
        ),
        (
            "scene variable in a group",
            groups(with_entry("env.level 2")),
            ConfigError::SceneVariable { file: groups_file, line: 5, name: "env.level" },
        ),
        (
            "version line in a preset",
            medium_preset("version 1\n"),
            ConfigError::UnknownName { file: preset_file, line: 1, name: "version".to_owned() },
        ),
        (
            "section in a preset",
            medium_preset("[a b]\n"),
            ConfigError::Syntax {
                file: preset_file,
                line: 1,
                reason: "a preset can't have sections".to_owned(),
            },
        ),
        (
            "preset sets the preset",
            medium_preset("sg.preset low\n"),
            ConfigError::NestedScalability { file: preset_file, line: 1, name: "sg.preset" },
        ),
        (
            "scene variable in a preset",
            medium_preset("env.level 2\n"),
            ConfigError::SceneVariable { file: preset_file, line: 1, name: "env.level" },
        ),
        (
            "invalid value in a preset",
            medium_preset("a.count 99\n"),
            ConfigError::Invalid {
                file: preset_file,
                line: 1,
                name: "a.count",
                error: ValueError::OutOfRange { min: 1.0, max: 8.0 },
            },
        ),
        (
            "repeated name in a preset",
            medium_preset("a.count 3\na.count 4\n"),
            ConfigError::DuplicateDefault {
                file: preset_file,
                line: 2,
                name: "a.count".to_owned(),
            },
        ),
    ];
    for (name, files, expected) in cases {
        assert_eq!(files.build().err(), Some(RegistryError::Config(expected)), "{name}");
    }
}

#[test]
fn set_text_parses_values_for_the_layer() {
    let mut registry = registry();
    let batch = [("a.count", "3"), ("a.tint", " 1  0.5 0 "), ("a.mode", "slow")];
    assert_eq!(registry.set_text(Layer::Session, batch), Ok(()));
    assert_eq!(registry.settings().count, 3);
    assert_eq!(registry.settings().tint, Vec3::new(1.0, 0.5, 0.0));
    assert_eq!(registry.settings().mode, Mode::Slow);
    assert_eq!(source(&registry, "a.count"), Some(Source::Session));

    assert_eq!(registry.set_text(Layer::User, [("a.scale", String::from("0.5"))]), Ok(()));
    assert_eq!(source(&registry, "a.scale"), Some(Source::User));
}

#[test]
fn invalid_text_batch_applies_nothing() {
    let cases = [
        ("a.nope", "1", SetError::UnknownName("a.nope".to_owned())),
        (
            "a.enabled",
            "maybe",
            SetError::Invalid { name: "a.enabled", error: ValueError::WrongType("true or false") },
        ),
        (
            "a.count",
            "9",
            SetError::Invalid {
                name: "a.count",
                error: ValueError::OutOfRange { min: 1.0, max: 8.0 },
            },
        ),
        (
            "a.mode",
            "warp",
            SetError::Invalid {
                name: "a.mode",
                error: ValueError::UnknownName(vec!["fast", "slow"]),
            },
        ),
        (
            "a.tint",
            "1 0.5",
            SetError::Invalid { name: "a.tint", error: ValueError::WrongType("three numbers") },
        ),
    ];
    for (name, text, expected) in cases {
        let mut registry = registry();
        let entries = registry.entries();
        let revision = registry.user_revision();
        let batch = [("a.scale", "0.5"), (name, text)];
        assert_eq!(registry.set_text(Layer::User, batch), Err(expected), "{name}");
        assert_eq!(registry.entries(), entries, "{name}");
        assert_eq!(registry.user_revision(), revision, "{name}");
    }
}

#[test]
fn load_user_applies_good_lines_and_reports_each_bad_one() {
    let text = "a.count 3
a.scale
[a b]
a.nope 1
env.level 2
a.count 99
a.enabled maybe
a.mode slow
";
    let mut registry = registry();
    let issues = registry.load_user(text);
    let lines: Vec<usize> = issues.iter().map(|issue| issue.line).collect();
    assert_eq!(lines, [2, 3, 4, 5, 6, 7]);
    let reason = |index: usize| issues.get(index).map(|issue| issue.reason.as_str());
    assert!(reason(2).is_some_and(|reason| reason.contains("a.nope")), "{issues:?}");
    assert!(reason(3).is_some_and(|reason| reason.contains("env.level")), "{issues:?}");
    assert!(reason(4).is_some_and(|reason| reason.contains("a.count")), "{issues:?}");
    assert!(reason(5).is_some_and(|reason| reason.contains("a.enabled")), "{issues:?}");
    let expected = Settings { count: 3, mode: Mode::Slow, ..declared() };
    assert_eq!(*registry.settings(), expected);
    assert_eq!(source(&registry, "a.count"), Some(Source::User));
    assert_eq!(source(&registry, "env.level"), Some(Source::Default));
}

#[test]
fn load_user_stops_at_the_entry_cap() {
    let text = format!("{}a.scale 1.5\nbad\n", "a.count 2\n".repeat(MAX_LINES));
    let mut registry = registry();
    let issues = registry.load_user(&text);
    let lines: Vec<usize> = issues.iter().map(|issue| issue.line).collect();
    assert_eq!(lines, [MAX_LINES + 1]);
    assert_eq!(registry.settings().count, 2);
    assert_eq!(registry.settings().scale, declared().scale);
}

#[test]
fn load_user_rejects_an_oversized_file() {
    let text = format!("a.count 2\n# {}", "x".repeat(MAX_BYTES));
    let mut registry = registry();
    let issues = registry.load_user(&text);
    assert_eq!(issues.len(), 1);
    assert_eq!(issues.first().map(|issue| issue.line), Some(1));
    assert_eq!(*registry.settings(), declared());
    assert_eq!(registry.user_revision(), 0);
}

#[test]
fn user_cfg_reloads_into_the_same_user_values() {
    let mut registry = registry();
    let values = [
        ("a.enabled", Value::Bool(false)),
        ("a.count", Value::Int(5)),
        ("a.scale", Value::Float(0.1)),
        ("a.mode", Value::Text("slow".to_owned())),
        ("a.tint", Value::Vec3([0.1, 0.2, 0.3])),
        ("a.offset", Value::Vec2([0.25, 0.75])),
        ("a.rect", Value::Vec4([0.0, 0.1, 0.2, 1.0])),
        ("a.color", Value::Vec3([1.0, 0.0, 0.5])),
        ("env.level", Value::Float(4.0)),
    ];
    assert_eq!(registry.set(Layer::User, values), Ok(()));
    let text = registry.user_cfg();
    assert_eq!(
        text,
        "a.enabled false
a.count 5
a.scale 0.1
a.mode slow
a.tint 0.1 0.2 0.3
a.offset 0.25 0.75
a.rect 0 0.1 0.2 1
a.color 1 0 0.5
"
    );

    let mut reloaded = self::registry();
    assert_eq!(reloaded.load_user(&text), Vec::new());
    assert_eq!(reloaded.user_cfg(), text);
    let expected = Settings { level: declared().level, ..*registry.settings() };
    assert_eq!(*reloaded.settings(), expected);
}

#[test]
fn user_cfg_writes_single_precision_values_in_their_short_form() {
    let mut registry = registry();
    let edited = Settings {
        scale: 0.1,
        tint: Vec3::new(0.1, 0.2, 0.3),
        offset: Vec2::new(0.7, 0.25),
        ..*registry.settings()
    };
    assert_eq!(registry.set_changed(Layer::User, &edited), Ok(()));
    let text = registry.user_cfg();
    assert_eq!(
        text,
        "a.scale 0.1
a.tint 0.1 0.2 0.3
a.offset 0.7 0.25
"
    );

    let mut reloaded = self::registry();
    assert_eq!(reloaded.load_user(&text), Vec::new());
    assert_eq!(*reloaded.settings(), edited);
}

#[test]
fn user_cfg_is_empty_without_user_values() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::Session, [("a.count", Value::Int(3))]), Ok(()));
    assert_eq!(registry.user_cfg(), "");
}

#[test]
fn user_revision_changes_only_with_saved_user_values() {
    let mut registry = registry();
    assert_eq!(registry.user_revision(), 0);

    assert_eq!(registry.set(Layer::User, [("a.count", Value::Int(2))]), Ok(()));
    assert_eq!(registry.user_revision(), 1);
    assert_eq!(registry.set(Layer::User, [("a.count", Value::Int(2))]), Ok(()));
    assert_eq!(registry.user_revision(), 1);

    assert_eq!(registry.set(Layer::Session, [("a.count", Value::Int(3))]), Ok(()));
    assert_eq!(registry.set(Layer::User, [("env.level", Value::Float(4.0))]), Ok(()));
    assert_eq!(registry.open_scene([("env.level", Value::Float(5.0))]), Ok(()));
    assert!(registry.set(Layer::User, [("a.count", Value::Int(99))]).is_err());
    assert_eq!(registry.user_revision(), 1);

    assert_eq!(registry.set(Layer::User, [("a.count", Value::Int(4))]), Ok(()));
    assert_eq!(registry.user_revision(), 2);

    assert_eq!(registry.clear(Layer::Session), Ok(()));
    assert_eq!(registry.user_revision(), 2);
    assert_eq!(registry.clear(Layer::User), Ok(()));
    assert_eq!(registry.user_revision(), 3);
    assert_eq!(registry.clear(Layer::User), Ok(()));
    assert_eq!(registry.user_revision(), 3);
}
