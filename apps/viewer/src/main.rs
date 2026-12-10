mod app;
mod benchmark;
mod captures;
mod environment;
mod fatal;
mod frames;
mod input;
mod loading;
mod logs;
mod mcp_bridge;
mod navigation;
mod scene;
mod settings;
mod test_scenes;
mod ui;
mod viewer;
mod views;

use std::{env, ffi::OsString, path::PathBuf, process::ExitCode, sync::Arc};

use tracing::warn;
use winit::event_loop::EventLoop;

use crate::{
    app::{App, AppEvent},
    logs::LogBuffer,
};

const MCP_FLAG: &str = "--mcp";
const HEADLESS_FLAG: &str = "--headless";
const MAP_FLAG: &str = "--map";
const PROJECT_FLAG: &str = "--proj";
const PROJECT_SHORT_FLAG: &str = "-p";
const SET_FLAG: &str = "--set";

#[derive(Clone, Debug)]
pub struct Launch {
    pub mcp: bool,
    pub headless: bool,
    pub map: Option<String>,
    pub project: Option<PathBuf>,
    pub set: Vec<String>,
}

impl Launch {
    fn from_args() -> Self {
        Self::parse(env::args_os().skip(1))
    }

    fn parse(args: impl IntoIterator<Item = OsString>) -> Self {
        let mut headless = false;
        let mut mcp_flag = false;
        let mut map = None;
        let mut project = None;
        let mut set = Vec::new();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if arg == HEADLESS_FLAG {
                headless = true;
            } else if arg == MCP_FLAG {
                mcp_flag = true;
            } else if arg == MAP_FLAG {
                match args.next() {
                    Some(value) => match value.into_string() {
                        Ok(value) => map = Some(value),
                        Err(_) => warn!(
                            flag = MAP_FLAG,
                            "flag value isn't valid UTF-8, so it was ignored"
                        ),
                    },
                    None => warn!(flag = MAP_FLAG, "flag needs a value, so it was ignored"),
                }
            } else if arg == PROJECT_FLAG || arg == PROJECT_SHORT_FLAG {
                match args.next() {
                    Some(value) => project = Some(PathBuf::from(value)),
                    None => warn!(
                        flag = %arg.to_string_lossy(),
                        "flag needs a value, so it was ignored"
                    ),
                }
            } else if arg == SET_FLAG {
                set.push(
                    args.next()
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                );
            }
        }
        if headless && !cfg!(debug_assertions) {
            warn!(flag = HEADLESS_FLAG, "flag only works in dev builds, so it was ignored");
        }
        let headless = headless && cfg!(debug_assertions);
        let mcp = cfg!(debug_assertions) || mcp_flag;
        Self { mcp, headless, map, project, set }
    }
}

fn main() -> ExitCode {
    let logs = logs::init();
    let launch = Launch::from_args();
    let headless = launch.headless;
    match run(logs, launch) {
        Ok(code) => code,
        Err(error) if headless => {
            let error = format!("{error:#}");
            tracing::error!(%error, "the engine couldn't run");
            ExitCode::FAILURE
        }
        Err(error) => {
            fatal::show_before_event_loop(&format!("{error:#}"));
            ExitCode::FAILURE
        }
    }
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

    fn parse(args: &[&str]) -> Launch {
        Launch::parse(args.iter().map(OsString::from))
    }

    #[test]
    fn project_flags_take_the_next_argument() {
        for flag in [PROJECT_FLAG, PROJECT_SHORT_FLAG] {
            let launch = parse(&[flag, "games/demo", "--set", "a=1"]);
            assert_eq!(launch.project, Some(PathBuf::from("games/demo")), "{flag}");
            assert_eq!(launch.set, ["a=1"], "{flag}");
        }
    }

    #[test]
    fn project_flags_without_a_value_are_ignored() {
        for flag in [PROJECT_FLAG, PROJECT_SHORT_FLAG] {
            assert_eq!(parse(&[flag]).project, None, "{flag}");
        }
    }
}
