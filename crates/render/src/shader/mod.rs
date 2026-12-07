#[cfg(debug_assertions)]
mod files;
#[cfg(test)]
mod frame_decode_tests;
#[cfg(debug_assertions)]
mod reload;

use std::fmt;

use futures_executor::block_on;
#[cfg(debug_assertions)]
pub(crate) use reload::{Reload, Reloader};
use thiserror::Error;

use crate::device::ErrorScope;

#[cfg(debug_assertions)]
const FILES: [&str; 30] = [
    "lib/common.wgsl",
    "lib/brdf.wgsl",
    "lib/fullscreen.wgsl",
    "lib/cull_common.wgsl",
    "lib/shadows.wgsl",
    "lib/atmosphere.wgsl",
    "passes/culling/cull.wgsl",
    "passes/culling/hiz.wgsl",
    "passes/gtao/prefilter_depth.wgsl",
    "passes/gtao/main.wgsl",
    "passes/gtao/denoise.wgsl",
    "passes/gtao/taa.wgsl",
    "passes/shadows/cull.wgsl",
    "passes/shadows/depth.wgsl",
    "passes/shadows/contact.wgsl",
    "passes/shadows/mask.wgsl",
    "passes/shadows/taa.wgsl",
    "passes/sky/transmittance.wgsl",
    "passes/sky/multiscatter.wgsl",
    "passes/sky/view.wgsl",
    "passes/sky/aerial.wgsl",
    "passes/sky/render.wgsl",
    "passes/ibl/brdf_lut.wgsl",
    "passes/ibl/capture_sky.wgsl",
    "passes/ibl/capture_equirect.wgsl",
    "passes/ibl/prefilter.wgsl",
    "passes/ibl/irradiance_sh.wgsl",
    "passes/opaque.wgsl",
    "passes/post/tone_map.wgsl",
    "passes/post/copy.wgsl",
];
#[cfg(not(debug_assertions))]
const BUILT_IN: [(&str, &str); 30] = [
    ("lib/common.wgsl", include_str!("../../shaders/lib/common.wgsl")),
    ("lib/brdf.wgsl", include_str!("../../shaders/lib/brdf.wgsl")),
    ("lib/fullscreen.wgsl", include_str!("../../shaders/lib/fullscreen.wgsl")),
    ("lib/cull_common.wgsl", include_str!("../../shaders/lib/cull_common.wgsl")),
    ("lib/shadows.wgsl", include_str!("../../shaders/lib/shadows.wgsl")),
    ("lib/atmosphere.wgsl", include_str!("../../shaders/lib/atmosphere.wgsl")),
    ("passes/culling/cull.wgsl", include_str!("../../shaders/passes/culling/cull.wgsl")),
    ("passes/culling/hiz.wgsl", include_str!("../../shaders/passes/culling/hiz.wgsl")),
    (
        "passes/gtao/prefilter_depth.wgsl",
        include_str!("../../shaders/passes/gtao/prefilter_depth.wgsl"),
    ),
    ("passes/gtao/main.wgsl", include_str!("../../shaders/passes/gtao/main.wgsl")),
    ("passes/gtao/denoise.wgsl", include_str!("../../shaders/passes/gtao/denoise.wgsl")),
    ("passes/gtao/taa.wgsl", include_str!("../../shaders/passes/gtao/taa.wgsl")),
    ("passes/shadows/cull.wgsl", include_str!("../../shaders/passes/shadows/cull.wgsl")),
    ("passes/shadows/depth.wgsl", include_str!("../../shaders/passes/shadows/depth.wgsl")),
    ("passes/shadows/contact.wgsl", include_str!("../../shaders/passes/shadows/contact.wgsl")),
    ("passes/shadows/mask.wgsl", include_str!("../../shaders/passes/shadows/mask.wgsl")),
    ("passes/shadows/taa.wgsl", include_str!("../../shaders/passes/shadows/taa.wgsl")),
    ("passes/sky/transmittance.wgsl", include_str!("../../shaders/passes/sky/transmittance.wgsl")),
    ("passes/sky/multiscatter.wgsl", include_str!("../../shaders/passes/sky/multiscatter.wgsl")),
    ("passes/sky/view.wgsl", include_str!("../../shaders/passes/sky/view.wgsl")),
    ("passes/sky/aerial.wgsl", include_str!("../../shaders/passes/sky/aerial.wgsl")),
    ("passes/sky/render.wgsl", include_str!("../../shaders/passes/sky/render.wgsl")),
    ("passes/ibl/brdf_lut.wgsl", include_str!("../../shaders/passes/ibl/brdf_lut.wgsl")),
    ("passes/ibl/capture_sky.wgsl", include_str!("../../shaders/passes/ibl/capture_sky.wgsl")),
    (
        "passes/ibl/capture_equirect.wgsl",
        include_str!("../../shaders/passes/ibl/capture_equirect.wgsl"),
    ),
    ("passes/ibl/prefilter.wgsl", include_str!("../../shaders/passes/ibl/prefilter.wgsl")),
    ("passes/ibl/irradiance_sh.wgsl", include_str!("../../shaders/passes/ibl/irradiance_sh.wgsl")),
    ("passes/opaque.wgsl", include_str!("../../shaders/passes/opaque.wgsl")),
    ("passes/post/tone_map.wgsl", include_str!("../../shaders/passes/post/tone_map.wgsl")),
    ("passes/post/copy.wgsl", include_str!("../../shaders/passes/post/copy.wgsl")),
];
pub(crate) const OPAQUE: Program = Program {
    name: "opaque",
    files: &[
        "passes/opaque.wgsl",
        "lib/common.wgsl",
        "lib/brdf.wgsl",
        "lib/shadows.wgsl",
        "lib/atmosphere.wgsl",
    ],
};
pub(crate) const TONE_MAP: Program = Program {
    name: "tone map",
    files: &["lib/common.wgsl", "lib/fullscreen.wgsl", "passes/post/tone_map.wgsl"],
};
pub(crate) const COPY: Program =
    Program { name: "copy", files: &["lib/fullscreen.wgsl", "passes/post/copy.wgsl"] };
