use std::mem;

use thiserror::Error;

use crate::{
    cfg::{self, CfgError, CfgLine},
    field::{Enumeration, Field, Level, Range, Value, ValueError, parse_value},
    registry::{Layers, SetError, Var},
};

const DEFAULTS_FILE: &str = "defaults.cfg";
const GROUPS_FILE: &str = "scalability.cfg";
const GROUP_PREFIX: &str = "sg.";
const PRESET_NAME: &str = "sg.preset";

type Values = Vec<(usize, Value)>;

#[derive(Clone, Copy, Debug)]
pub struct Config<'a> {
    pub defaults: &'a str,
    pub scalability: Option<ScalabilityConfig<'a>>,
}

#[derive(Clone, Copy, Debug)]
pub struct ScalabilityConfig<'a> {
    pub groups: &'a str,
    pub presets: [&'a str; 4],
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum ConfigError {
    #[error("{file}:{line}: {reason}")]
    Syntax { file: &'static str, line: usize, reason: String },
    #[error("{file}:{line}: [{header}] isn't a registered group and level")]
    UnknownGroup { file: &'static str, line: usize, header: String },
    #[error("{file}: {group} has no section for {level}")]
    MissingLevel { file: &'static str, group: String, level: &'static str },
    #[error("{file}:{line}: {group} {level} appears twice")]
    DuplicateSection { file: &'static str, line: usize, group: String, level: &'static str },
    #[error("{file}:{line}: [{group} {level}] doesn't set the same variables as [{group} low]")]
    InconsistentGroup { file: &'static str, line: usize, group: String, level: &'static str },
    #[error("{file}:{line}: no variable is named \"{name}\"")]
    UnknownName { file: &'static str, line: usize, name: String },
    #[error("{file}:{line}: {name} has more than one default")]
    DuplicateDefault { file: &'static str, line: usize, name: String },
    #[error("{name} has no default in {DEFAULTS_FILE} or in a scalability group")]
    MissingDefault { name: &'static str },
    #[error("{file}:{line}: {name} {error}")]
    Invalid { file: &'static str, line: usize, name: &'static str, error: ValueError },
    #[error("{file}:{line}: {name} can't be set here")]
    NestedScalability { file: &'static str, line: usize, name: &'static str },
    #[error("{file}:{line}: {name} is a scene variable; only scenes set it")]
    SceneVariable { file: &'static str, line: usize, name: &'static str },
    #[error("no {PRESET_NAME} variable is registered")]
    MissingPreset,
    #[error(transparent)]
    Resolve(#[from] SetError),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Defaults,
    Groups,
    Presets,
}

#[derive(Clone, Debug, Default)]
struct PerLevel<V> {
    low: V,
    medium: V,
    high: V,
    ultra: V,
}

impl<V> PerLevel<V> {
    fn get(&self, level: Level) -> &V {
        match level {
            Level::Low => &self.low,
            Level::Medium => &self.medium,
            Level::High => &self.high,
            Level::Ultra => &self.ultra,
        }
    }

    fn get_mut(&mut self, level: Level) -> &mut V {
        match level {
            Level::Low => &mut self.low,
            Level::Medium => &mut self.medium,
            Level::High => &mut self.high,
            Level::Ultra => &mut self.ultra,
        }
    }
}

#[derive(Clone, Debug, Default)]
struct Found {
    line: usize,
    values: Values,
}

struct Pending {
    var: usize,
    found: PerLevel<Option<Found>>,
}

struct OpenSection {
    position: usize,
    level: Level,
    found: Found,
}

struct Group {
    var: usize,
    default: Level,
    levels: PerLevel<Values>,
}

pub(crate) struct Scalability {
    groups: Vec<Group>,
    presets: PerLevel<Values>,
    preset_var: usize,
    default_preset: Level,
}

pub(crate) fn load<T: Copy>(
    vars: &[Var<T>],
    seed: T,
    config: &Config<'_>,
) -> Result<(T, Option<Scalability>), ConfigError> {
    let mut checker = Checker { vars, scratch: seed };
    let mut covered = parse_defaults(&mut checker, config.defaults)?;
    let mut declared = checker.scratch;
    let scalability = match &config.scalability {
        Some(scalability) => {
            Some(Scalability::parse(&mut checker, declared, &covered, scalability)?)
        }
        None => None,
    };
    if let Some(scalability) = &scalability {
        for group in &scalability.groups {
            for (index, value) in group.levels.get(group.default) {
                write(vars, &mut declared, *index, value)?;
                if let Some(slot) = covered.get_mut(*index) {
                    *slot = true;
                }
            }
        }
    }
    if let Some((var, _)) = vars.iter().zip(&covered).find(|(_, covered)| !**covered) {
        return Err(ConfigError::MissingDefault { name: var.name });
    }
    Ok((declared, scalability))
}

impl Scalability {
    fn parse<T: Copy>(
        checker: &mut Checker<'_, T>,
        mut declared: T,
        covered: &[bool],
        config: &ScalabilityConfig<'_>,
    ) -> Result<Self, ConfigError> {
        let (preset_var, preset) = checker
            .vars
            .iter()
            .enumerate()
            .find(|(_, var)| var.name == PRESET_NAME)
            .ok_or(ConfigError::MissingPreset)?;
        let default_preset = default_level(preset, covered.get(preset_var), &mut declared)?;
        let groups = parse_groups(checker, declared, covered, config.groups)?;
        let [low, medium, high, ultra] = config.presets;
        let presets = PerLevel {
            low: parse_preset(checker, Level::Low, low)?,
            medium: parse_preset(checker, Level::Medium, medium)?,
            high: parse_preset(checker, Level::High, high)?,
            ultra: parse_preset(checker, Level::Ultra, ultra)?,
        };
        Ok(Self { groups, presets, preset_var, default_preset })
    }

    pub(crate) fn resolve<T>(
        &self,
        vars: &[Var<T>],
        layers: &[Layers],
    ) -> Result<Vec<Option<Value>>, SetError> {
        let mut scaled: Vec<Option<Value>> = vec![None; vars.len()];
        let preset = level_of(vars, layers, self.preset_var, None, self.default_preset)?;
        for (index, value) in self.presets.get(preset) {
            put(&mut scaled, *index, value);
        }
        let direct: Vec<bool> = scaled.iter().map(Option::is_some).collect();
        for group in &self.groups {
            let from_preset = scaled.get(group.var).and_then(Option::as_ref);
            let level = level_of(vars, layers, group.var, from_preset, group.default)?;
            for (index, value) in group.levels.get(level) {
                if !direct.get(*index).copied().unwrap_or(false) {
                    put(&mut scaled, *index, value);
                }
            }
        }
        Ok(scaled)
    }
}

struct Checker<'a, T> {
    vars: &'a [Var<T>],
    scratch: T,
}

impl<T: Copy> Checker<'_, T> {
    fn entry(
        &mut self,
        file: &'static str,
        line: usize,
        name: &str,
        text: &str,
        scope: Scope,
    ) -> Result<(usize, Value), ConfigError> {
        let (index, var) = self
            .vars
            .iter()
            .enumerate()
            .find(|(_, var)| var.name == name)
            .ok_or_else(|| ConfigError::UnknownName { file, line, name: name.to_owned() })?;
        if var.scene && scope != Scope::Defaults {
            return Err(ConfigError::SceneVariable { file, line, name: var.name });
        }
        let nested = match scope {
            Scope::Defaults => false,
            Scope::Groups => var.name.starts_with(GROUP_PREFIX),
            Scope::Presets => var.name == PRESET_NAME,
        };
        if nested {
            return Err(ConfigError::NestedScalability { file, line, name: var.name });
        }
        let invalid = |error| ConfigError::Invalid { file, line, name: var.name, error };
        let value = parse_value(&var.kind, text).map_err(invalid)?;
        (var.access)(&mut self.scratch).set(&value, &var.range).map_err(invalid)?;
        Ok((index, value))
    }
}

fn parse_defaults<T: Copy>(
    checker: &mut Checker<'_, T>,
    text: &str,
) -> Result<Vec<bool>, ConfigError> {
    let file = DEFAULTS_FILE;
    let mut covered = vec![false; checker.vars.len()];
    for line in cfg::parse(text).map_err(|error| syntax(file, &error))? {
        match line {
            CfgLine::Section { line, .. } => {
                return Err(ConfigError::Syntax {
                    file,
                    line,
                    reason: "defaults can't have sections".to_owned(),
                });
            }
            CfgLine::Entry { name, value, line } => {
                let (index, _) = checker.entry(file, line, name, value, Scope::Defaults)?;
                if let Some(slot) = covered.get_mut(index)
                    && mem::replace(slot, true)
                {
                    return Err(duplicate(file, line, name));
                }
            }
        }
    }
    Ok(covered)
}

fn parse_groups<T: Copy>(
    checker: &mut Checker<'_, T>,
    mut declared: T,
    covered: &[bool],
    text: &str,
) -> Result<Vec<Group>, ConfigError> {
    let file = GROUPS_FILE;
    let lines = cfg::parse(text).map_err(|error| syntax(file, &error))?;
    let level_kind = <Level as Field>::kind();
    let mut pending: Vec<Pending> = checker
        .vars
        .iter()
        .enumerate()
        .filter(|(_, var)| {
            var.name.starts_with(GROUP_PREFIX) && var.name != PRESET_NAME && var.kind == level_kind
        })
        .map(|(var, _)| Pending { var, found: PerLevel::default() })
        .collect();
    let mut owners: Vec<Option<usize>> = vec![None; checker.vars.len()];
    let mut open: Option<OpenSection> = None;
    for line in lines {
        match line {
            CfgLine::Section { first, second, line } => {
                finish_section(&mut pending, open.take());
                let unknown = || ConfigError::UnknownGroup {
                    file,
                    line,
                    header: format!("{first} {second}"),
                };
                let position = pending
                    .iter()
                    .position(|group| checker.vars.get(group.var).is_some_and(|v| v.name == first))
                    .ok_or_else(unknown)?;
                let level = level_named(second).ok_or_else(unknown)?;
                let taken =
                    pending.get(position).is_some_and(|group| group.found.get(level).is_some());
                if taken {
                    return Err(ConfigError::DuplicateSection {
                        file,
                        line,
                        group: first.to_owned(),
                        level: level.name(),
                    });
                }
                open = Some(OpenSection {
                    position,
                    level,
                    found: Found { line, values: Vec::new() },
                });
            }
            CfgLine::Entry { name, value, line } => {
                let Some(section) = open.as_mut() else {
                    return Err(ConfigError::Syntax {
                        file,
                        line,
                        reason: "the entry is outside any section".to_owned(),
                    });
                };
                let owner = pending.get(section.position).map(|group| group.var);
                let (index, value) = checker.entry(file, line, name, value, Scope::Groups)?;
                let claimed = owners.get(index).copied().flatten();
                let conflicts = covered.get(index).copied().unwrap_or(false)
                    || section.found.values.iter().any(|(seen, _)| *seen == index)
                    || claimed.is_some_and(|claimed| Some(claimed) != owner);
                if conflicts {
                    return Err(duplicate(file, line, name));
                }
                if let Some(slot) = owners.get_mut(index) {
                    *slot = owner;
                }
                section.found.values.push((index, value));
            }
        }
    }
    finish_section(&mut pending, open.take());
    let mut groups = Vec::with_capacity(pending.len());
    for Pending { var, mut found } in pending {
        let Some(group_var) = checker.vars.get(var) else {
            continue;
        };
        let mut complete: PerLevel<Found> = PerLevel::default();
        for level in Level::ALL {
            let Some(section) = found.get_mut(level).take() else {
                return Err(ConfigError::MissingLevel {
                    file,
                    group: group_var.name.to_owned(),
                    level: level.name(),
                });
            };
            *complete.get_mut(level) = section;
        }
        let reference = indices(&complete.low.values);
        for level in [Level::Medium, Level::High, Level::Ultra] {
            let section = complete.get(level);
            if indices(&section.values) != reference {
                return Err(ConfigError::InconsistentGroup {
                    file,
                    line: section.line,
                    group: group_var.name.to_owned(),
                    level: level.name(),
                });
            }
        }
        let default = default_level(group_var, covered.get(var), &mut declared)?;
        let PerLevel { low, medium, high, ultra } = complete;
        let levels = PerLevel {
            low: low.values,
            medium: medium.values,
            high: high.values,
            ultra: ultra.values,
        };
        groups.push(Group { var, default, levels });
    }
    Ok(groups)
}

fn parse_preset<T: Copy>(
    checker: &mut Checker<'_, T>,
    level: Level,
    text: &str,
) -> Result<Values, ConfigError> {
    let file = preset_file(level);
    let mut values: Values = Vec::new();
    for line in cfg::parse(text).map_err(|error| syntax(file, &error))? {
        match line {
            CfgLine::Section { line, .. } => {
                return Err(ConfigError::Syntax {
                    file,
                    line,
                    reason: "a preset can't have sections".to_owned(),
                });
            }
            CfgLine::Entry { name, value, line } => {
                let (index, value) = checker.entry(file, line, name, value, Scope::Presets)?;
                if values.iter().any(|(seen, _)| *seen == index) {
                    return Err(duplicate(file, line, name));
                }
                values.push((index, value));
            }
        }
    }
    Ok(values)
}

fn finish_section(pending: &mut [Pending], open: Option<OpenSection>) {
    if let Some(OpenSection { position, level, found }) = open
        && let Some(group) = pending.get_mut(position)
    {
        *group.found.get_mut(level) = Some(found);
    }
}

fn indices(values: &Values) -> Vec<usize> {
    let mut indices: Vec<usize> = values.iter().map(|(index, _)| *index).collect();
    indices.sort_unstable();
    indices
}

fn write<T>(
    vars: &[Var<T>],
    settings: &mut T,
    index: usize,
    value: &Value,
) -> Result<(), ConfigError> {
    let Some(var) = vars.get(index) else {
        return Ok(());
    };
    (var.access)(settings)
        .set(value, &var.range)
        .map_err(|error| ConfigError::Resolve(SetError::Invalid { name: var.name, error }))
}

fn default_level<T>(
    var: &Var<T>,
    covered: Option<&bool>,
    declared: &mut T,
) -> Result<Level, ConfigError> {
    if covered != Some(&true) {
        return Err(ConfigError::MissingDefault { name: var.name });
    }
    let value = (var.access)(declared).value();
    Ok(parse_level(var, &value)?)
}

fn level_of<T>(
    vars: &[Var<T>],
    layers: &[Layers],
    index: usize,
    from_preset: Option<&Value>,
    default: Level,
) -> Result<Level, SetError> {
    let Some(var) = vars.get(index) else {
        return Ok(default);
    };
    let layered =
        layers.get(index).and_then(|layers| layers.session.as_ref().or(layers.user.as_ref()));
    match layered.or(from_preset) {
        Some(value) => parse_level(var, value),
        None => Ok(default),
    }
}

fn parse_level<T>(var: &Var<T>, value: &Value) -> Result<Level, SetError> {
    let mut level = Level::default();
    level.set(value, &Range::Any).map_err(|error| SetError::Invalid { name: var.name, error })?;
    Ok(level)
}

fn put(scaled: &mut [Option<Value>], index: usize, value: &Value) {
    if let Some(slot) = scaled.get_mut(index) {
        *slot = Some(value.clone());
    }
}

fn syntax(file: &'static str, error: &CfgError) -> ConfigError {
    ConfigError::Syntax { file, line: error.line, reason: error.reason.to_string() }
}

fn duplicate(file: &'static str, line: usize, name: &str) -> ConfigError {
    ConfigError::DuplicateDefault { file, line, name: name.to_owned() }
}

fn level_named(name: &str) -> Option<Level> {
    Level::NAMES.iter().find(|(candidate, _)| *candidate == name).map(|(_, level)| *level)
}

fn preset_file(level: Level) -> &'static str {
    match level {
        Level::Low => "presets/low.cfg",
        Level::Medium => "presets/medium.cfg",
        Level::High => "presets/high.cfg",
        Level::Ultra => "presets/ultra.cfg",
    }
}
