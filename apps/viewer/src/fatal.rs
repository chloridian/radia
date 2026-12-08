#[cfg(target_os = "windows")]
use std::ptr;
use std::{io, thread};

use tracing::error;
#[cfg(target_os = "windows")]
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

pub fn show_before_event_loop(message: &str) {
    error!(reason = %message, "fatal error");
    #[cfg(target_os = "windows")]
    message_box(message);
    #[cfg(not(target_os = "windows"))]
    eprintln!("Radia can't continue: {message}");
}

#[cfg(target_os = "windows")]
pub fn spawn_dialog(message: String, closed: impl FnOnce() + Send + 'static) -> io::Result<bool> {
    thread::Builder::new().name("fatal error".to_owned()).spawn(move || {
        message_box(&message);
        closed();
    })?;
    Ok(true)
}

#[cfg(not(target_os = "windows"))]
pub fn spawn_dialog(message: String, _closed: impl FnOnce() + Send + 'static) -> io::Result<bool> {
    eprintln!("Radia can't continue: {message}");
    Ok(false)
}

#[cfg(target_os = "windows")]
fn message_box(message: &str) {
    let text: Vec<u16> =
        format!("Radia can't continue.\n\n{message}").encode_utf16().chain([0]).collect();
    let title: Vec<u16> = "Radia".encode_utf16().chain([0]).collect();
    // SAFETY: `text` and `title` are valid NUL-terminated UTF-16 buffers that outlive the call.
    let result = unsafe {
        MessageBoxW(ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR)
    };
    if result == 0 {
        let error = io::Error::last_os_error();
        error!(%error, "the error message couldn't be shown");
    }
}
