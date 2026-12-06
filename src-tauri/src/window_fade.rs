//! Fade-out/fade-in for "hide to the tray".
//!
//! Both windows hide the same way: the page is asked to fade itself out
//! (`window-hide`), the window is hidden a moment later, and `window-show` fades it
//! back in. The fade lives here rather than in `tray.rs` because only one of the two
//! processes owns a tray icon, while *both* have to behave identically: the panel
//! and the DSP window are two tabs of one product, so closing or minimizing either
//! of them has to look the same.
//!
//! The moving part is the page: `body` carries `opacity`/`transform` transitions and
//! the window background sits on `html`, so fading `body` reveals the same dark
//! canvas instead of a white flash (`styles.css`).

use std::time::Duration;

use tauri::{Emitter, WebviewWindow};

/// Events the pages listen to (`src/main.js`, `src/soundboard.js`).
pub const EVENT_HIDE: &str = "window-hide";
pub const EVENT_SHOW: &str = "window-show";

/// Length of the fade in `styles.css` (`transition: opacity 0.16s`). The window is
/// hidden a little later, so the animation is never cut off mid-way.
const HIDE_ANIMATION: Duration = Duration::from_millis(190);

/// Fades the window out and hides it.
///
/// Closing a window must not feel like the program died, so it fades away instead
/// of vanishing. The page does the fading; this only waits for it.
pub fn hide(window: &tauri::Window) {
    // Already gone from the screen: nothing to animate.
    if !window.is_visible().unwrap_or(true) {
        let _ = window.hide();
        return;
    }

    let _ = window.emit(EVENT_HIDE, ());

    let window = window.clone();
    // The window handle is the only thing the timer needs, and hiding runs off the
    // event loop anyway - a one-shot thread keeps this dependency-free.
    std::thread::spawn(move || {
        std::thread::sleep(HIDE_ANIMATION);
        let _ = window.hide();
    });
}

/// Hides the window right away but still leaves the page in its faded-out state, so
/// the next show animates. Used when Windows has already minimized the window and
/// its own animation is the one the user sees.
pub fn hide_now(window: &tauri::Window) {
    let _ = window.emit(EVENT_HIDE, ());
    let _ = window.hide();
}

/// Restores the hidden (and possibly still "minimized") window and focuses it.
pub fn show(window: &WebviewWindow) {
    // Order matters: `show` first, then `unminimize` - a window that was minimized
    // before being hidden comes back minimized otherwise.
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
    // The page is still transparent from the hide animation; this fades it back in.
    let _ = window.emit(EVENT_SHOW, ());
}
