#[path = "src/shader/compile.rs"]
mod compile;
#[path = "src/shader/wgsl_fixes.rs"]
mod wgsl_fixes;

use std::{
    env, fs,
    path::{self, Path, PathBuf},
    process::{Command, ExitCode},
};

use compile::{Slangc, compile_all};

const SLANGC_VARIABLE: &str = "RADIA_SLANGC";
const VERSION_FILE: &str = "slang-version.txt";
const SHADERS: &str = "shaders";
const PASSES: &str = "passes";
const EXTENSION: &str = "slang";

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let manifest = PathBuf::from(var("CARGO_MANIFEST_DIR")?);
    let out = PathBuf::from(var("OUT_DIR")?);
    let version_file = manifest.join(VERSION_FILE);
    let version = fs::read_to_string(&version_file)
        .map_err(|error| format!("{} can't be read: {error}", version_file.display()))?
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let executable = slangc_path(&manifest, &version)?;
    check_version(&executable, &version)?;

    let shaders = manifest.join(SHADERS);
    let mut programs = Vec::new();
    collect_programs(&shaders, &shaders.join(PASSES), &mut programs)?;
    programs.sort();
    fs::write(out.join("programs.rs"), programs_source(&programs))
        .map_err(|error| format!("programs.rs can't be written: {error}"))?;

    println!("cargo:rerun-if-changed={VERSION_FILE}");
    println!("cargo:rerun-if-env-changed={SLANGC_VARIABLE}");
    println!("cargo:rustc-env=RADIA_SLANGC_PATH={}", executable.display());

    if env::var_os("CARGO_CFG_DEBUG_ASSERTIONS").is_some() {
        return Ok(());
    }
    println!("cargo:rerun-if-changed={SHADERS}/{PASSES}");
    for directory in directories(&shaders.join(PASSES))? {
        println!("cargo:rerun-if-changed={}", directory.display());
    }
    let slangc = Slangc { executable, shaders };
    let files: Vec<&str> = programs.iter().map(String::as_str).collect();
    let results = compile_all(&slangc, &files, |_| Vec::new());
    let mut failed = false;
    for (program, result) in programs.iter().zip(results) {
        match result {
            Ok(compiled) => {
                fs::write(out.join(wgsl_name(program)), compiled.wgsl)
                    .map_err(|error| format!("{program} output can't be written: {error}"))?;
                for dependency in compiled.dependencies {
                    println!("cargo:rerun-if-changed={}", dependency.display());
                }
            }
            Err(error) => {
                failed = true;
                eprintln!("error: {program} failed to compile\n{error}");
            }
        }
    }
    if failed { Err("Slang compilation failed".to_owned()) } else { Ok(()) }
}

fn var(name: &str) -> Result<String, String> {
    env::var(name).map_err(|error| format!("{name} isn't available: {error}"))
}

fn slangc_path(manifest: &Path, version: &str) -> Result<PathBuf, String> {
    if let Some(path) = env::var_os(SLANGC_VARIABLE) {
        return path::absolute(&path)
            .map_err(|error| format!("{SLANGC_VARIABLE} can't be resolved: {error}"));
    }
    Ok(manifest
        .join("../..")
        .join(".tools/slang")
        .join(version)
        .join("bin")
        .join(format!("slangc{}", env::consts::EXE_SUFFIX)))
}

fn check_version(executable: &Path, version: &str) -> Result<(), String> {
    let missing = || format!("Slang {version} not found; run `just slang`");
    let output = Command::new(executable).arg("-v").output().map_err(|_| missing())?;
    let reported = String::from_utf8_lossy(&output.stdout);
    let reported_err = String::from_utf8_lossy(&output.stderr);
    if reported.trim() == version || reported_err.trim() == version {
        Ok(())
    } else {
        Err(missing())
    }
}

fn collect_programs(
    root: &Path,
    directory: &Path,
    programs: &mut Vec<String>,
) -> Result<(), String> {
    let entries = fs::read_dir(directory)
        .map_err(|error| format!("{} can't be read: {error}", directory.display()))?;
    for entry in entries {
        let path = entry
            .map_err(|error| format!("{} can't be read: {error}", directory.display()))?
            .path();
        if path.is_dir() {
            collect_programs(root, &path, programs)?;
        } else if path.extension().is_some_and(|extension| extension == EXTENSION) {
            let relative = path.strip_prefix(root).map_err(|error| {
                format!("{} is outside the shaders folder: {error}", path.display())
            })?;
            programs.push(
                relative
                    .components()
                    .map(|component| component.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/"),
            );
        }
    }
    Ok(())
}

fn directories(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let entries =
        fs::read_dir(root).map_err(|error| format!("{} can't be read: {error}", root.display()))?;
    for entry in entries {
        let path =
            entry.map_err(|error| format!("{} can't be read: {error}", root.display()))?.path();
        if path.is_dir() {
            found.extend(directories(&path)?);
            found.push(path);
        }
    }
    Ok(found)
}

fn program_stem(file: &str) -> &str {
    let without_passes = file.strip_prefix("passes/").unwrap_or(file);
    without_passes.strip_suffix(".slang").unwrap_or(without_passes)
}

fn wgsl_name(file: &str) -> String {
    format!("{}.wgsl", program_stem(file).replace('/', "-"))
}

fn programs_source(programs: &[String]) -> String {
    let mut source = String::new();
    let mut names = Vec::new();
    for file in programs {
        let stem = program_stem(file);
        let constant = stem.replace(['/', '-'], "_").to_uppercase();
        let output = wgsl_name(file);
        source.push_str(&format!(
            "pub(crate) const {constant}: Program = Program {{\n    name: \"{stem}\",\n    \
             #[cfg(any(debug_assertions, test))]\n    file: \"{file}\",\n    \
             #[cfg(not(debug_assertions))]\n    wgsl: include_str!(concat!(env!(\"OUT_DIR\"), \"/{output}\")),\n}};\n"
        ));
        names.push(constant);
    }
    source.push_str(&format!(
        "#[cfg(any(debug_assertions, test))]\npub(crate) const ALL: [&Program; {}] = [{}];\n",
        names.len(),
        names.iter().map(|name| format!("&{name}")).collect::<Vec<_>>().join(", ")
    ));
    source
}
