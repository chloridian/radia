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
fn level_names_round_trip() {
    for level in Level::ALL {
        let mut parsed = Level::default();
        assert_eq!(parsed.set(&Value::Text(level.name().to_owned()), &Range::Any), Ok(()));
        assert_eq!(parsed, level);
    }
    assert_eq!(Level::default(), Level::Medium);
}
