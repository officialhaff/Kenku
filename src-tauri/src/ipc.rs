//! Cross-process "show your window" signals.
//!
//! `kenku.exe` and `kenku-soundboard.exe` are two separate Tauri applications:
//! one cannot `invoke` a command in the other, and there is no shared event loop.
//! The panels therefore talk over the smallest thing Windows offers - a pair of
//! named auto-reset events. Firing one is `SetEvent`; the other process has a
//! thread parked in `WaitForSingleObject` that shows its window when the event
//! signals.
//!
//! Why events and not a pipe or a socket: no framing, no threads inside an async
//! runtime, no extra crate. `CreateEventW`/`SetEvent`/`WaitForSingleObject` come
//! from `windows` features the project already enables, and "open or create" is
//! one function, so both sides use identical code.
//!
//! The processes are per-session (`Local\`), so two Windows users never see each
//! other's windows.

use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};

/// Fired by the soundboard, waited on by `kenku.exe` ("show the DSP window").
pub const SHOW_MAIN: &str = "Local\\kenku-show-main";
/// Fired by `kenku.exe`, waited on by the soundboard ("show the panel").
pub const SHOW_SOUNDBOARD: &str = "Local\\kenku-show-soundboard";
/// Fired after `settings.json` was written, waited on by `kenku.exe`.
///
/// One event per *receiver* on purpose: a named event is auto-reset, so a single
/// `SetEvent` wakes exactly one waiting thread - with one shared name, whichever
/// window woke first would swallow the change and the other would keep the old look.
pub const SETTINGS_CHANGED_DSP: &str = "Local\\kenku-settings-dsp";
/// The same for the panel (`app_settings::watch`).
pub const SETTINGS_CHANGED_PANEL: &str = "Local\\kenku-settings-panel";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Creates the event if it does not exist yet and sets it.
///
/// Best effort by design: a missing listener (the other program is not running)
/// must never make the caller fail, so the result is only useful for logging.
pub fn fire(name: &str) -> bool {
    let name = wide(name);
    unsafe {
        let Ok(handle) = CreateEventW(None, false, false, PCWSTR(name.as_ptr())) else {
            return false;
        };
        let fired = SetEvent(handle).is_ok();
        let _ = CloseHandle(handle);
        fired
    }
}

/// Parks a thread until `name` is fired, then runs `on_ping`.
///
/// The handle is never closed: the thread lives for the whole process, and an
/// event object that is signalled once too often just makes the next wait return
/// immediately (which is exactly the wanted behaviour - the window is shown).
pub fn listen<F>(name: &str, on_ping: F)
where
    F: Fn() + Send + 'static,
{
    let name = name.to_string();
    std::thread::spawn(move || {
        let wide_name = wide(&name);
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR(wide_name.as_ptr())) };
        let Ok(handle) = handle else {
            eprintln!("[ipc] could not create the '{name}' event");
            return;
        };
        loop {
            if unsafe { WaitForSingleObject(handle, INFINITE) } != WAIT_OBJECT_0 {
                eprintln!("[ipc] lost the '{name}' event");
                break;
            }
            on_ping();
        }
    });
}

/// Finds a helper executable that ships next to this one.
///
/// The same walk `HostManager::host_path` does for the VST host: look next to the
/// executable first (`target/debug`, the portable folder, the install dir), then
/// up to five directories up - that is where `cargo` puts binaries relative to a
/// dev build.
pub fn sibling_binary(name: &str) -> Option<PathBuf> {
    let mut dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    for _ in 0..5 {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

/// File name of the soundboard executable for this platform.
pub fn soundboard_exe() -> &'static str {
    if cfg!(windows) {
        "kenku-soundboard.exe"
    } else {
        "kenku-soundboard"
    }
}
