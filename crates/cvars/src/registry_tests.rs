use glam::Vec3;

use super::*;
use crate::field::Choice;

const CVARS: &[CVar<Settings>] = &[
    CVar::new("a.enabled", "Enabled.", |s| &mut s.enabled),
    CVar::int("a.count", "Count.", 1..=8, |s| &mut s.count),
    CVar::int("a.limit", "Limit.", 30..=1000, |s| &mut s.limit),
    CVar::float("a.scale", "Scale.", 0.0..=2.0, |s| &mut s.scale),
    CVar::new("a.mode", "Mode.", |s| &mut s.mode),
    CVar::float("a.tint", "Tint.", 0.0..=1.0, |s| &mut s.tint),
];

const SCENE: &[CVar<Settings>] =
    &[CVar::float("env.level", "Level.", 0.0..=10.0, |s: &mut Settings| &mut s.level).scene()];

const NO_DOTS: &[CVar<Settings>] = &[CVar::new("nodots", "", |s| &mut s.enabled)];
const UPPERCASE: &[CVar<Settings>] = &[CVar::new("A.b", "", |s| &mut s.enabled)];
const EMPTY_SEGMENT: &[CVar<Settings>] = &[CVar::new("a..b", "", |s| &mut s.enabled)];
const DASH: &[CVar<Settings>] = &[CVar::new("a.b-c", "", |s| &mut s.enabled)];
const DUPLICATE: &[CVar<Settings>] =
    &[CVar::new("a.x", "", |s| &mut s.enabled), CVar::new("a.x", "", |s| &mut s.enabled)];
const BOOL_AS_INT: &[CVar<Settings>] = &[CVar::int("a.x", "", 0..=1, |s| &mut s.enabled)];

type ExpectedError = fn(&RegistryError) -> bool;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Fast,
    Slow,
}

impl Choice for Mode {
    const CHOICES: &'static [(&'static str, Self)] = &[("fast", Mode::Fast), ("slow", Mode::Slow)];
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    enabled: bool,
    count: u32,
    limit: Option<u32>,
    scale: f32,
    mode: Mode,
    tint: Vec3,
    level: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            count: 1,
            limit: None,
            scale: 1.0,
            mode: Mode::Fast,
            tint: Vec3::ONE,
            level: 1.0,
        }
    }
}

fn registry() -> Registry<Settings> {
    match Registry::new(
        Settings::default(),
        [Section::new(CVARS, |s| s), Section::new(SCENE, |s| s)],
    ) {
        Ok(registry) => registry,
        Err(error) => panic!("test table is invalid: {error}"),
    }
}

fn source(registry: &Registry<Settings>, name: &str) -> Option<Source> {
    registry.entries().into_iter().find(|entry| entry.name == name).map(|entry| entry.source)
}

#[test]
fn invalid_batch_applies_nothing() {
    let cases = [
        ("a.count", Value::Int(9)),
        ("a.limit", Value::Int(20)),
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
    assert_eq!(registry.settings().count, Settings::default().count);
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
fn optional_int_treats_zero_as_off() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::Session, [("a.limit", Value::Int(0))]), Ok(()));
    assert_eq!(registry.settings().limit, None);
    assert_eq!(registry.set(Layer::Session, [("a.limit", Value::Int(144))]), Ok(()));
    assert_eq!(registry.settings().limit, Some(144));
}

#[test]
fn float_accepts_whole_numbers() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::Session, [("a.scale", Value::Int(1))]), Ok(()));
    assert_eq!(registry.settings().scale, 1.0);
}

#[test]
fn registry_rejects_bad_tables() {
    let cases: [(&'static [CVar<Settings>], ExpectedError); 6] = [
        (NO_DOTS, |error| matches!(error, RegistryError::InvalidName("nodots"))),
        (UPPERCASE, |error| matches!(error, RegistryError::InvalidName("A.b"))),
        (EMPTY_SEGMENT, |error| matches!(error, RegistryError::InvalidName("a..b"))),
        (DASH, |error| matches!(error, RegistryError::InvalidName("a.b-c"))),
        (DUPLICATE, |error| matches!(error, RegistryError::DuplicateName("a.x"))),
        (BOOL_AS_INT, |error| matches!(error, RegistryError::InvalidDefault { name: "a.x", .. })),
    ];
    for (table, expected) in cases {
        match Registry::new(Settings::default(), [Section::new(table, |s| s)]) {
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
                assert_eq!(registry.settings().tint, Settings::default().tint, "{value:?}");
            }
        }
    }
}

#[test]
fn open_map_sets_scene_values_and_drops_scene_tweaks() {
    let mut registry = registry();
    let tweaks = [("env.level", Value::Float(2.0)), ("a.count", Value::Int(2))];
    assert_eq!(registry.set(Layer::User, tweaks.clone()), Ok(()));
    let tweaks = [("env.level", Value::Float(3.0)), ("a.count", Value::Int(3))];
    assert_eq!(registry.set(Layer::Session, tweaks), Ok(()));

    assert_eq!(registry.open_map([("env.level", Value::Float(5.0))]), Ok(()));
    assert_eq!(registry.settings().level, 5.0);
    assert_eq!(source(&registry, "env.level"), Some(Source::Map));
    assert_eq!(registry.settings().count, 3);
    assert_eq!(source(&registry, "a.count"), Some(Source::Session));

    assert_eq!(registry.set(Layer::User, [("env.level", Value::Float(7.0))]), Ok(()));
    assert_eq!(registry.settings().level, 7.0);
    assert_eq!(source(&registry, "env.level"), Some(Source::User));
}

#[test]
fn open_map_rejects_non_scene_names() {
    let mut registry = registry();
    assert_eq!(registry.set(Layer::User, [("env.level", Value::Float(2.0))]), Ok(()));
    let entries = registry.entries();
    let values = [("env.level", Value::Float(5.0)), ("a.count", Value::Int(4))];
    assert_eq!(registry.open_map(values), Err(SetError::NotScene("a.count".to_owned())));
    assert_eq!(registry.entries(), entries);
}

#[test]
fn open_map_rejects_an_unflagged_var() {
    const MIXED: &[CVar<Settings>] = &[
        CVar::float("env.level", "Level.", 0.0..=10.0, |s: &mut Settings| &mut s.level).scene(),
        CVar::float("env.other", "Other.", 0.0..=10.0, |s| &mut s.scale),
    ];
    let mut registry = match Registry::new(Settings::default(), [Section::new(MIXED, |s| s)]) {
        Ok(registry) => registry,
        Err(error) => panic!("test table is invalid: {error}"),
    };
    let entries = registry.entries();
    let values = [("env.level", Value::Float(5.0)), ("env.other", Value::Float(5.0))];
    assert_eq!(registry.open_map(values), Err(SetError::NotScene("env.other".to_owned())));
    assert_eq!(registry.entries(), entries);
}
