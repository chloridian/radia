use std::ops::RangeInclusive;

use thiserror::Error;

use crate::field::{Field, Kind, Range, Value, ValueError};

pub const MAX_NAME_BYTES: usize = 64;
pub const MAX_HELP_BYTES: usize = 256;

type Access<T> = Box<dyn for<'a> Fn(&'a mut T) -> &'a mut dyn Field>;

pub struct CVar<S: 'static> {
    name: &'static str,
    help: &'static str,
    range: Range,
    field: for<'a> fn(&'a mut S) -> &'a mut dyn Field,
    scene: bool,
}

impl<S: 'static> CVar<S> {
    pub const fn new(
        name: &'static str,
        help: &'static str,
        field: for<'a> fn(&'a mut S) -> &'a mut dyn Field,
    ) -> Self {
        Self { name, help, range: Range::Any, field, scene: false }
    }

    pub const fn int(
        name: &'static str,
        help: &'static str,
        range: RangeInclusive<i64>,
        field: for<'a> fn(&'a mut S) -> &'a mut dyn Field,
    ) -> Self {
        Self { name, help, range: Range::Int(range), field, scene: false }
    }

    pub const fn float(
        name: &'static str,
        help: &'static str,
        range: RangeInclusive<f64>,
        field: for<'a> fn(&'a mut S) -> &'a mut dyn Field,
    ) -> Self {
        Self { name, help, range: Range::Float(range), field, scene: false }
    }

    pub const fn scene(mut self) -> Self {
        self.scene = true;
        self
    }
}

pub struct Section<T> {
    vars: Vec<Var<T>>,
}

impl<T: 'static> Section<T> {
    pub fn new<S: 'static>(cvars: &'static [CVar<S>], lens: fn(&mut T) -> &mut S) -> Self {
        let vars = cvars
            .iter()
            .map(|cvar| {
                let field = cvar.field;
                Var {
                    name: cvar.name,
                    help: cvar.help,
                    range: &cvar.range,
                    scene: cvar.scene,
                    access: access(move |settings: &mut T| field(lens(settings))),
                }
            })
            .collect();
        Self { vars }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    User,
    Session,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Default,
    Map,
    User,
    Session,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: &'static str,
    pub help: &'static str,
    pub kind: Kind,
    pub range: Range,
    pub value: Value,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayerValues(Vec<Option<Value>>);

#[derive(Clone, Debug, Error, PartialEq)]
pub enum RegistryError {
    #[error("\"{0}\" isn't a valid name: use lowercase dotted segments of a-z, 0-9 and _")]
    InvalidName(&'static str),
    #[error("{0} is declared twice")]
    DuplicateName(&'static str),
    #[error("{0}'s help is longer than {MAX_HELP_BYTES} bytes")]
    HelpTooLong(&'static str),
    #[error("{name}'s default is invalid: {error}")]
    InvalidDefault { name: &'static str, error: ValueError },
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum SetError {
    #[error("no variable is named \"{0}\"")]
    UnknownName(String),
    #[error("{name} {error}")]
    Invalid { name: &'static str, error: ValueError },
    #[error("{0} isn't a scene variable; a map can set only scene variables")]
    NotScene(String),
}

pub struct Registry<T> {
    defaults: T,
    settings: T,
    vars: Vec<Var<T>>,
    layers: Vec<Layers>,
}

impl<T: Copy + 'static> Registry<T> {
    pub fn new(
        defaults: T,
        sections: impl IntoIterator<Item = Section<T>>,
    ) -> Result<Self, RegistryError> {
        let vars: Vec<Var<T>> = sections.into_iter().flat_map(|section| section.vars).collect();
        let mut scratch = defaults;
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
            let field = (var.access)(&mut scratch);
            let default = field.value();
            field
                .set(&default, var.range)
                .map_err(|error| RegistryError::InvalidDefault { name: var.name, error })?;
        }
        let layers = vec![Layers::default(); vars.len()];
        Ok(Self { defaults, settings: defaults, vars, layers })
    }

    pub fn settings(&self) -> &T {
        &self.settings
    }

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

    pub fn open_map<N: AsRef<str>>(
        &mut self,
        values: impl IntoIterator<Item = (N, Value)>,
    ) -> Result<(), SetError> {
        let mut layers = self.layers.clone();
        for (var, layered) in self.vars.iter().zip(&mut layers) {
            layered.map = None;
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
                layered.map = Some(value);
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

    pub fn layer(&self, layer: Layer) -> LayerValues {
        LayerValues(self.layers.iter().map(|layered| layered.get(layer).cloned()).collect())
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
            .map(|(var, layered)| {
                let field = (var.access)(&mut scratch);
                Entry {
                    name: var.name,
                    help: var.help,
                    kind: field.kind(),
                    range: var.range.clone(),
                    value: field.value(),
                    source: layered.source(),
                }
            })
            .collect()
    }

    fn commit(&mut self, layers: Vec<Layers>) -> Result<(), SetError> {
        let mut settings = self.defaults;
        for (var, layered) in self.vars.iter().zip(&layers) {
            if let Some(value) = layered.top() {
                (var.access)(&mut settings)
                    .set(value, var.range)
                    .map_err(|error| SetError::Invalid { name: var.name, error })?;
            }
        }
        self.settings = settings;
        self.layers = layers;
        Ok(())
    }
}

struct Var<T> {
    name: &'static str,
    help: &'static str,
    range: &'static Range,
    scene: bool,
    access: Access<T>,
}

#[derive(Clone, Debug, Default)]
struct Layers {
    map: Option<Value>,
    user: Option<Value>,
    session: Option<Value>,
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
        self.session.as_ref().or(self.user.as_ref()).or(self.map.as_ref())
    }

    fn source(&self) -> Source {
        match (&self.session, &self.user, &self.map) {
            (Some(_), _, _) => Source::Session,
            (None, Some(_), _) => Source::User,
            (None, None, Some(_)) => Source::Map,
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
