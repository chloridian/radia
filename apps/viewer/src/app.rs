use std::{
    mem,
    process::{self, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use render::{CloseOutcome, WakeMain};
use tracing::{error, trace};
use winit::{
    application::ApplicationHandler,
    event::{DeviceEvent, DeviceId, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy},
    window::{Window, WindowId},
};

use crate::{Launch, fatal, logs::LogBuffer, viewer::Viewer};

const CLOSE_LIMIT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug)]
pub enum AppEvent {
    Render,
    DialogClosed,
}

pub struct App {
    proxy: EventLoopProxy<AppEvent>,
    logs: Arc<LogBuffer>,
    launch: Launch,
    woken: Arc<AtomicBool>,
    state: State,
    exit_code: ExitCode,
}

enum State {
    Starting,
    Running(Box<Viewer>),
    Failed { window: Option<Arc<Window>>, timed_out: bool },
    Closed,
}

impl App {
    pub fn new(proxy: EventLoopProxy<AppEvent>, logs: Arc<LogBuffer>, launch: Launch) -> Self {
        Self {
            proxy,
            logs,
            launch,
            woken: Arc::new(AtomicBool::new(false)),
            state: State::Starting,
            exit_code: ExitCode::SUCCESS,
        }
    }

    pub fn exit_code(&self) -> ExitCode {
        self.exit_code
    }

    fn wake(&self) -> WakeMain {
        let proxy = self.proxy.clone();
        let woken = Arc::clone(&self.woken);
        Arc::new(move || {
            if woken.swap(true, Ordering::AcqRel) {
                return;
            }
            if proxy.send_event(AppEvent::Render).is_err() {
                woken.store(false, Ordering::Release);
                trace!("the event loop has closed");
            }
        })
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, message: &str) {
        error!(reason = %message, "fatal error");
        self.exit_code = ExitCode::FAILURE;
        if self.launch.headless {
            let timed_out = match mem::replace(&mut self.state, State::Closed) {
                State::Running(viewer) => viewer.close(CLOSE_LIMIT).0 == CloseOutcome::TimedOut,
                State::Failed { timed_out, .. } => timed_out,
                State::Starting | State::Closed => false,
            };
            self.state = State::Failed { window: None, timed_out };
            self.exit(event_loop);
            return;
        }
        let (window, timed_out) = match mem::replace(&mut self.state, State::Closed) {
            State::Running(viewer) => {
                let (outcome, window) = viewer.close(CLOSE_LIMIT);
                let timed_out = outcome == CloseOutcome::TimedOut;
                if timed_out {
                    error!("the render thread didn't stop after a fatal error");
                }
                window.set_title("Radia: fatal graphics error");
                window.set_visible(true);
                (Some(window), timed_out)
            }
            State::Failed { window, timed_out } => (window, timed_out),
            State::Starting | State::Closed => (None, false),
        };
        let has_window = window.is_some();
        self.state = State::Failed { window, timed_out };
        let proxy = self.proxy.clone();
        let dialog_shown = match fatal::spawn_dialog(message.to_owned(), move || {
            if proxy.send_event(AppEvent::DialogClosed).is_err() {
                trace!("the event loop has closed");
            }
        }) {
            Ok(shown) => shown,
            Err(error) => {
                error!(%error, "the error message couldn't be shown");
                false
            }
        };
        if !has_window && !dialog_shown {
            self.exit(event_loop);
        }
    }

    fn exit(&mut self, event_loop: &ActiveEventLoop) {
        if matches!(self.state, State::Failed { timed_out: true, .. }) {
            error!(threads = "render", "threads didn't stop in time, ending the process");
            process::exit(1);
        }
        self.state = State::Closed;
        event_loop.exit();
    }

    fn close(&mut self, event_loop: &ActiveEventLoop) {
        let state = mem::replace(&mut self.state, State::Closed);
        if let State::Running(viewer) = state
            && viewer.close(CLOSE_LIMIT).0 == CloseOutcome::TimedOut
        {
            error!(threads = "render", "threads didn't stop in time, ending the process");
            process::exit(1);
        }
        event_loop.exit();
    }
}

impl ApplicationHandler<AppEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !matches!(self.state, State::Starting) {
            return;
        }
        match Viewer::start(event_loop, self.wake(), Arc::clone(&self.logs), &self.launch) {
            Ok(viewer) => self.state = State::Running(Box::new(viewer)),
            Err(error) => self.fail(event_loop, &format!("{error:#}")),
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::Render => {
                self.woken.swap(false, Ordering::AcqRel);
                let State::Running(viewer) = &mut self.state else {
                    return;
                };
                match viewer.pump(Instant::now()) {
                    Ok(()) if viewer.quit_requested() => self.close(event_loop),
                    Ok(()) => {}
                    Err(message) => self.fail(event_loop, &message),
                }
            }
            AppEvent::DialogClosed => self.exit(event_loop),
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        match &mut self.state {
            State::Running(viewer) if !viewer.is_main(id) => viewer.window_event(id, &event),
            State::Running(_) if matches!(event, WindowEvent::CloseRequested) => {
                self.close(event_loop);
            }
            State::Running(viewer) => viewer.window_event(id, &event),
            State::Starting | State::Failed { .. } | State::Closed => {
                if let WindowEvent::CloseRequested = event {
                    self.exit(event_loop);
                }
            }
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if let State::Running(viewer) = &mut self.state
            && let DeviceEvent::MouseMotion { delta } = event
        {
            viewer.mouse_motion(delta);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let State::Running(viewer) = &mut self.state else {
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        };
        if let Err(message) = viewer.begin(event_loop, Instant::now()) {
            self.fail(event_loop, &message);
            event_loop.set_control_flow(ControlFlow::Wait);
            return;
        }
        event_loop.set_control_flow(match viewer.wake_at() {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }
}
