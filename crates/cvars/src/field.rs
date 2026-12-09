use std::{
    fmt::{self, Display, Formatter},
    ops::RangeInclusive,
};

use glam::{Vec2, Vec3, Vec4};
use thiserror::Error;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Vec2([f64; 2]),
    Vec3([f64; 3]),
    Vec4([f64; 4]),
}

impl Display for Value {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bool(value) => write!(f, "{value}"),
            Self::Int(value) => write!(f, "{value}"),
            Self::Float(value) => write_float(f, *value),
            Self::Text(name) => f.write_str(name),
            Self::Vec2(components) => write_components(f, components),
            Self::Vec3(components) => write_components(f, components),
            Self::Vec4(components) => write_components(f, components),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Range {
    Any,
    Int(RangeInclusive<i64>),
    Float(RangeInclusive<f64>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Float,
    Enumeration(Vec<&'static str>),
    Vec2,
    Vec3,
    Vec4,
    Color,
}

#[derive(Clone, Debug, Error, PartialEq)]
pub enum ValueError {
    #[error("expected {0}")]
    WrongType(&'static str),
    #[error("must be from {min} to {max}")]
    OutOfRange { min: f64, max: f64 },
    #[error("must be a finite number")]
    NotFinite,
    #[error("must be one of: {}", .0.join(", "))]
    UnknownName(Vec<&'static str>),
    #[error("{0}")]
    Invalid(String),
    #[error("the declared range doesn't match the value's type")]
    RangeMismatch,
}

pub trait Field {
    fn kind() -> Kind
    where
        Self: Sized;
    fn value(&self) -> Value;
    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError>;
}

pub trait Enumeration: Copy + PartialEq + 'static {
    const NAMES: &'static [(&'static str, Self)];

    fn name(self) -> &'static str {
        Self::NAMES.iter().find(|(_, variant)| *variant == self).map_or("", |(name, _)| name)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Level {
    Low,
    #[default]
    Medium,
    High,
    Ultra,
}

impl Level {
    pub(crate) const ALL: [Level; 4] = [Level::Low, Level::Medium, Level::High, Level::Ultra];
}

impl Enumeration for Level {
    const NAMES: &'static [(&'static str, Self)] = &[
        ("low", Self::Low),
        ("medium", Self::Medium),
        ("high", Self::High),
        ("ultra", Self::Ultra),
    ];
}

impl Field for bool {
    fn kind() -> Kind {
        Kind::Bool
    }

    fn value(&self) -> Value {
        Value::Bool(*self)
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        if *range != Range::Any {
            return Err(ValueError::RangeMismatch);
        }
        let Value::Bool(value) = value else {
            return Err(ValueError::WrongType("true or false"));
        };
        *self = *value;
        Ok(())
    }
}

impl Field for u32 {
    fn kind() -> Kind {
        Kind::Int
    }

    fn value(&self) -> Value {
        Value::Int(i64::from(*self))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        *self = whole_number(value, range)?;
        Ok(())
    }
}

impl Field for f32 {
    fn kind() -> Kind {
        Kind::Float
    }

    fn value(&self) -> Value {
        Value::Float(f64::from(*self))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        let number = match *value {
            Value::Float(number) => number,
            Value::Int(number) => number as f64,
            Value::Bool(_) | Value::Text(_) | Value::Vec2(_) | Value::Vec3(_) | Value::Vec4(_) => {
                return Err(ValueError::WrongType("a number"));
            }
        };
        if !number.is_finite() {
            return Err(ValueError::NotFinite);
        }
        match range {
            Range::Float(range) if !range.contains(&number) => {
                return Err(ValueError::OutOfRange { min: *range.start(), max: *range.end() });
            }
            Range::Float(_) => {}
            Range::Any | Range::Int(_) => return Err(ValueError::RangeMismatch),
        }
        *self = number as f32;
        Ok(())
    }
}

impl Field for Vec2 {
    fn kind() -> Kind {
        Kind::Vec2
    }

    fn value(&self) -> Value {
        Value::Vec2(self.to_array().map(f64::from))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        let Value::Vec2(components) = value else {
            return Err(ValueError::WrongType("two numbers"));
        };
        *self = Vec2::from_array(components_in_range(components, range)?);
        Ok(())
    }
}

impl Field for Vec3 {
    fn kind() -> Kind {
        Kind::Vec3
    }

