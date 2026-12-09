#[cfg(any(debug_assertions, test))]
use super::ShaderMessage;

const MAX_ERROR_BYTES: usize = 256;
#[cfg(any(debug_assertions, test))]
const MAX_MESSAGES: usize = 8;
const ELLIPSIS: &str = "...";
#[cfg(any(debug_assertions, test))]
const LOCATION_PREFIX: &str = "-->";

#[cfg(any(debug_assertions, test))]
pub(super) fn slangc_messages(diagnostics: &str, program_file: &str) -> Vec<ShaderMessage> {
    let lines: Vec<&str> = diagnostics.lines().collect();
    let mut messages = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if !line.starts_with("error") {
            continue;
        }
        let location = lines[index + 1..]
            .iter()
            .take_while(|next| !next.starts_with("error") && !next.starts_with("fatal"))
            .find_map(|next| next.trim().strip_prefix(LOCATION_PREFIX).and_then(parse_location));
        let (file, line_number, column) =
            location.unwrap_or_else(|| (program_file.to_owned(), 0, 0));
        messages.push(ShaderMessage {
            file,
            line: line_number,
            column,
            message: sanitize_message(line),
        });
        if messages.len() == MAX_MESSAGES {
            break;
        }
    }
    if messages.is_empty() {
        messages.push(ShaderMessage {
            file: program_file.to_owned(),
            line: 0,
            column: 0,
            message: sanitize_message(diagnostics),
        });
    }
    messages
}

#[cfg(any(debug_assertions, test))]
fn parse_location(location: &str) -> Option<(String, u32, u32)> {
    let mut parts = location.trim().rsplitn(3, ':');
    let column = parts.next()?.parse().ok()?;
    let line = parts.next()?.parse().ok()?;
    Some((parts.next()?.to_owned(), line, column))
}

pub(super) fn sanitize_message(raw: &str) -> String {
    let mut parts = Vec::new();
    let mut in_gutter = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            in_gutter = false;
            continue;
        }
        if is_gutter_line(trimmed) {
            in_gutter = true;
            continue;
        }
        if in_gutter {
            if let Some(note) = trimmed.strip_prefix("= ") {
                let note = note.trim();
                if !note.is_empty() {
                    parts.push(note);
                }
            }
            continue;
        }
        parts.push(trimmed);
    }
    let mut joined = String::new();
    for part in parts {
        if !joined.is_empty() {
            if joined.ends_with(':') {
                joined.push(' ');
            } else {
                joined.push_str("; ");
            }
        }
        joined.push_str(part);
    }
    cap_message(&joined)
}

fn is_gutter_line(line: &str) -> bool {
    if line.starts_with(['┌', '╭', '╰', '├', '└', '│', '·', '|']) || line.starts_with("-->")
    {
        return true;
    }
    let rest = line.trim_start_matches(|ch: char| ch.is_ascii_digit());
    rest.len() < line.len() && rest.trim_start().starts_with(['│', '|'])
}

fn cap_message(text: &str) -> String {
    if text.len() <= MAX_ERROR_BYTES {
        return text.to_owned();
    }
    let mut end = MAX_ERROR_BYTES.saturating_sub(ELLIPSIS.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut capped = String::with_capacity(end + ELLIPSIS.len());
    capped.push_str(&text[..end]);
    capped.push_str(ELLIPSIS);
    capped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::ShaderError;

    #[test]
    fn shader_errors_strip_source_excerpts_and_cap_length() {
        let compile = ShaderError::Compile {
            program: "opaque",
            messages: vec![ShaderMessage {
                file: "passes/opaque.slang".to_owned(),
                line: 12,
                column: 5,
                message: "\nShader 'opaque' parsing error: expected ';', found 'let'\n  ┌─ opaque:12:5\n  │\n12 │     let secret_wgsl_source = 12345;\n  │     ^^^ expected ';'\n"
                    .to_owned(),
            }],
        };
        let compile_text = compile.to_string();
        assert!(compile_text.contains("expected ';', found 'let'"), "{compile_text}");
        assert!(!compile_text.contains("secret_wgsl_source"), "{compile_text}");
        assert!(!compile_text.contains('┌'), "{compile_text}");
        assert!(!compile_text.contains('│'), "{compile_text}");

        let pipeline = ShaderError::pipeline(
            "opaque",
            "Validation Error\n\nCaused by:\n  In Device::create_shader_module\n  ┌─ wgsl:1:1\n  │\n1 │ fn secret_shader_fn() {}\n  │ ^^\n\n  --> wgsl:2:1\n2 | var secret_ascii = 1;\n  | ^\n",
        );
        let pipeline_text = pipeline.to_string();
        assert!(pipeline_text.contains("Validation Error"), "{pipeline_text}");
        assert!(!pipeline_text.contains("secret_shader_fn"), "{pipeline_text}");
        assert!(!pipeline_text.contains("secret_ascii"), "{pipeline_text}");

        let long = ShaderError::pipeline("opaque", &"a".repeat(MAX_ERROR_BYTES * 2));
        let ShaderError::Pipeline { message, .. } = long else {
            panic!("expected pipeline error");
        };
        assert_eq!(message.len(), MAX_ERROR_BYTES);
        assert!(message.ends_with("..."));
    }

    #[test]
    fn slangc_errors_keep_code_and_location_without_source_lines() {
        let diagnostics = "error[E30015]: undefined identifier\n  --> fullscreen.slang:17:13\n   |\n17 | void bad(){ secret_slang_source x; }\n   |             ^^^^ undefined identifier 'x'.\n---'\nerror[E39999]: import failed due to compilation error\n --> passes/post/copy.slang:1:8\n  |\n1 | import fullscreen;\n  |        ^^^^^^^^^^ import of module failed\n--'\nfatal error[E40003]: compilation ceased\n";

        let messages = slangc_messages(diagnostics, "passes/post/copy.slang");

        assert_eq!(
            messages,
            [
                ShaderMessage {
                    file: "fullscreen.slang".to_owned(),
                    line: 17,
                    column: 13,
                    message: "error[E30015]: undefined identifier".to_owned(),
                },
                ShaderMessage {
                    file: "passes/post/copy.slang".to_owned(),
                    line: 1,
                    column: 8,
                    message: "error[E39999]: import failed due to compilation error".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn slangc_output_without_errors_becomes_one_message_for_the_program() {
        let messages = slangc_messages("something unexpected\n", "passes/taa.slang");

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].file, "passes/taa.slang");
        assert_eq!(messages[0].message, "something unexpected");
    }
}
