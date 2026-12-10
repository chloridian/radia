use std::ops::RangeInclusive;

use glam::{Vec2, Vec3, Vec4};
use thiserror::Error;

use crate::{
    cfg::{self, CfgLine, CfgReason, MAX_BYTES, MAX_LINES},
    config::{self, Config, ConfigError, Scalability},
    field::{Enumeration, Field, Kind, Range, Value, ValueError, parse_value},
};

pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_HELP_BYTES: usize = 256;

type Access<T> = Box<dyn for<'a> Fn(&'a mut T) -> &'a mut dyn Field>;

pub struct CVar<S: 'static> {
    name: &'static str,
    help: &'static str,
    kind: Kind,
    range: Range,
    scene: bool,
    field: Access<S>,
}

impl<S: 'static> CVar<S> {
    pub fn bool(
        name: &'static str,
        help: &'static str,
        field: for<'a> fn(&'a mut S) -> &'a mut bool,
    ) -> Self {
        Self::typed(name, help, Range::Any, bool::kind(), field)
    }

    pub fn int(
        name: &'static str,
        help: &'static str,
        range: RangeInclusive<i64>,
        field: for<'a> fn(&'a mut S) -> &'a mut u32,
    ) -> Self {
        Self::typed(name, help, Range::Int(range), u32::kind(), field)
    }

    pub fn float(
        name: &'static str,
        help: &'static str,
        range: RangeInclusive<f64>,
        field: for<'a> fn(&'a mut S) -> &'a mut f32,
    ) -> Self {
        Self::typed(name, help, Range::Float(range), f32::kind(), field)
    }

    pub fn vec2(
        name: &'static str,
        help: &'static str,
        range: RangeInclusive<f64>,
        field: for<'a> fn(&'a mut S) -> &'a mut Vec2,
    ) -> Self {
        Self::typed(name, help, Range::Float(range), Vec2::kind(), field)
    }

    pub fn vec3(
        name: &'static str,
        help: &'static str,
        range: RangeInclusive<f64>,
        field: for<'a> fn(&'a mut S) -> &'a mut Vec3,
    ) -> Self {
        Self::typed(name, help, Range::Float(range), Vec3::kind(), field)
    }

    pub fn vec4(
        name: &'static str,
        help: &'static str,
        range: RangeInclusive<f64>,
        field: for<'a> fn(&'a mut S) -> &'a mut Vec4,
    ) -> Self {
        Self::typed(name, help, Range::Float(range), Vec4::kind(), field)
    }

    pub fn color(
        name: &'static str,
        help: &'static str,
        field: for<'a> fn(&'a mut S) -> &'a mut Vec3,
    ) -> Self {
        Self::typed(name, help, Range::Float(0.0..=1.0), Kind::Color, field)
    }

    pub fn enumeration<C: Enumeration>(
        name: &'static str,
        help: &'static str,
        field: for<'a> fn(&'a mut S) -> &'a mut C,
    ) -> Self {
        Self::typed(name, help, Range::Any, C::kind(), field)
    }

    #[must_use]
    pub fn scene(mut self) -> Self {
        self.scene = true;
        self
    }

    fn typed<F: Field + 'static>(
        name: &'static str,
        help: &'static str,
        range: Range,
        kind: Kind,
        field: for<'a> fn(&'a mut S) -> &'a mut F,
    ) -> Self {
        Self {
            name,
            help,
            kind,
            range,
            scene: false,
            field: access(move |settings: &mut S| field(settings)),
        }
    }
}

pub struct Section<T> {
    vars: Vec<Var<T>>,
}

