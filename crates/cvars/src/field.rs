use std::ops::RangeInclusive;

use glam::Vec3;
use thiserror::Error;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Vec3([f64; 3]),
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
    OptionalInt,
    Float,
    Choice(Vec<&'static str>),
    Text(&'static str),
    Vec3,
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
    UnknownChoice(Vec<&'static str>),
    #[error("{0}")]
    Invalid(String),
    #[error("the declared range doesn't match the value's type")]
    RangeMismatch,
}

pub trait Field {
    fn kind(&self) -> Kind;
    fn value(&self) -> Value;
    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError>;
}

pub trait Choice: Copy + PartialEq + 'static {
    const CHOICES: &'static [(&'static str, Self)];

    fn name(self) -> &'static str {
        Self::CHOICES.iter().find(|(_, choice)| *choice == self).map_or("", |(name, _)| name)
    }
}

impl Field for bool {
    fn kind(&self) -> Kind {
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
    fn kind(&self) -> Kind {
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

impl Field for Option<u32> {
    fn kind(&self) -> Kind {
        Kind::OptionalInt
    }

    fn value(&self) -> Value {
        Value::Int(self.map_or(0, i64::from))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        *self = match value {
            Value::Int(0) => None,
            value => Some(whole_number(value, range)?),
        };
        Ok(())
    }
}

impl Field for f32 {
    fn kind(&self) -> Kind {
        Kind::Float
    }

    fn value(&self) -> Value {
        Value::Float(f64::from(*self))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        let number = match *value {
            Value::Float(number) => number,
            Value::Int(number) => number as f64,
            Value::Bool(_) | Value::Text(_) | Value::Vec3(_) => {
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

impl Field for Vec3 {
    fn kind(&self) -> Kind {
        Kind::Vec3
    }

    fn value(&self) -> Value {
        Value::Vec3(self.to_array().map(f64::from))
    }

    fn set(&mut self, value: &Value, range: &Range) -> Result<(), ValueError> {
        let Value::Vec3(components) = value else {
            return Err(ValueError::WrongType("three numbers"));
        };
        if !components.iter().all(|component| component.is_finite()) {
            return Err(ValueError::NotFinite);
        }
        let Range::Float(range) = range else {
            return Err(ValueError::RangeMismatch);
        };
        if !components.iter().all(|component| range.contains(component)) {
            return Err(ValueError::OutOfRange { min: *range.start(), max: *range.end() });
        }
        *self = Vec3::from_array(components.map(|component| component as f32));
        Ok(())
    }
}

impl<C: Choice> Field for C {
    fn kind(&self) -> Kind {
        Kind::Choice(names::<C>())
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
        let Some((_, choice)) = C::CHOICES.iter().find(|(choice, _)| choice == name) else {
            return Err(ValueError::UnknownChoice(names::<C>()));
        };
        *self = *choice;
        Ok(())
    }
}

fn names<C: Choice>() -> Vec<&'static str> {
    C::CHOICES.iter().map(|(name, _)| *name).collect()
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
