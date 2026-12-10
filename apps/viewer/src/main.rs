mod app;
mod benchmark;
mod captures;
mod environment;
mod fatal;
mod folder_picker;
mod frames;
mod input;
mod loading;
mod logs;
mod mcp_bridge;
mod navigation;
mod scene;
mod scene_environment;
mod settings;
mod test_scenes;
mod ui;
mod viewer;
mod views;

use std::{env, ffi::OsString, path::PathBuf, process::ExitCode, sync::Arc};

use anyhow::bail;
use tracing::warn;
use winit::event_loop::EventLoop;

use crate::{
    app::{App, AppEvent},
    logs::LogBuffer,
};

const MCP_FLAG: &str = "--mcp";
const HEADLESS_FLAG: &str = "--headless";
const SCENE_FLAG: &str = "--scene";
const SCENE_SHORT_FLAG: &str = "-s";
const PROJECT_FLAG: &str = "--proj";
const PROJECT_SHORT_FLAG: &str = "-p";
const CVAR_PREFIX: char = '+';

#[derive(Clone, Debug)]
pub struct Launch {
    pub mcp: bool,
    pub headless: bool,
    pub scene: Option<String>,
    pub project: Option<PathBuf>,
    pub cvars: Vec<(String, String)>,
}

impl Launch {
    fn from_args() -> anyhow::Result<Self> {
        Self::parse(env::args_os().skip(1))
    }

    fn parse(args: impl IntoIterator<Item = OsString>) -> anyhow::Result<Self> {
        let mut headless = false;
        let mut mcp_flag = false;
        let mut scene = None;
        let mut project = None;
        let mut cvars = Vec::new();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == HEADLESS_FLAG {
                headless = true;
            } else if arg == MCP_FLAG {
                mcp_flag = true;
            } else if arg == SCENE_FLAG || arg == SCENE_SHORT_FLAG {
                match args.next() {
                    Some(value) => match value.into_string() {
                        Ok(value) => scene = Some(value),
                        Err(_) => warn!(
                            flag = %arg.to_string_lossy(),
                            "flag value isn't valid UTF-8, so it was ignored"
                        ),
                    },
                    None => warn!(
                        flag = %arg.to_string_lossy(),
                        "flag needs a value, so it was ignored"
                    ),
                }
            } else if arg == PROJECT_FLAG || arg == PROJECT_SHORT_FLAG {
                match args.next() {
                    Some(value) => project = Some(PathBuf::from(value)),
                    None => warn!(
                        flag = %arg.to_string_lossy(),
                        "flag needs a value, so it was ignored"
                    ),
                }
            } else if let Some(name) = arg.to_str().and_then(|arg| arg.strip_prefix(CVAR_PREFIX)) {
                cvars.push((name.to_owned(), cvar_value(name, args.next())?));
            }
        }
        if headless && !cfg!(debug_assertions) {
            warn!(flag = HEADLESS_FLAG, "flag only works in dev builds, so it was ignored");
        }
        let headless = headless && cfg!(debug_assertions);
        let mcp = cfg!(debug_assertions) || mcp_flag;
        Ok(Self { mcp, headless, scene, project, cvars })
    }
}

fn cvar_value(name: &str, value: Option<OsString>) -> anyhow::Result<String> {
    if name.is_empty() {
        bail!("`{CVAR_PREFIX}` needs a cvar name right after it, as in `+r.vsync false`");
    }
    let Some(value) = value else {
        bail!("`{CVAR_PREFIX}{name}` needs a value after it");
    };
    let Some(value) = value.to_str() else {
        bail!("the value of `{CVAR_PREFIX}{name}` isn't valid UTF-8");
    };
    if value.starts_with(CVAR_PREFIX) {
        bail!("`{CVAR_PREFIX}{name}` needs a value, and the next argument is `{value}`");
    }
    Ok(value.to_owned())
}

fn main() -> ExitCode {
    let logs = logs::init();
    let launch = match Launch::from_args() {
        Ok(launch) => launch,
        Err(error) => {
            let headless = cfg!(debug_assertions) && env::args_os().any(|arg| arg == HEADLESS_FLAG);
            return report_failure(headless, &error);
        }
    };
    let headless = launch.headless;
    match run(logs, launch) {
        Ok(code) => code,
        Err(error) => report_failure(headless, &error),
    }
}

fn report_failure(headless: bool, error: &anyhow::Error) -> ExitCode {
    let error = format!("{error:#}");
    if headless {
        tracing::error!(%error, "the engine couldn't run");
    } else {
        fatal::show_before_event_loop(&error);
    }
    ExitCode::FAILURE
}

fn run(logs: Arc<LogBuffer>, launch: Launch) -> anyhow::Result<ExitCode> {
    profiler::frame_thread();
    let event_loop = EventLoop::<AppEvent>::with_user_event().build()?;
    let mut app = App::new(event_loop.create_proxy(), logs, launch);
    event_loop.run_app(&mut app)?;
    Ok(app.exit_code())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> anyhow::Result<Launch> {
        Launch::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn project_flags_take_the_next_argument() {
        for flag in [PROJECT_FLAG, PROJECT_SHORT_FLAG] {
            let launch = parse(&[flag, "games/demo"]).expect("parsing failed");
            assert_eq!(launch.project, Some(PathBuf::from("games/demo")), "{flag}");
        }
    }

    #[test]
    fn project_flags_without_a_value_are_ignored() {
        for flag in [PROJECT_FLAG, PROJECT_SHORT_FLAG] {
            assert_eq!(parse(&[flag]).expect("parsing failed").project, None, "{flag}");
        }
    }

    #[test]
    fn scene_flags_take_the_next_argument() {
        for flag in [SCENE_FLAG, SCENE_SHORT_FLAG] {
            let launch = parse(&[flag, "scenes/demo.scn"]).expect("parsing failed");
            assert_eq!(launch.scene.as_deref(), Some("scenes/demo.scn"), "{flag}");
        }
    }

    #[test]
    fn cvar_entries_take_the_next_argument_and_mix_with_flags() {
        let launch = parse(&[
            "+r.vsync",
            "false",
            "-p",
            "games/demo",
            "+env.sun.color",
            "1 0.9 0.8",
            "--headless",
            "+camera.fov",
            "90",
        ])
        .expect("parsing failed");
        let expected = [("r.vsync", "false"), ("env.sun.color", "1 0.9 0.8"), ("camera.fov", "90")];
        let expected: Vec<_> =
            expected.iter().map(|(name, value)| (name.to_string(), value.to_string())).collect();
        assert_eq!(launch.cvars, expected);
        assert_eq!(launch.project, Some(PathBuf::from("games/demo")));
    }

    #[test]
    fn cvar_values_may_start_with_a_dash() {
        let launch =
            parse(&["+env.sun.azimuth", "-30", "+camera.fov", "--5"]).expect("parsing failed");
        let expected = [
            ("env.sun.azimuth".to_owned(), "-30".to_owned()),
            ("camera.fov".to_owned(), "--5".to_owned()),
        ];
        assert_eq!(launch.cvars, expected);
    }

    #[test]
    fn bad_cvar_entries_fail_and_name_the_entry() {
        let cases: [(&[&str], &str); 4] = [
            (&["+r.vsync"], "+r.vsync"),
            (&["+a", "+b", "1"], "+a"),
            (&["--scene", "x", "+a"], "+a"),
            (&["+"], "cvar name"),
        ];
        for (args, detail) in cases {
            let error = parse(args).expect_err("the arguments were accepted");
            let message = format!("{error:#}");
            assert!(message.contains(detail), "{args:?}: {message}");
        }
    }
}