impl<T: 'static> Section<T> {
    pub fn new<S: 'static>(cvars: Vec<CVar<S>>, lens: fn(&mut T) -> &mut S) -> Self {
        let vars = cvars
            .into_iter()
            .map(|cvar| {
                let field = cvar.field;
                Var {
                    name: cvar.name,
                    help: cvar.help,
                    kind: cvar.kind,
                    range: cvar.range,
                    scene: cvar.scene,
                    access: access(move |settings: &mut T| field(lens(settings))),
                }
            })
            .collect();
        Self { vars }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    User,
    Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Default,
    Scalability,
    Scene,
    User,
    Session,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    pub range: Range,
    pub value: Value,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayerValues(Vec<Option<Value>>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfgIssue {
    pub line: usize,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum RegistryError {
    #[error("\"{0}\" isn't a valid name: use lowercase dotted segments of a-z, 0-9 and _")]
    InvalidName(&'static str),
    #[error("{0} is declared twice")]
    DuplicateName(&'static str),
    #[error("{0}'s help is longer than {MAX_HELP_BYTES} bytes")]
    HelpTooLong(&'static str),
    #[error(transparent)]
    Config(#[from] ConfigError),
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum SetError {
    #[error("no variable is named \"{0}\"")]
    UnknownName(String),
    #[error("{name} {error}")]
    Invalid { name: &'static str, error: ValueError },
    #[error("{0} isn't a scene variable; a scene can set only scene variables")]
    NotScene(String),
}

pub struct Registry<T> {
    declared: T,
    defaults: T,
    settings: T,
    vars: Vec<Var<T>>,
    layers: Vec<Layers>,
    scalability: Option<Scalability>,
    scaled: Vec<Option<Value>>,
    user_revision: u64,
}

impl<T: Copy + Default + 'static> Registry<T> {
    pub fn new(
        sections: impl IntoIterator<Item = Section<T>>,
        config: &Config<'_>,
    ) -> Result<Self, RegistryError> {
        let vars: Vec<Var<T>> = sections.into_iter().flat_map(|section| section.vars).collect();
        for (index, var) in vars.iter().enumerate() {
            if !is_valid_name(var.name) {
                return Err(RegistryError::InvalidName(var.name));
            }
            if vars.iter().take(index).any(|earlier| earlier.name == var.name) {
                return Err(RegistryError::DuplicateName(var.name));
            }
            if var.help.len() > MAX_HELP_BYTES {
                return Err(RegistryError::HelpTooLong(var.name));
            }
        }
        let (declared, scalability) = config::load(&vars, T::default(), config)?;
        let layers = vec![Layers::default(); vars.len()];
        let mut registry = Self {
            declared,
            defaults: declared,
            settings: declared,
            vars,
            layers,
            scalability,
            scaled: Vec::new(),
            user_revision: 0,
        };
        let (settings, scaled) =
            registry.evaluate(&registry.layers).map_err(ConfigError::Resolve)?;
        registry.defaults = settings;
        registry.settings = settings;
        registry.scaled = scaled;
        Ok(registry)
    }
}

impl<T: Copy + 'static> Registry<T> {
    /// Applies every value or none: a failure leaves the registry unchanged.
    pub fn set<N: AsRef<str>>(
        &mut self,
        layer: Layer,
        values: impl IntoIterator<Item = (N, Value)>,
    ) -> Result<(), SetError> {
        let mut layers = self.layers.clone();
        for (name, value) in values {
            let name = name.as_ref();
            let layered = self
                .vars
                .iter()
                .position(|var| var.name == name)
                .and_then(|index| layers.get_mut(index))
                .ok_or_else(|| SetError::UnknownName(name.to_owned()))?;
            layered.write(layer, value);
        }
        self.commit(layers)
    }

    /// Applies every value or none: a failure leaves the registry unchanged.
    pub fn set_text<N: AsRef<str>, V: AsRef<str>>(
        &mut self,
        layer: Layer,
        values: impl IntoIterator<Item = (N, V)>,
    ) -> Result<(), SetError> {
        let mut scratch = self.settings;
        let mut layers = self.layers.clone();
        for (name, text) in values {
            let (index, value) = self.parse_entry(&mut scratch, name.as_ref(), text.as_ref())?;
            if let Some(layered) = layers.get_mut(index) {
                layered.write(layer, value);
            }
        }
        self.commit(layers)
    }

    pub fn load_user(&mut self, text: &str) -> Vec<CfgIssue> {
        if text.len() > MAX_BYTES {
            return vec![CfgIssue { line: 1, reason: CfgReason::TooLarge.to_string() }];
        }
        let mut issues = Vec::new();
        let mut scratch = self.settings;
        let mut layers = self.layers.clone();
        for (position, item) in cfg::lines(text).enumerate() {
            let line = item.as_ref().map_or_else(|error| error.line, CfgLine::line);
            if position == MAX_LINES {
                let reason =
                    format!("the file has more than {MAX_LINES} entries; the rest were ignored");
                issues.push(CfgIssue { line, reason });
                break;
            }
            let parsed = match item {
                Ok(CfgLine::Entry { name, value, .. }) => {
                    self.parse_user_entry(&mut scratch, name, value)
                }
                Ok(CfgLine::Section { .. }) => Err("sections aren't allowed here".to_owned()),
                Err(error) => Err(error.reason.to_string()),
            };
            match parsed {
                Ok((index, value)) => {
                    if let Some(layered) = layers.get_mut(index) {
                        layered.write(Layer::User, value);
                    }
                }
                Err(reason) => issues.push(CfgIssue { line, reason }),
            }
        }
        if let Err(error) = self.commit(layers) {
            issues.push(CfgIssue { line: 1, reason: error.to_string() });
        }
        issues
    }

    pub fn user_cfg(&self) -> String {
        let mut text = String::new();
        for (var, layered) in self.vars.iter().zip(&self.layers) {
            if let Some(value) = layered.user.as_ref().filter(|_| !var.scene) {
                text.push_str(var.name);
                text.push(' ');
                text.push_str(&value.to_string());
                text.push('\n');
            }
        }
        text
    }

    pub fn set_changed(&mut self, layer: Layer, edited: &T) -> Result<(), SetError> {
        let (mut current, mut edited) = (self.settings, *edited);
        let mut layers = self.layers.clone();
        for (var, layered) in self.vars.iter().zip(&mut layers) {
            let value = (var.access)(&mut edited).value();
            if (var.access)(&mut current).value() != value {
                layered.write(layer, value);
            }
        }
        self.commit(layers)
    }

    pub fn open_scene<N: AsRef<str>>(
        &mut self,
        values: impl IntoIterator<Item = (N, Value)>,
    ) -> Result<(), SetError> {
        let mut layers = self.layers.clone();
        for (var, layered) in self.vars.iter().zip(&mut layers) {
            layered.scene = None;
            if var.scene {
                layered.user = None;
                layered.session = None;
            }
        }
        for (name, value) in values {
            let name = name.as_ref();
            let (index, var) = self
                .vars
                .iter()
                .enumerate()
                .find(|(_, var)| var.name == name)
                .ok_or_else(|| SetError::UnknownName(name.to_owned()))?;
            if !var.scene {
                return Err(SetError::NotScene(name.to_owned()));
            }
            if let Some(layered) = layers.get_mut(index) {
                layered.scene = Some(value);
            }
        }
        self.commit(layers)
    }

    pub fn clear(&mut self, layer: Layer) -> Result<(), SetError> {
        let mut layers = self.layers.clone();
        for layered in &mut layers {
            *layered.slot(layer) = None;
        }
        self.commit(layers)
    }

    pub fn restore(&mut self, layer: Layer, values: LayerValues) -> Result<(), SetError> {
        let mut layers = self.layers.clone();
        for (layered, value) in layers.iter_mut().zip(values.0) {
            *layered.slot(layer) = value;
        }
        self.commit(layers)
    }

    pub fn entries(&self) -> Vec<Entry> {
        let mut scratch = self.settings;
        self.vars
            .iter()
            .zip(&self.layers)
            .zip(&self.scaled)
            .map(|((var, layered), scaled)| Entry {
                name: var.name,
                help: var.help,
                kind: var.kind.clone(),
                range: var.range.clone(),
                value: (var.access)(&mut scratch).value(),
                source: layered.source(scaled.is_some()),
            })
            .collect()
    }

    pub fn settings(&self) -> &T {
        &self.settings
    }

    pub fn defaults(&self) -> &T {
        &self.defaults
    }

    pub fn user_revision(&self) -> u64 {
        self.user_revision
    }

    pub fn layer(&self, layer: Layer) -> LayerValues {
        LayerValues(self.layers.iter().map(|layered| layered.get(layer).cloned()).collect())
    }

    fn parse_entry(
        &self,
        scratch: &mut T,
        name: &str,
        text: &str,
    ) -> Result<(usize, Value), SetError> {
        let (index, var) = self
            .vars
            .iter()
            .enumerate()
            .find(|(_, var)| var.name == name)
            .ok_or_else(|| SetError::UnknownName(name.to_owned()))?;
        let invalid = |error| SetError::Invalid { name: var.name, error };
        let value = parse_value(&var.kind, text.trim()).map_err(invalid)?;
        (var.access)(scratch).set(&value, &var.range).map_err(invalid)?;
        Ok((index, value))
    }

    fn parse_user_entry(
        &self,
        scratch: &mut T,
        name: &str,
        text: &str,
    ) -> Result<(usize, Value), String> {
        let (index, value) =
            self.parse_entry(scratch, name, text).map_err(|error| error.to_string())?;
        if self.vars.get(index).is_some_and(|var| var.scene) {
            return Err(format!("{name} is a scene variable; only scenes set it"));
        }
        Ok((index, value))
    }

    fn saved_values_differ(&self, layers: &[Layers]) -> bool {
        self.vars
            .iter()
            .zip(&self.layers)
            .zip(layers)
            .any(|((var, current), next)| !var.scene && current.user != next.user)
    }

    fn commit(&mut self, layers: Vec<Layers>) -> Result<(), SetError> {
        let (settings, scaled) = self.evaluate(&layers)?;
        if self.saved_values_differ(&layers) {
            self.user_revision = self.user_revision.wrapping_add(1);
        }
        self.settings = settings;
        self.layers = layers;
        self.scaled = scaled;
        Ok(())
    }

    fn evaluate(&self, layers: &[Layers]) -> Result<(T, Vec<Option<Value>>), SetError> {
        let scaled = match &self.scalability {
            Some(scalability) => scalability.resolve(&self.vars, layers)?,
            None => vec![None; self.vars.len()],
        };
        let mut settings = self.declared;
        for ((var, layered), scaled) in self.vars.iter().zip(layers).zip(&scaled) {
            if let Some(value) = layered.top().or(scaled.as_ref()) {
                (var.access)(&mut settings)
                    .set(value, &var.range)
                    .map_err(|error| SetError::Invalid { name: var.name, error })?;
            }
        }
        Ok((settings, scaled))
    }
}

pub(crate) struct Var<T> {
    pub(crate) name: &'static str,
    help: &'static str,
    pub(crate) kind: Kind,
    pub(crate) range: Range,
    pub(crate) scene: bool,
    pub(crate) access: Access<T>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Layers {
    scene: Option<Value>,
    pub(crate) user: Option<Value>,
    pub(crate) session: Option<Value>,
}

impl Layers {
    fn write(&mut self, layer: Layer, value: Value) {
        *self.slot(layer) = Some(value);
        if layer == Layer::User {
            self.session = None;
        }
    }

    fn slot(&mut self, layer: Layer) -> &mut Option<Value> {
        match layer {
            Layer::User => &mut self.user,
            Layer::Session => &mut self.session,
        }
    }

    fn get(&self, layer: Layer) -> Option<&Value> {
        match layer {
            Layer::User => self.user.as_ref(),
            Layer::Session => self.session.as_ref(),
        }
    }

    fn top(&self) -> Option<&Value> {
        self.session.as_ref().or(self.user.as_ref()).or(self.scene.as_ref())
    }

    fn source(&self, scaled: bool) -> Source {
        match (&self.session, &self.user, &self.scene) {
            (Some(_), _, _) => Source::Session,
            (None, Some(_), _) => Source::User,
            (None, None, Some(_)) => Source::Scene,
            (None, None, None) if scaled => Source::Scalability,
            (None, None, None) => Source::Default,
        }
    }
}

fn access<T, F>(access: F) -> Access<T>
where
    F: 'static + for<'a> Fn(&'a mut T) -> &'a mut dyn Field,
{
    Box::new(access)
}

fn is_valid_name(name: &str) -> bool {
    let valid_segment = |segment: &str| {
        let mut chars = segment.chars();
        chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && chars.all(|char| char.is_ascii_lowercase() || char.is_ascii_digit() || char == '_')
    };
    name.len() <= MAX_NAME_BYTES && name.contains('.') && name.split('.').all(valid_segment)
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;
