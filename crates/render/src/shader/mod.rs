#[cfg(any(debug_assertions, test))]
mod compile;
mod diagnostics;
#[cfg(debug_assertions)]
mod files;
#[cfg(debug_assertions)]
mod reload;
mod sources;
#[cfg(any(debug_assertions, test))]
mod wgsl_fixes;

use std::{borrow::Cow, fmt};

use diagnostics::sanitize_message;
use futures_executor::block_on;
#[cfg(debug_assertions)]
pub(crate) use reload::{Reload, Reloader};
pub(crate) use sources::Sources;
use thiserror::Error;

use crate::device::ErrorScope;

include!(concat!(env!("OUT_DIR"), "/programs.rs"));

pub(crate) struct Program {
    pub(crate) name: &'static str,
    #[cfg(any(debug_assertions, test))]
    file: &'static str,
    #[cfg(not(debug_assertions))]
    wgsl: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderMessage {
    pub file: String,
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
    Unreadable { file: String, reason: String },
    #[error("{file} is larger than 1 MiB")]
    TooLarge { file: String },
    #[error("{file} isn't valid UTF-8")]
    NotUtf8 { file: String },
    #[error("the {program} shader has errors: {}", join_messages(.messages))]
    Compile { program: &'static str, messages: Vec<ShaderMessage> },
    #[error("the {program} shader can't be compiled: {}", sanitize_message(.reason))]
    Compiler { program: &'static str, reason: String },
    #[error("the {program} pipeline failed: {}", sanitize_message(.message))]
    Pipeline { program: &'static str, message: String },
}

impl ShaderError {
    pub(crate) fn pipeline(program: &'static str, message: &str) -> Self {
        Self::Pipeline { program, message: sanitize_message(message) }
    }
}

pub(crate) fn create_module(
    device: &wgpu::Device,
    program: &Program,
    sources: &Sources,
) -> Result<wgpu::ShaderModule, ShaderError> {
    let wgsl = sources.wgsl(program)?;
    let scope = ErrorScope::push(device);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(program.name),
        source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(wgsl)),
    });
    let info = block_on(module.get_compilation_info());
    let scope_error = scope.pop();
    let messages: Vec<String> = info
        .messages
        .iter()
        .filter(|message| message.message_type == wgpu::CompilationMessageType::Error)
        .map(|message| sanitize_message(&message.message))
        .collect();
    if !messages.is_empty() {
        return Err(ShaderError::pipeline(program.name, &messages.join("; ")));
    }
    if let Some(error) = scope_error {
        return Err(ShaderError::pipeline(program.name, &error.to_string()));
    }
    Ok(module)
}

fn join_messages(messages: &[ShaderMessage]) -> String {
    messages.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
}

#[cfg(test)]
mod compile_tests;
#[cfg(test)]
mod frame_decode_tests;
#[cfg(test)]
mod reflection_tests;
