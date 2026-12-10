use super::*;

#[test]
fn parse_value_reads_each_kind() {
    let enumeration = Kind::Enumeration(vec!["low", "high"]);
    let cases = [
        (Kind::Bool, "true", Ok(Value::Bool(true))),
        (Kind::Bool, "false", Ok(Value::Bool(false))),
        (Kind::Bool, "yes", Err(ValueError::WrongType("true or false"))),
        (Kind::Int, "-3", Ok(Value::Int(-3))),
        (Kind::Int, "2.5", Err(ValueError::WrongType("a whole number"))),
        (Kind::Float, "0.25", Ok(Value::Float(0.25))),
        (Kind::Float, "1", Ok(Value::Float(1.0))),
        (Kind::Float, "x", Err(ValueError::WrongType("a number"))),
        (enumeration.clone(), "low", Ok(Value::Text("low".to_owned()))),
        (Kind::Vec2, "1 2", Ok(Value::Vec2([1.0, 2.0]))),
        (Kind::Vec2, "1 2 3", Err(ValueError::WrongType("two numbers"))),
        (Kind::Vec3, "1  0.5	0", Ok(Value::Vec3([1.0, 0.5, 0.0]))),
        (Kind::Vec3, "1 0.5", Err(ValueError::WrongType("three numbers"))),
        (Kind::Vec4, "1 2 3 4", Ok(Value::Vec4([1.0, 2.0, 3.0, 4.0]))),
        (Kind::Vec4, "1 2 3 four", Err(ValueError::WrongType("four numbers"))),
        (Kind::Color, "1 0.5 0", Ok(Value::Vec3([1.0, 0.5, 0.0]))),
        (Kind::Color, "1 0.5", Err(ValueError::WrongType("three numbers"))),
    ];
    for (kind, text, expected) in cases {
        assert_eq!(parse_value(&kind, text), expected, "{kind:?} {text:?}");
    }
}

#[test]
fn level_name_parses_back_to_the_same_level() {
    for level in Level::ALL {
        let mut parsed = Level::default();
        assert_eq!(parsed.set(&Value::Text(level.name().to_owned()), &Range::Any), Ok(()));
        assert_eq!(parsed, level);
    }
    assert_eq!(Level::default(), Level::Medium);
}

#[test]
fn value_text_round_trips_through_parse_value() {
    let cases = [
        (Kind::Bool, Value::Bool(true)),
        (Kind::Bool, Value::Bool(false)),
        (Kind::Int, Value::Int(-3)),
        (Kind::Int, Value::Int(i64::MAX)),
        (Kind::Float, Value::Float(0.1)),
        (Kind::Float, Value::Float(1e-7)),
        (Kind::Float, Value::Float(-0.0)),
        (Kind::Float, Value::Float(f64::from(f32::MAX))),
        (Kind::Enumeration(vec!["low", "high"]), Value::Text("high".to_owned())),
        (Kind::Vec2, Value::Vec2([0.1, -2.5])),
        (Kind::Vec3, Value::Vec3([1.0, 1e-7, -0.0])),
        (Kind::Color, Value::Vec3([1.0, 0.5, 0.0])),
        (Kind::Vec4, Value::Vec4([0.0, 0.25, 0.5, 1.0])),
    ];
    for (kind, value) in cases {
        let parsed = parse_value(&kind, &value.to_string()).map(|parsed| narrowed(&parsed));
        assert_eq!(parsed, Ok(narrowed(&value)), "{kind:?} {value:?}");
    }
}

fn narrowed(value: &Value) -> Value {
    let narrow = |component: f64| f64::from(component as f32);
    match value {
        Value::Float(component) => Value::Float(narrow(*component)),
        Value::Vec2(components) => Value::Vec2(components.map(narrow)),
        Value::Vec3(components) => Value::Vec3(components.map(narrow)),
        Value::Vec4(components) => Value::Vec4(components.map(narrow)),
        Value::Bool(_) | Value::Int(_) | Value::Text(_) => value.clone(),
    }
}

#[test]
fn value_text_is_the_cfg_form() {
    let cases = [
        (Value::Bool(false), "false"),
        (Value::Int(-3), "-3"),
        (Value::Float(0.25), "0.25"),
        (Value::Float(1.0), "1"),
        (Value::Float(-0.0), "-0"),
        (Value::Float(f64::from(0.1_f32)), "0.1"),
        (Value::Float(0.1), "0.1"),
        (Value::Float(0.1 + 0.2), "0.30000000000000004"),
        (Value::Vec3([f64::from(0.1_f32), 0.5, f64::from(0.3_f32)]), "0.1 0.5 0.3"),
        (Value::Text("high".to_owned()), "high"),
        (Value::Vec3([1.0, 0.5, 0.0]), "1 0.5 0"),
    ];
    for (value, expected) in cases {
        assert_eq!(value.to_string(), expected, "{value:?}");
    }
}