pub(crate) const CULL: Program =
    Program { name: "cull", files: &["lib/cull_common.wgsl", "passes/culling/cull.wgsl"] };
pub(crate) const HIZ: Program = Program { name: "hiz", files: &["passes/culling/hiz.wgsl"] };
pub(crate) const GTAO_PREFILTER_DEPTH: Program =
    Program { name: "gtao prefilter depth", files: &["passes/gtao/prefilter_depth.wgsl"] };
pub(crate) const GTAO_MAIN: Program =
    Program { name: "gtao main", files: &["passes/gtao/main.wgsl"] };
pub(crate) const GTAO_DENOISE: Program =
    Program { name: "gtao denoise", files: &["passes/gtao/denoise.wgsl"] };
pub(crate) const GTAO_TAA: Program = Program { name: "gtao taa", files: &["passes/gtao/taa.wgsl"] };
pub(crate) const SHADOW_CULL: Program =
    Program { name: "shadow cull", files: &["lib/cull_common.wgsl", "passes/shadows/cull.wgsl"] };
pub(crate) const SHADOW_DEPTH: Program =
    Program { name: "shadow depth", files: &["passes/shadows/depth.wgsl"] };
pub(crate) const CONTACT_SHADOWS: Program =
    Program { name: "contact shadows", files: &["passes/shadows/contact.wgsl"] };
pub(crate) const SHADOW_MASK: Program = Program {
    name: "shadow mask",
    files: &["lib/common.wgsl", "lib/shadows.wgsl", "passes/shadows/mask.wgsl"],
};
pub(crate) const SHADOW_TAA: Program =
    Program { name: "shadow taa", files: &["passes/shadows/taa.wgsl"] };
pub(crate) const SKY_TRANSMITTANCE: Program = Program {
    name: "sky transmittance",
    files: &["lib/atmosphere.wgsl", "passes/sky/transmittance.wgsl"],
};
pub(crate) const SKY_MULTISCATTER: Program = Program {
    name: "sky multiscatter",
    files: &["lib/atmosphere.wgsl", "passes/sky/multiscatter.wgsl"],
};
pub(crate) const SKY_VIEW: Program =
    Program { name: "sky view", files: &["lib/atmosphere.wgsl", "passes/sky/view.wgsl"] };
pub(crate) const SKY_AERIAL: Program =
    Program { name: "sky aerial", files: &["lib/atmosphere.wgsl", "passes/sky/aerial.wgsl"] };
pub(crate) const SKY_PASS: Program = Program {
    name: "sky pass",
    files: &[
        "lib/common.wgsl",
        "lib/fullscreen.wgsl",
        "lib/atmosphere.wgsl",
        "passes/sky/render.wgsl",
    ],
};
pub(crate) const IBL_BRDF_LUT: Program =
    Program { name: "ibl brdf lut", files: &["passes/ibl/brdf_lut.wgsl"] };
pub(crate) const IBL_ENV_CAPTURE: Program = Program {
    name: "ibl env capture",
    files: &["lib/atmosphere.wgsl", "passes/ibl/capture_sky.wgsl"],
};
pub(crate) const IBL_ENV_CAPTURE_EQUIRECT: Program = Program {
    name: "ibl env capture equirect",
    files: &["lib/atmosphere.wgsl", "passes/ibl/capture_equirect.wgsl"],
};
pub(crate) const IBL_PREFILTER: Program =
    Program { name: "ibl prefilter", files: &["passes/ibl/prefilter.wgsl"] };
pub(crate) const IBL_IRRADIANCE_SH: Program =
    Program { name: "ibl irradiance sh", files: &["passes/ibl/irradiance_sh.wgsl"] };
const MAX_ERROR_BYTES: usize = 256;
const ELLIPSIS: &str = "...";

