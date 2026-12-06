//! Win32 window-procedure hook for "minimize to tray" - and for hiding the panel.
//!
//! Tao (and therefore Tauri) only reports a minimize *after* Windows has already
//! minimized the window: `WindowEvent::Resized(0x0)` arrives when the window is
//! off the screen, so an animation started there is invisible - on systems with
//! window effects disabled the minimize is instant in the first place. The
//! window procedure is subclassed here to see `WM_SYSCOMMAND`/`SC_MINIMIZE`
//! *first*: the command is swallowed and the window runs the very same fade-out
//! the close button uses before hiding.
//!
//! Both processes use this file. The panel has no tray icon of its own, but it hides
//! exactly like the DSP window - the tray entry and the `Soundboard` tab bring it
//! back, so a minimize that only shrank it into the taskbar would be the odd one out.

use std::sync::OnceLock;

use tauri::{AppHandle, Manager, Window};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, DefWindowProcW, GWLP_WNDPROC, SC_MINIMIZE, SetWindowLongPtrW, WM_SYSCOMMAND,
    WNDPROC,
};

use crate::window_fade;

/// The app has a single window and the hook lives for the whole run, so a static
/// is enough - and it keeps the window procedure free of allocations.
static WINDOW: OnceLock<Window> = OnceLock::new();
/// Window procedure installed by Tao; everything we don't handle goes back to it.
static PREV: OnceLock<WNDPROC> = OnceLock::new();

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // The low four bits of `wParam` carry internal system flags.
    if msg == WM_SYSCOMMAND && (wparam.0 as u32 & 0xFFF0) == SC_MINIMIZE {
        // Swallow the command: Windows must not minimize the window, it has to
        // fade out and hide instead.
        if let Some(window) = WINDOW.get() {
            window_fade::hide(window);
        }
        return LRESULT(0);
    }

    match PREV.get() {
        Some(prev) => unsafe { CallWindowProcW(*prev, hwnd, msg, wparam, lparam) },
        // Defensive: `PREV` is set right after the hook goes in, on this thread.
        None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Installs the hook on the main window. Runs from `Builder::setup`, i.e. on the
/// UI thread, right after the tray icon was created.
pub fn install(app: &AppHandle) -> Result<(), String> {
    let webview_window = app
        .get_webview_window("main")
        .ok_or_else(|| "main window not found".to_string())?;
    let window: Window = webview_window.as_ref().window();

    let hwnd = window.hwnd().map_err(|err| err.to_string())?;
    // Tauri re-exports its own `windows` crate; both `HWND`s wrap the same
    // pointer, so the handle crosses over as a plain pointer.
    let hwnd = HWND(hwnd.0);

    // Set before the hook goes in: messages can only be dispatched by the event
    // loop, and this *is* the event loop thread, so nothing can interleave.
    let _ = WINDOW.set(window);

    let previous = unsafe {
        let proc = wndproc as *const () as usize as isize;
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc)
    };
    if previous == 0 {
        return Err("SetWindowLongPtrW returned no previous window procedure".to_string());
    }
    let previous: WNDPROC = unsafe { std::mem::transmute::<isize, WNDPROC>(previous) };
    let _ = PREV.set(previous);
    Ok(())
}
