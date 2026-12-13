#[cfg(any(debug_assertions, test))]
use std::path::PathBuf;
#[cfg(debug_assertions)]
use std::{collections::HashMap, sync::Arc, time::Instant};

#[cfg(debug_assertions)]
use tracing::info;

#[cfg(any(debug_assertions, test))]
use super::compile::Slangc;
#[cfg(debug_assertions)]
use super::{
    ALL,
    compile::{self, CompileError},
    diagnostics::slangc_messages,
    files::{self, Tree},
};
use super::{Program, ShaderError};

#[cfg(debug_assertions)]
#[derive(Debug, Clone)]
struct Compiled {
    wgsl: Arc<str>,
    dependencies: Arc<[PathBuf]>,
}

#[derive(Debug, Clone)]
pub(crate) struct Sources {
    #[cfg(debug_assertions)]
    tree: Arc<Tree>,
    #[cfg(debug_assertions)]
    compiled: HashMap<&'static str, Compiled>,
}

impl Sources {
    pub(crate) fn load() -> Result<Self, ShaderError> {
        #[cfg(debug_assertions)]
        {
            Self::rebuild(None, files::read_tree()?)
        }
        #[cfg(not(debug_assertions))]
        {
            Ok(Self {})
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn rebuild(previous: Option<&Self>, tree: Arc<Tree>) -> Result<Self, ShaderError> {
        let started = Instant::now();
        let changed =
            previous.map_or_else(Vec::new, |previous| files::changed(&previous.tree, &tree));
        let stale: Vec<&Program> = ALL
            .iter()
            .copied()
            .filter(|program| previous.is_none_or(|previous| previous.is_stale(program, &changed)))
            .collect();
        let programs: Vec<&str> = stale.iter().map(|program| program.file).collect();
        let results = compile::compile_all(&slangc(), &programs, |_| Vec::new());
        let mut compiled = previous.map(|previous| previous.compiled.clone()).unwrap_or_default();
        for (program, result) in stale.iter().zip(results) {
            let output = result.map_err(|error| shader_error(program, error))?;
            compiled.insert(
                program.file,
                Compiled { wgsl: output.wgsl.into(), dependencies: output.dependencies.into() },
            );
        }
        info!(
            programs = stale.len(),
            elapsed_ms = started.elapsed().as_secs_f64() * 1000.0,
            "compiled Slang shaders"
        );
        Ok(Self { tree, compiled })
    }

    #[cfg(all(test, debug_assertions))]
    pub(crate) fn from_tree(tree: Arc<Tree>) -> Self {
        Self { tree, compiled: HashMap::new() }
    }

    pub(crate) fn wgsl(&self, program: &Program) -> Result<&str, ShaderError> {
        #[cfg(debug_assertions)]
        {
            self.compiled
                .get(program.file)
                .map(|compiled| &*compiled.wgsl)
                .ok_or_else(|| ShaderError::pipeline(program.name, "the program wasn't compiled"))
        }
        #[cfg(not(debug_assertions))]
        {
            Ok(program.wgsl)
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn tree(&self) -> &Arc<Tree> {
        &self.tree
    }

    #[cfg(debug_assertions)]
    fn is_stale(&self, program: &Program, changed: &[String]) -> bool {
        self.compiled.get(program.file).is_none_or(|compiled| {
            compiled
                .dependencies
                .iter()
                .any(|dependency| changed.iter().any(|file| dependency.ends_with(file)))
        })
    }
}

#[cfg(any(debug_assertions, test))]
pub(super) fn slangc() -> Slangc {
    Slangc {
        executable: PathBuf::from(env!("SLANGC_PATH")),
        shaders: PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/shaders")),
    }
}

#[cfg(debug_assertions)]
fn shader_error(program: &Program, error: CompileError) -> ShaderError {
    match error {
        CompileError::Rejected(diagnostics) => ShaderError::Compile {
            program: program.name,
            messages: slangc_messages(&diagnostics, program.file),
        },
        other => ShaderError::Compiler { program: program.name, reason: other.to_string() },
    }
}
