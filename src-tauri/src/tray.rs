//! System-tray icon: the window's second home.
//!
//! Closing or minimizing the window only hides it - the process keeps running
//! (and so does the audio pipeline). The tray menu is the only place that
//! really quits the application, and its two window entries are the two halves of
//! the product: `DSP` (this window) and `Soundboard` (the panel process).
//!
//! The transport deliberately has no tray entries: Start/Stop belong to the window,
//! where the device pickers and the level meters that explain what they do are in
//! front of the user.
//!
//! Hiding is animated, and the animation is shared with the panel: the page fades
//! itself out (`window-hide` in `window_fade.rs`) and the window is hidden a moment
//! later. Showing it again fades the content back in (`window-show`).

use std::sync::atomic::{AtomicBool, Ordering};

use tauri::menu::{IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::{App, AppHandle, Manager, Wry};

use crate::window_fade;

/// Menu item ids, as they arrive in [`MenuEvent::id`].
const ITEM_DSP: &str = "tray-dsp";
const ITEM_SOUNDBOARD: &str = "tray-soundboard";
const ITEM_QUIT: &str = "tray-quit";

/// Identifier of the tray icon inside Tauri (not the text in the tray; the
/// tooltip is set on the builder).
const TRAY_ID: &str = "kenku-tray";

/// Set right before [`AppHandle::exit`], so the window's `CloseRequested`
/// handler can tell "hide to the tray" apart from "really quit".
#[derive(Default)]
pub struct QuitRequested(pub AtomicBool);

/// Proof that the tray icon exists, registered as managed state once it was
/// created. Its presence is what tells the window handlers that hiding the
/// window is safe - there is an icon to bring it back.
pub struct Tray;

/// Builds the tray icon and its menu. Call from `Builder::setup`, where the
/// icons from `tauri.conf.json` are already available.
pub fn setup(app: &App) -> tauri::Result<()> {
    let dsp = MenuItem::with_id(app, ITEM_DSP, "DSP", true, None::<&str>)?;
    let soundboard = MenuItem::with_id(app, ITEM_SOUNDBOARD, "Soundboard", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, ITEM_QUIT, "Закрыть приложение", true, None::<&str>)?;

    let items: [&dyn IsMenuItem<Wry>; 4] = [&dsp, &soundboard, &separator, &quit];
    let menu = Menu::with_items(app, &items)?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("kenku")
        .menu(&menu)
        // A single click on the icon opens the menu (the two windows and Quit
        // live there); a double click brings the DSP window back.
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
    app.manage(Tray);
    Ok(())
}

fn on_menu_event(app: &AppHandle, event: MenuEvent) {
    match event.id().as_ref() {
        ITEM_DSP => show_window(app),
        // The panel is a different process: the same call the `Soundboard` tab in
        // the window makes - start it if it is not up, then let it show itself.
        ITEM_SOUNDBOARD => {
            if let Err(err) = crate::show_soundboard(app) {
                eprintln!("[app] soundboard did not open: {err}");
            }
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

/// Restores the hidden (and possibly still "minimized") window and focuses it.
pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        window_fade::show(&window);
    }
}