    fn value(&self) -> Value {
        Value::Vec3(self.to_array().map(f64::from))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        let Value::Vec3(components) = value else {
            return Err(ValueError::WrongType("three numbers"));
        };
        *self = Vec3::from_array(components_in_range(components, range)?);
        Ok(())
    }
}

impl Field for Vec4 {
    fn kind() -> Kind {
        Kind::Vec4
    }

    fn value(&self) -> Value {
        Value::Vec4(self.to_array().map(f64::from))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        let Value::Vec4(components) = value else {
            return Err(ValueError::WrongType("four numbers"));
        };
        *self = Vec4::from_array(components_in_range(components, range)?);
        Ok(())
    }
}

impl<C: Enumeration> Field for C {
    fn kind() -> Kind {
        Kind::Enumeration(names::<C>())
    }

    fn value(&self) -> Value {
        Value::Text(self.name().to_owned())
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        if *range != Range::Any {
            return Err(ValueError::RangeMismatch);
        }
        let Value::Text(name) = value else {
            return Err(ValueError::WrongType("a name"));
        };
        let Some((_, variant)) = C::NAMES.iter().find(|(candidate, _)| candidate == name) else {
            return Err(ValueError::UnknownName(names::<C>()));
        };
        *self = *variant;
        Ok(())
    }
}

fn names<C: Enumeration>() -> Vec<&'static str> {
    C::NAMES.iter().map(|(name, _)| *name).collect()
}

fn whole_number(value: &Value, range: &Range) -> Result<u32, ValueError> {
    let Value::Int(number) = *value else {
        return Err(ValueError::WrongType("a whole number"));
    };
    let Range::Int(range) = range else {
        return Err(ValueError::RangeMismatch);
    };
    let out_of_range =
        || ValueError::OutOfRange { min: *range.start() as f64, max: *range.end() as f64 };
    if !range.contains(&number) {
        return Err(out_of_range());
    }
    u32::try_from(number).map_err(|_| out_of_range())
}

pub(crate) fn parse_value(kind: &Kind, text: &str) -> Result<Value, ValueError> {
    match kind {
        Kind::Bool => match text {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            _ => Err(ValueError::WrongType("true or false")),
        },
        Kind::Int => {
            text.parse().map(Value::Int).map_err(|_| ValueError::WrongType("a whole number"))
        }
        Kind::Float => {
            text.parse().map(Value::Float).map_err(|_| ValueError::WrongType("a number"))
        }
        Kind::Enumeration(_) => Ok(Value::Text(text.to_owned())),
        Kind::Vec2 => numbers(text, "two numbers").map(Value::Vec2),
        Kind::Vec3 | Kind::Color => numbers(text, "three numbers").map(Value::Vec3),
        Kind::Vec4 => numbers(text, "four numbers").map(Value::Vec4),
    }
}

fn write_components(f: &mut Formatter<'_>, components: &[f64]) -> fmt::Result {
    for (index, component) in components.iter().enumerate() {
        if index > 0 {
            f.write_str(" ")?;
        }
        write_float(f, *component)?;
    }
    Ok(())
}

fn write_float(f: &mut Formatter<'_>, value: f64) -> fmt::Result {
    let narrow = value as f32;
    if f64::from(narrow) == value { write!(f, "{narrow}") } else { write!(f, "{value}") }
}

fn numbers<const N: usize>(text: &str, expected: &'static str) -> Result<[f64; N], ValueError> {
    let wrong_type = || ValueError::WrongType(expected);
    let parsed = text
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<Vec<f64>, _>>()
        .map_err(|_| wrong_type())?;
    parsed.try_into().map_err(|_| wrong_type())
}

fn components_in_range<const N: usize>(
    components: &[f64; N],
    range: &Range,
) -> Result<[f32; N], ValueError> {
    if !components.iter().all(|component| component.is_finite()) {
        return Err(ValueError::NotFinite);
    }
    let Range::Float(range) = range else {
        return Err(ValueError::RangeMismatch);
    };
    if !components.iter().all(|component| range.contains(component)) {
        return Err(ValueError::OutOfRange { min: *range.start(), max: *range.end() });
    }
    Ok(components.map(|component| component as f32))
}

#[cfg(test)]
#[path = "field_tests.rs"]
mod tests;
