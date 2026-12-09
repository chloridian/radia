use super::*;

fn error(line: usize, reason: CfgReason) -> Result<Vec<CfgLine<'static>>, CfgError> {
    Err(CfgError { line, reason })
}

#[test]
fn cfg_parse_reads_valid_files_and_reports_bad_lines() {
    let many_entries = "a.b 1\n".repeat(MAX_LINES + 1);
    let many_sections = "[a b]\n".repeat(MAX_LINES);
    let too_large = format!("# {}", "x".repeat(MAX_BYTES));
    let cases = [
        (
            "valid",
            "[a.b low]\nc.d 1 2\n",
            Ok(vec![
                CfgLine::Section { first: "a.b", second: "low", line: 1 },
                CfgLine::Entry { name: "c.d", value: "1 2", line: 2 },
            ]),
        ),
        (
            "comments and blanks",
            "# top\n\n  a.b   x y  # note\n\n",
            Ok(vec![CfgLine::Entry { name: "a.b", value: "x y", line: 3 }]),
        ),
        (
            "version is an ordinary entry",
            "version 1",
            Ok(vec![CfgLine::Entry { name: "version", value: "1", line: 1 }]),
        ),
        ("empty", "", Ok(Vec::new())),
        ("only comments", "# nothing\n", Ok(Vec::new())),
        ("entry without value", "\na.b\n", error(2, CfgReason::MissingValue)),
        ("entry with only a comment", "x.y 1\na.b # 1\n", error(2, CfgReason::MissingValue)),
        ("unclosed section", "a.b 1\n[a b\n", error(2, CfgReason::MalformedSection)),
        ("one-token section", "[a]\n", error(1, CfgReason::MalformedSection)),
        ("three-token section", "\n[a b c]\n", error(2, CfgReason::MalformedSection)),
        ("too many entries", many_entries.as_str(), error(MAX_LINES + 1, CfgReason::TooManyLines)),
        ("too large", too_large.as_str(), error(1, CfgReason::TooLarge)),
    ];
    for (name, text, expected) in cases {
        assert_eq!(parse(text), expected, "{name}");
    }
    assert_eq!(parse(&many_sections).map(|lines| lines.len()), Ok(MAX_LINES));
}

#[test]
fn cfg_lines_keep_going_after_a_bad_line() {
    let text = "a.b 1\n[a\nc.d 2\nbad\n";
    let lines: Vec<_> = lines(text).collect();
    assert_eq!(
        lines,
        [
            Ok(CfgLine::Entry { name: "a.b", value: "1", line: 1 }),
            Err(CfgError { line: 2, reason: CfgReason::MalformedSection }),
            Ok(CfgLine::Entry { name: "c.d", value: "2", line: 3 }),
            Err(CfgError { line: 4, reason: CfgReason::MissingValue }),
        ]
    );
}
