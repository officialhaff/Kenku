//! System-tray icon: the window's second home.
//!
//! Closing or minimizing the window only hides it - the process keeps running
//! (and so does the audio pipeline). The tray menu is the only place that
//! really quits the application, and its Start/Stop entries are forwarded to
//! the webview (`tray-start` / `tray-stop`) so the device picks, the transport
//! buttons and the status line stay in sync with the engine.
//!
//! Hiding is animated: the page fades itself out (`window-hide`) and the window
//! is hidden a moment later, so closing feels like the window slides into the
//! tray instead of vanishing. The same class fades the content back in when the
//! tray shows the window again (`window-show`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::menu::{IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle, Emitter, Manager, State, Wry};

/// Menu item ids, as they arrive in [`MenuEvent::id`].
const ITEM_OPEN: &str = "tray-open";
const ITEM_START: &str = "tray-start";
const ITEM_STOP: &str = "tray-stop";
const ITEM_QUIT: &str = "tray-quit";

/// Events the webview listens to (`src/main.js`).
pub const EVENT_START: &str = "tray-start";
pub const EVENT_STOP: &str = "tray-stop";
pub const EVENT_HIDE: &str = "window-hide";
pub const EVENT_SHOW: &str = "window-show";

/// Length of the fade in `styles.css` (`transition: opacity 0.16s`). The window
/// is hidden a little later, so the animation is never cut off mid-way.
const HIDE_ANIMATION: Duration = Duration::from_millis(190);

/// Identifier of the tray icon inside Tauri (not the text in the tray; the
/// tooltip is set on the builder).
const TRAY_ID: &str = "kenku-tray";

/// Set right before [`AppHandle::exit`], so the window's `CloseRequested`
/// handler can tell "hide to the tray" apart from "really quit".
#[derive(Default)]
pub struct QuitRequested(pub AtomicBool);

/// Handles of the transport items, kept so they can be enabled/disabled while
/// the pipeline starts and stops. Registered as managed state only when the
/// tray icon was created: its presence is what tells the window handlers that
/// hiding it is safe (there is an icon to bring it back).
pub struct TrayMenu {
    start: MenuItem<Wry>,
    stop: MenuItem<Wry>,
}

/// Builds the tray icon and its menu. Call from `Builder::setup`, where the
/// icons from `tauri.conf.json` are already available.
pub fn setup(app: &App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, ITEM_OPEN, "Открыть kenku", true, None::<&str>)?;
    let start = MenuItem::with_id(app, ITEM_START, "Start", true, None::<&str>)?;
    // Nothing to stop before the first start.
    let stop = MenuItem::with_id(app, ITEM_STOP, "Stop", false, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, ITEM_QUIT, "Закрыть приложение", true, None::<&str>)?;

    let items: [&dyn IsMenuItem<Wry>; 5] = [&open, &start, &stop, &separator, &quit];
    let menu = Menu::with_items(app, &items)?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("kenku")
        .menu(&menu)
        // A single click on the icon opens the menu (Start / Stop / Quit live
        // there); a double click brings the window back.
        .show_menu_on_left_click(true)
        .on_menu_event(on_menu_event)
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                }
            ) {
                show_window(tray.app_handle());
            }
        });

    // The same icon the window and the taskbar use; the bundle config always
    // provides one, but a missing icon must not take the tray down.
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    builder.build(app)?;
    app.manage(TrayMenu { start, stop });
    Ok(())
}

fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    match event.id().as_ref() {
        ITEM_OPEN => show_window(app),
        // The webview owns the device selection and the UI state, so it is the
        // one that actually starts and stops the engine.
        ITEM_START => {
            let _ = app.emit(EVENT_START, ());
        }
        ITEM_STOP => {
            let _ = app.emit(EVENT_STOP, ());
        }
        ITEM_QUIT => quit(app),
        _ => {}
    }
}

/// The one place that really exits. The window is closed first, so the webview
/// (and WebView2 with it) tears itself down in the order it expects; the app
/// then exits on its own because the last window is gone. Closing the window is
/// normally intercepted - `QuitRequested` is what makes it real.
pub fn quit(app: &AppHandle) {
    if let Some(state) = app.try_state::<QuitRequested>() {
        state.0.store(true, Ordering::SeqCst);
    }

    match app.get_webview_window("main") {
        Some(window) => {
            // `exit` is only a fallback: a window that cannot be closed (already
            // destroyed, a broken webview) must still let the user out.
            if window.close().is_err() {
                app.exit(0);
            }
        }
        None => app.exit(0),
    }
}

/// Fades the window out and hides it. Closing the window must not feel like the
/// app died, so it fades into the tray instead of vanishing. The page does the
/// fading (`is-window-hidden` in `styles.css`); this only waits for it.
pub fn hide_to_tray(window: &tauri::Window) {
    // Already gone from the screen: nothing to animate.
    if !window.is_visible().unwrap_or(true) {
        let _ = window.hide();
        return;
    }

    let _ = window.emit(EVENT_HIDE, ());

    let window = window.clone();
    // The window handle is the only thing the timer needs, and hiding runs off
    // the event loop anyway - a one-shot thread keeps this dependency-free.
    std::thread::spawn(move || {
        std::thread::sleep(HIDE_ANIMATION);
        let _ = window.hide();
    });
}

/// Hides the window right away but still leaves the page in its faded-out state,
/// so the next show animates. Used when Windows has already minimized the window
/// and its own animation is the one the user sees.
pub fn hide_now(window: &tauri::Window) {
    let _ = window.emit(EVENT_HIDE, ());
    let _ = window.hide();
}

/// Restores the hidden (and possibly still "minimized") window and focuses it.
pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        // Order matters: `show` first, then `unminimize` - a window that was
        // minimized before being hidden comes back minimized otherwise.
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        // The page is still transparent from the hide animation; this fades it
        // back in.
        let _ = window.emit(EVENT_SHOW, ());
    }
}

/// Keeps the transport entries in the menu honest: only one of Start/Stop is
/// clickable at a time. Called by the webview whenever the pipeline state
/// changes (`setRunning` in `src/main.js`).
#[tauri::command]
pub fn set_tray_running(menu: State<'_, TrayMenu>, running: bool) {
    let _ = menu.start.set_enabled(!running);
    let _ = menu.stop.set_enabled(running);
}
