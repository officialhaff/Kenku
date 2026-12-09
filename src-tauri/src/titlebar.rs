//! The window's own title bar: the three buttons at the right of `.topbar`,
//! dragging the window by that bar, and the Windows 11 Snap Layouts flyout.
//!
//! Everything goes through these commands instead of Tauri's `window` JS API on
//! purpose: the panel ships no capability file (`src-tauri/soundboard/` has no
//! `capabilities/`), so `plugin:window|*` calls are denied there while app commands
//! always work. One implementation serves both windows - the same reason
//! `window_fade.rs` exists.
//!
//! Two details are deliberate:
//!
//! * **Minimize and close do different things.** `minimize` is Windows' own
//!   minimize: the window waits in the taskbar (and in Alt+Tab) and comes back when
//!   the user picks it there. `close` fades the window out and hides it in the tray,
//!   where the application - and the audio pipeline with it - keeps running. The
//!   native caption of a normal window behaves the same way, so there is no Win32
//!   subclass intercepting `SC_MINIMIZE` any more.
//! * Snap Layouts hang off `Win+Z`, which the panel can no longer bind
//!   (`hotkey_text.rs` reserves it). The flyout only exists for the *native*
//!   maximize button, so a button drawn by the page has to ask for it, and the only
//!   supported way to ask is that shortcut.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tauri::Window;

/// When the flyout was last asked for, in [`now_ms`].
static LAST_SNAP_MS: AtomicU64 = AtomicU64::new(0);
/// A hover that is still open, or a double event from the same one, must not queue
/// a second flyout.
const SNAP_COOLDOWN_MS: u64 = 900;

/// Milliseconds since the first call - enough for a debounce and it cannot
/// overflow (`u64` milliseconds is ~584 million years).
fn now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Minimize = Windows' own minimize.
///
/// The window keeps its taskbar button and stays in Alt+Tab, which is the whole
/// point of the two buttons doing different things: `close` is the one that hides
/// the app in the tray. Restoring is therefore Windows' job as well - none of the
/// page's fade classes are touched here, so the window comes back exactly as it
/// went down.
#[tauri::command]
pub fn window_minimize(window: Window) {
    if let Err(err) = window.minimize() {
        eprintln!("[titlebar] minimize: {err}");
    }
}

/// Close = whatever the window's `CloseRequested` handler decides. Both windows
/// hide to the tray from there; the tray's `Закрыть приложение` is what really
/// quits, so this stays identical to the native X.
#[tauri::command]
pub fn window_close(window: Window) -> Result<(), String> {
    window.close().map_err(|err| err.to_string())
}

/// Toggles the maximized state and answers with the new one, so the page can swap
/// its glyph without a second round trip.
#[tauri::command]
pub fn window_toggle_maximize(window: Window) -> bool {
    let maximized = window.is_maximized().unwrap_or(false);
    let result = if maximized {
        window.unmaximize()
    } else {
        window.maximize()
    };
    match result {
        Ok(()) => !maximized,
        Err(err) => {
            eprintln!("[titlebar] maximize: {err}");
            maximized
        }
    }
}

/// The truth for the glyph: Windows can maximize or restore on its own (Win+Up,
/// a drag to the screen edge, the taskbar menu) without the page being asked.
#[tauri::command]
pub fn window_is_maximized(window: Window) -> bool {
    window.is_maximized().unwrap_or(false)
}

/// Drags the window. The bar's `mousedown` calls this and Windows runs its own move
/// loop, which is also what makes Aero Snap (drag a borderless window to an edge)
/// snap.
#[tauri::command]
pub fn window_start_drag(window: Window) {
    if let Err(err) = window.start_dragging() {
        eprintln!("[titlebar] drag: {err}");
    }
}

/// Opens the Snap Layouts flyout (Windows 11) for the maximize button.
///
/// Windows paints that flyout for the *native* maximize button only, and has no API
/// to open it; the shortcut is the documented way in. It belongs to the foreground
/// window, so focus first and let Windows settle before the keys arrive.
#[tauri::command]
pub fn window_snap_overlay(window: Window) {
    let now = now_ms();
    let last = LAST_SNAP_MS.load(Ordering::Relaxed);
    if now.saturating_sub(last) < SNAP_COOLDOWN_MS {
        return;
    }
    LAST_SNAP_MS.store(now, Ordering::Relaxed);

    #[cfg(target_os = "windows")]
    {
        // The shortcut belongs to the foreground window, so focus first.
        let _ = window.set_focus();
        // The keys go out from a thread of their own: commands run on the IPC
        // thread, and sleeping there would stall the window while the flyout opens.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            send_snap_shortcut();
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = &window;
}

/// `Win+Z`, then a tap of `Alt` to hide the number badges Windows paints over the
/// layouts.
///
/// This is the same trick `tauri-plugin-decorum` uses through `enigo`; `SendInput`
/// from the `windows` crate is the same call without a second dependency. Windows
/// 10 has no flyout, so there the keys simply do nothing.
#[cfg(target_os = "windows")]
fn send_snap_shortcut() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
        VIRTUAL_KEY, VK_LWIN, VK_MENU, VK_Z,
    };

    fn key(vk: VIRTUAL_KEY, released: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if released {
                        KEYEVENTF_KEYUP
                    } else {
                        KEYBD_EVENT_FLAGS(0)
                    },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    let size = std::mem::size_of::<INPUT>() as i32;
    let open = [
        key(VK_LWIN, false),
        key(VK_Z, false),
        key(VK_Z, true),
        key(VK_LWIN, true),
    ];
    unsafe {
        SendInput(&open, size);
    }

    // Long enough for the flyout to be up, short enough to feel like one gesture.
    std::thread::sleep(Duration::from_millis(50));

    let hide_numbers = [key(VK_MENU, false), key(VK_MENU, true)];
    unsafe {
        SendInput(&hide_numbers, size);
    }
}
