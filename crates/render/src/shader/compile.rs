use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io, mem,
    num::NonZero,
    path::PathBuf,
    process::{self, Command, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use thiserror::Error;

use super::wgsl_fixes::{self, WgslFixError};

const TIMEOUT: Duration = Duration::from_secs(10);
const POLL_INTERVAL: Duration = Duration::from_millis(5);

static NEXT_RUN: AtomicU64 = AtomicU64::new(0);

pub(crate) struct Slangc {
    pub(crate) executable: PathBuf,
    pub(crate) shaders: PathBuf,
}

pub(crate) struct Compiled {
    pub(crate) wgsl: String,
    pub(crate) dependencies: Vec<PathBuf>,
}

#[derive(Debug, Error)]
pub(crate) enum CompileError {
    #[error("slangc couldn't start: {0}")]
    Spawn(io::Error),
    #[error("slangc didn't finish within {} seconds", TIMEOUT.as_secs())]
    TimedOut,
    #[error("{what}: {source}")]
    Io { what: &'static str, source: io::Error },
    #[error("{0}")]
    Rejected(String),
    #[error(transparent)]
    Fix(#[from] WgslFixError),
}

struct TempFiles {
    wgsl: PathBuf,
    dependencies: PathBuf,
    log: PathBuf,
}

impl TempFiles {
    fn new(program: &str) -> Self {
        let run = NEXT_RUN.fetch_add(1, Ordering::Relaxed);
        let name: String =
            program
                .chars()
                .map(|ch| {
                    if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                        ch
                    } else {
                        '-'
                    }
                })
                .collect();
        let stem = format!("slang-{}-{run}-{name}", process::id());
        let dir = env::temp_dir();
        Self {
            wgsl: dir.join(format!("{stem}.wgsl")),
            dependencies: dir.join(format!("{stem}.dep")),
            log: dir.join(format!("{stem}.log")),
        }
    }
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        for path in [&self.wgsl, &self.dependencies, &self.log] {
            fs::remove_file(path).unwrap_or_default();
        }
    }
}

fn compile(
    slangc: &Slangc,
    program: &str,
    extra_args: &[OsString],
) -> Result<Compiled, CompileError> {
    let files = TempFiles::new(program);
    let log = File::create(&files.log)
        .map_err(|source| CompileError::Io { what: "slangc log can't be created", source })?;
    let log_copy = log
        .try_clone()
        .map_err(|source| CompileError::Io { what: "slangc log can't be shared", source })?;
    let mut child = Command::new(&slangc.executable)
        .current_dir(&slangc.shaders)
        .arg(program)
        .args(["-target", "wgsl", "-I", "."])
        .arg("-o")
        .arg(&files.wgsl)
        .arg("-depfile")
        .arg(&files.dependencies)
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_copy)
        .spawn()
        .map_err(CompileError::Spawn)?;
    let deadline = Instant::now() + TIMEOUT;
    let status = loop {
        match child
            .try_wait()
            .map_err(|source| CompileError::Io { what: "slangc can't be waited on", source })?
        {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                child.kill().unwrap_or_default();
                child.wait().map(|_| ()).unwrap_or_default();
                return Err(CompileError::TimedOut);
            }
            None => thread::sleep(POLL_INTERVAL),
        }
    };
    if !status.success() {
        let diagnostics = fs::read(&files.log)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default();
        return Err(CompileError::Rejected(diagnostics));
    }
    let warnings = fs::read_to_string(&files.log).unwrap_or_default();
    let wgsl = fs::read_to_string(&files.wgsl)
        .map_err(|source| CompileError::Io { what: "slangc output can't be read", source })?;
    let dependencies = fs::read_to_string(&files.dependencies).map_err(|source| {
        CompileError::Io { what: "slangc dependency file can't be read", source }
    })?;
    Ok(Compiled {
        wgsl: wgsl_fixes::apply(program, &wgsl, &warnings)?,
        dependencies: parse_dependencies(&dependencies),
    })
}

pub(crate) fn compile_all(
    slangc: &Slangc,
    programs: &[&str],
    extra_args: impl Fn(&str) -> Vec<OsString> + Sync,
) -> Vec<Result<Compiled, CompileError>> {
    let next = AtomicUsize::new(0);
    let workers = thread::available_parallelism().map_or(1, NonZero::get).min(programs.len());
    let (sender, receiver) = mpsc::channel();
    thread::scope(|scope| {
        for _ in 0..workers {
            let sender = sender.clone();
            let next = &next;
            let extra_args = &extra_args;
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(program) = programs.get(index) else {
                        return;
                    };
                    if sender.send((index, compile(slangc, program, &extra_args(program)))).is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    drop(sender);
    let mut results: Vec<Option<Result<Compiled, CompileError>>> =
        programs.iter().map(|_| None).collect();
    for (index, result) in receiver {
        if let Some(slot) = results.get_mut(index) {
            *slot = Some(result);
        }
    }
    results
        .into_iter()
        .map(|result| {
            result.unwrap_or_else(|| {
                Err(CompileError::Io {
                    what: "a compile worker stopped early",
                    source: io::Error::other("no result"),
                })
            })
        })
        .collect()
}

fn parse_dependencies(depfile: &str) -> Vec<PathBuf> {
    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut chars = depfile.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => match chars.next() {
                Some('\n') | None => push_token(&mut tokens, &mut token),
                Some('\r') => {
                    chars.next();
                    push_token(&mut tokens, &mut token);
                }
                Some(escaped) => token.push(escaped),
            },
            ch if ch.is_whitespace() => push_token(&mut tokens, &mut token),
            ch => token.push(ch),
        }
    }
    push_token(&mut tokens, &mut token);
    tokens.into_iter().skip(1).map(PathBuf::from).collect()
}

fn push_token(tokens: &mut Vec<String>, token: &mut String) {
    if !token.is_empty() {
        tokens.push(mem::take(token));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn depfile_paths_are_unescaped() {
        let depfile =
            "C\\:/tmp/out.wgsl: C\\:\\\\src\\\\a.slang C\\:\\\\src\\\\my\\ dir\\\\b.slang\n";
        assert_eq!(
            parse_dependencies(depfile),
            [PathBuf::from("C:\\src\\a.slang"), PathBuf::from("C:\\src\\my dir\\b.slang")]
        );
    }

    #[test]
    fn depfile_line_continuations_separate_paths() {
        let depfile = "out.wgsl: /a/one.slang \\\n /a/two.slang\n";
        assert_eq!(
            parse_dependencies(depfile),
            [PathBuf::from("/a/one.slang"), PathBuf::from("/a/two.slang")]
        );
    }
}
