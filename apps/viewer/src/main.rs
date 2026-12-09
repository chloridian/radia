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

use std::{env, path::PathBuf, process::ExitCode, sync::Arc};

use tracing::warn;
use winit::event_loop::EventLoop;

use crate::{
    app::{App, AppEvent},
    logs::LogBuffer,
};

const MCP_FLAG: &str = "--mcp";
const HEADLESS_FLAG: &str = "--headless";
const MAP_FLAG: &str = "--map";
const LIBRARY_FLAG: &str = "--library";
const SET_FLAG: &str = "--set";

#[derive(Clone, Debug)]
pub struct Launch {
    pub mcp: bool,
    pub headless: bool,
    pub map: Option<String>,
    pub library: Option<PathBuf>,
    pub set: Vec<String>,
}

impl Launch {
    fn from_args() -> Self {
        let mut headless = false;
        let mut mcp_flag = false;
        let mut map = None;
        let mut library = None;
        let mut set = Vec::new();
        let mut args = env::args_os().skip(1);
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
            } else if arg == LIBRARY_FLAG {
                match args.next() {
                    Some(value) => library = Some(PathBuf::from(value)),
                    None => warn!(flag = LIBRARY_FLAG, "flag needs a value, so it was ignored"),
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
        Self { mcp, headless, map, library, set }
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