pub(crate) struct Program {
    pub(crate) name: &'static str,
    files: &'static [&'static str],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Sources {
    texts: Vec<(&'static str, String)>,
}

impl Sources {
    pub(crate) fn load() -> Result<Self, ShaderError> {
        #[cfg(debug_assertions)]
        {
            Self::read()
        }
        #[cfg(not(debug_assertions))]
        {
            Ok(Self::built_in())
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn read() -> Result<Self, ShaderError> {
        let texts = FILES
            .iter()
            .map(|&name| files::read(name).map(|text| (name, text)))
            .collect::<Result<_, _>>()?;
        Ok(Self { texts })
    }

    #[cfg(not(debug_assertions))]
    fn built_in() -> Self {
        Self { texts: BUILT_IN.iter().map(|&(name, text)| (name, text.to_owned())).collect() }
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn from_texts(texts: Vec<(&'static str, String)>) -> Self {
        Self { texts }
    }

    pub(crate) fn program(&self, program: &Program) -> Source {
        Source::join(
            program.name,
            program.files.iter().filter_map(|name| {
                self.texts
                    .iter()
                    .find(|(file, _)| file == name)
                    .map(|(file, text)| (*file, text.as_str()))
            }),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderMessage {
    pub file: &'static str,
    pub line: u32,
    pub column: u32,
    pub message: String,
}

impl fmt::Display for ShaderMessage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}:{}:{}: {}",
            self.file,
            self.line,
            self.column,
            sanitize_message(&self.message)
        )
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum ShaderError {
    #[error("{file} can't be read: {reason}")]
    Unreadable { file: &'static str, reason: String },
    #[error("{file} is larger than 1 MiB")]
    TooLarge { file: &'static str },
    #[error("{file} isn't valid UTF-8")]
    NotUtf8 { file: &'static str },
    #[error("the {program} shader has errors: {}", join_messages(.messages))]
    Compile { program: &'static str, messages: Vec<ShaderMessage> },
    #[error("the {program} pipeline failed: {}", sanitize_message(.message))]
    Pipeline { program: &'static str, message: String },
}

impl ShaderError {
    pub(crate) fn pipeline(program: &'static str, message: &str) -> Self {
        Self::Pipeline { program, message: sanitize_message(message) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileLines {
    name: &'static str,
    first: u32,
    count: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    program: &'static str,
    text: String,
    files: Vec<FileLines>,
}

impl Source {
    pub(crate) fn join<'s>(
        program: &'static str,
        parts: impl IntoIterator<Item = (&'static str, &'s str)>,
    ) -> Self {
        let mut text = String::new();
        let mut files = Vec::new();
        let mut first = 1u32;
        for (name, part) in parts {
            let count = u32::try_from(part.lines().count()).unwrap_or(u32::MAX);
            text.push_str(part);
            if !part.is_empty() && !part.ends_with('\n') {
                text.push('\n');
            }
            files.push(FileLines { name, first, count });
            first = first.saturating_add(count);
        }
        Self { program, text, files }
    }

    pub(crate) fn locate(&self, line: u32) -> (&'static str, u32) {
        self.files
            .iter()
            .find(|file| line >= file.first && line - file.first < file.count)
            .map_or((self.program, line), |file| (file.name, line - file.first + 1))
    }

    pub(crate) fn compile(&self, device: &wgpu::Device) -> Result<wgpu::ShaderModule, ShaderError> {
        let scope = ErrorScope::push(device);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(self.program),
            source: wgpu::ShaderSource::Wgsl(self.text.as_str().into()),
        });
        let info = block_on(module.get_compilation_info());
        let scope_error = scope.pop();
        let messages: Vec<ShaderMessage> = info
            .messages
            .iter()
            .filter(|message| message.message_type == wgpu::CompilationMessageType::Error)
            .map(|message| {
                let (line, column) = message
                    .location
                    .map_or((0, 0), |location| (location.line_number, location.line_position));
                let (file, line) = self.locate(line);
                ShaderMessage { file, line, column, message: sanitize_message(&message.message) }
            })
            .collect();
        if !messages.is_empty() {
            return Err(ShaderError::Compile { program: self.program, messages });
        }
        if let Some(error) = scope_error {
            return Err(ShaderError::pipeline(self.program, &error.to_string()));
        }
        Ok(module)
    }
}

fn join_messages(messages: &[ShaderMessage]) -> String {
    messages.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

fn sanitize_message(raw: &str) -> String {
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

    #[test]
    fn lines_map_to_their_files() {
        let source = Source::join(
            "program",
            [
                ("a.wgsl", "a1\na2\n"),
                ("empty.wgsl", ""),
                ("b.wgsl", "b1\nb2\nb3"),
                ("c.wgsl", "c1\n"),
            ],
        );
        let cases = [
            (1, ("a.wgsl", 1)),
            (2, ("a.wgsl", 2)),
            (3, ("b.wgsl", 1)),
            (5, ("b.wgsl", 3)),
            (6, ("c.wgsl", 1)),
            (7, ("program", 7)),
            (0, ("program", 0)),
        ];
        for (line, expected) in cases {
            assert_eq!(source.locate(line), expected, "line {line}");
        }
        assert_eq!(source.text.lines().nth(5), Some("c1"));
    }

    #[test]
    fn shader_errors_strip_source_excerpts_and_cap_length() {
        let compile = ShaderError::Compile {
            program: "opaque",
            messages: vec![ShaderMessage {
                file: "opaque.wgsl",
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
}
