mod app;
mod benchmark;
mod captures;
mod fatal;
mod frames;
mod input;
mod logs;
mod mcp_bridge;
mod navigation;
mod scene;
mod settings;
mod test_scene;
mod ui;
mod viewer;

use std::{env, process::ExitCode, sync::Arc};

use tracing::warn;
use winit::event_loop::EventLoop;

use crate::{
    app::{App, AppEvent},
    logs::LogBuffer,
};

const MCP_FLAG: &str = "--mcp";
const HEADLESS_FLAG: &str = "--headless";

#[derive(Clone, Copy, Debug)]
pub struct Launch {
    pub mcp: bool,
    pub headless: bool,
}

impl Launch {
    fn from_args() -> Self {
        let flag = |name: &str| env::args_os().skip(1).any(|arg| arg == name);
        let headless = flag(HEADLESS_FLAG);
        if headless && !cfg!(debug_assertions) {
            warn!("{HEADLESS_FLAG} only works in dev builds, so it was ignored");
        }
        let headless = headless && cfg!(debug_assertions);
        let mcp = cfg!(debug_assertions) || flag(MCP_FLAG);
        Self { mcp, headless }
    }
}

fn main() -> ExitCode {
    let logs = logs::init();
    let launch = Launch::from_args();
    match run(logs, launch) {
        Ok(code) => code,
        Err(error) if launch.headless => {
            tracing::error!("{error:#}");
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
