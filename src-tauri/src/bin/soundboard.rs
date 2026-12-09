//! kenku-soundboard - the sound panel.
//!
//! A Tauri application of its own, deliberately: the panel must keep playing
//! while the voice pipeline is stopped, and a crash or a hung decoder here must
//! not take the voice changer down with it. It shares exactly two things with
//! `kenku.exe`:
//!
//! * `routing.json` (`src-tauri/src/routing.rs`) - the devices the DSP window
//!   picked. Everything else (volumes, library, hotkeys) is the panel's own.
//! * the named "show your window" events (`src-tauri/src/ipc.rs`), so the two
//!   tab strips can bring each other to the front.
//!
//! The audio path is `soundboard::{library, decode, player}`: scan a folder,
//! decode a file into PCM once, mix it into the cable's output stream.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[path = "../ipc.rs"]
#[allow(dead_code)] // shared with `lib.rs`, which uses everything here
mod ipc;
// The text side of a hotkey (`"Ctrl+Shift+1"`): shared with `lib.rs`, which
// validates the bindings the settings popup stores.
#[path = "../hotkey_text.rs"]
mod hotkey_text;
// Application settings shared with `lib.rs` (the gear popup writes them, this
// process applies them: the binds below and the colour scheme in the page).
#[path = "../app_settings.rs"]
mod app_settings;
// The Windows startup entry shared with `kenku.exe`: the panel's General tab and
// the DSP window's tray menu show and edit the same registry value.
#[path = "../autostart.rs"]
mod autostart;
#[path = "../routing.rs"]
#[allow(dead_code)] // shared with `lib.rs`, which writes the file
mod routing;
#[path = "../soundboard/mod.rs"]
mod soundboard;
// The close animation (fade into the tray): the same file the DSP window uses, so
// the two tabs hide identically. Minimizing needs no hook any more - it is Windows'
// own minimize and leaves the panel in the taskbar.
#[path = "../window_fade.rs"]
mod window_fade;
// The window's own title bar (`src/titlebar.rs`): the same file `lib.rs` uses,
// because both windows run the same bar.
#[path = "../titlebar.rs"]
mod titlebar;

use tauri::{Manager, State};

use soundboard::device::{self, DeviceList};
use soundboard::hotkeys;
use soundboard::library::SoundEntry;
use soundboard::{Soundboard, SoundboardStatus};

/// Devices, so both windows offer the same list (and the same "· virtual" mark).
#[tauri::command]
fn list_devices() -> DeviceList {
    device::list_devices()
}

#[tauri::command]
fn soundboard_status(state: State<'_, Soundboard>) -> SoundboardStatus {
    state.status()
}

#[tauri::command]
fn soundboard_entries(state: State<'_, Soundboard>) -> Vec<SoundEntry> {
    state.entries()
}

/// What the DSP window last wrote to `routing.json` - the panel starts from it.
#[tauri::command]
fn routing_now(state: State<'_, Soundboard>) -> routing::Routing {
    state.routing()
}

/// The language `settings.json` says both windows speak - the native dialogs below
/// are drawn by Windows and take their titles from the backend's table.
fn dialog_language(app: &tauri::AppHandle) -> String {
    app.try_state::<app_settings::Settings>()
        .map(|state| state.language())
        .unwrap_or_else(|| app_settings::DEFAULT_LANGUAGE.to_string())
}

#[tauri::command]
async fn pick_folder(app: tauri::AppHandle) -> Option<String> {
    let language = dialog_language(&app);
    tauri::async_runtime::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title(app_settings::tr(
                &language,
                "Select a folder with sounds",
                "Выберите папку со звуками",
            ))
            .pick_folder()
            .map(|path| path.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

/// Native multi-select picker for individual sounds - the main way to fill the
/// library. An empty answer means the user cancelled, and the panel keeps its list.
#[tauri::command]
async fn pick_sounds(app: tauri::AppHandle) -> Vec<String> {
    let language = dialog_language(&app);
    tauri::async_runtime::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title(app_settings::tr(&language, "Add sounds", "Добавить звуки"))
            .add_filter(
                app_settings::tr(&language, "Audio", "Аудио"),
                &[
                    "mp3", "wav", "flac", "ogg", "oga", "m4a", "mp4", "aac", "aif", "aiff",
                ],
            )
            .pick_files()
            .map(|paths| {
                paths
                    .into_iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

/// What every library change answers with: the whole list plus whatever the system
/// refused to register (a hotkey another program already owns).
#[derive(serde::Serialize)]
struct LibraryUpdate {
    sounds: Vec<SoundEntry>,
    errors: Vec<String>,
}

/// Hands the current bindings to the hotkey thread and returns its complaints.
///
/// One table carries both kinds of hotkey: the sounds (their id is the index in the
/// library) and the actions from the settings popup (ids from
/// [`hotkeys::ACTION_BASE`]). Re-registering everything on every change is cheap -
/// a few system calls - and leaves no room for a stale binding.
fn sync_hotkeys(app: &tauri::AppHandle) -> Vec<String> {
    let Some(service) = app.try_state::<hotkeys::Service>() else {
        return Vec::new();
    };
    let mut bindings = app.state::<Soundboard>().bindings();
    if let Some(settings) = app.try_state::<app_settings::Settings>() {
        for (action, text) in settings.get().bindings {
            let (Some(id), Ok(hotkey)) = (hotkeys::action_id(&action), hotkeys::parse(&text)) else {
                continue;
            };
            bindings.push((id, hotkey));
        }
    }
    service.apply(bindings)
}

fn update(app: &tauri::AppHandle, sounds: Vec<SoundEntry>) -> LibraryUpdate {
    LibraryUpdate {
        sounds,
        errors: sync_hotkeys(app),
    }
}

/// Adds files the user picked (or a batch produced by a folder scan) to the saved
/// library. Returns the whole list, so the grid is redrawn from the truth.
#[tauri::command]
fn add_sounds(app: tauri::AppHandle, paths: Vec<String>) -> LibraryUpdate {
    let sounds = app.state::<Soundboard>().add_sounds(paths);
    update(&app, sounds)
}

/// Files **and folders** dropped onto the panel from Explorer.
///
/// A drop is the same thing as `Browse…` for a file and as `Add folder` for a
/// directory, so one gesture covers both: a dropped folder is scanned (and becomes
/// the remembered folder), the files next to it are added, and the answer is the
/// whole library exactly as `add_sounds` returns it.
///
/// The paths come from Tauri's own drop handler (`dragDropEnabled` in
/// `soundboard/tauri.conf.json`), which is the only way a web page learns a real
/// path on Windows - an HTML5 `drop` event carries `File` objects without one.
///
/// Walks the folders off the IPC thread, exactly like `scan_folder`: dropping a
/// folder with a few thousand files must not freeze the panel.
#[tauri::command]
async fn drop_sounds(app: tauri::AppHandle, paths: Vec<String>) -> LibraryUpdate {
    let handle = app.clone();
    let walked = tauri::async_runtime::spawn_blocking(move || {
        let soundboard = app.state::<Soundboard>();
        let mut files: Vec<String> = Vec::new();
        for path in paths {
            // A folder the scan refuses (a network share, a system folder) must not
            // swallow the rest of the drop: it is logged and skipped.
            if std::path::Path::new(&path).is_dir() {
                if let Err(err) = soundboard.scan(&path) {
                    eprintln!("[soundboard] dropped folder '{path}': {err}");
                }
            } else {
                files.push(path);
            }
        }
        // Always called, even with nothing left: it persists the folder a drop may
        // have set.
        soundboard.add_sounds(files);
    })
    .await;
    if let Err(err) = walked {
        eprintln!("[soundboard] drop: {err}");
    }
    // Answer with the library as it is now, so a failed scan can never look like an
    // empty library in the grid.
    update(&handle, handle.state::<Soundboard>().entries())
}

/// Detaches one sound from the library.
#[tauri::command]
fn remove_sound(app: tauri::AppHandle, id: u32) -> Result<LibraryUpdate, String> {
    app.state::<Soundboard>().remove_sound(id)?;
    let sounds = app.state::<Soundboard>().entries();
    Ok(update(&app, sounds))
}

/// Binds a hotkey to one sound (`null` clears it). A combination already in use is
/// taken over from the other sound - the returned list shows the result.
#[tauri::command]
fn set_hotkey(
    app: tauri::AppHandle,
    id: u32,
    hotkey: Option<String>,
) -> Result<LibraryUpdate, String> {
    let sounds = app.state::<Soundboard>().set_hotkey(id, hotkey)?;
    Ok(update(&app, sounds))
}

/// Binds an action hotkey (`toggle_track` today) or clears it with `null`.
///
/// This process is the one that registers hotkeys, so it answers with the errors:
/// unlike a per-sound binding, an action binding can be refused by Windows because
/// another application already owns the combination.
#[tauri::command]
fn set_app_binding(
    app: tauri::AppHandle,
    state: State<'_, app_settings::Settings>,
    action: String,
    hotkey: Option<String>,
) -> Result<app_settings::BindingResult, String> {
    let settings = state.set_binding(&action, hotkey.as_deref())?;
    // Register before answering: the popup shows what the system actually did.
    let errors = sync_hotkeys(&app);
    app_settings::broadcast();
    Ok(app_settings::BindingResult {
        bindings: settings.bindings,
        errors,
    })
}

/// Walks the folder off the UI thread and adds everything it finds - the "I have a
/// folder full of memes" path.
#[tauri::command]
async fn scan_folder(app: tauri::AppHandle, folder: String) -> Result<LibraryUpdate, String> {
    let handle = app.clone();
    let sounds =
        tauri::async_runtime::spawn_blocking(move || app.state::<Soundboard>().scan(&folder))
            .await
            .map_err(|err| err.to_string())??;
    Ok(update(&handle, sounds))
}

#[tauri::command]
fn set_devices(state: State<'_, Soundboard>, cable: String, monitor: String) -> Result<(), String> {
    state.set_devices(cable, monitor)
}

#[tauri::command]
fn set_master(state: State<'_, Soundboard>, value: f32) {
    state.set_master(value)
}

/// Headphone volume of the local monitor. Independent of `set_master`: the sounds
/// can be loud in the cable and quiet in the user's ears.
#[tauri::command]
fn set_monitor_gain(state: State<'_, Soundboard>, value: f32) {
    state.set_monitor_gain(value)
}

/// Passthrough: the panel captures the microphone itself and mixes it into the
/// cable together with the sounds. The streams are re-opened, so the panel shows
/// a spinner-free "opening devices…" while it happens.
#[tauri::command]
fn set_passthrough(state: State<'_, Soundboard>, enabled: bool) -> Result<(), String> {
    state.set_passthrough(enabled)
}

#[tauri::command]
fn set_mic(state: State<'_, Soundboard>, device: String) -> Result<(), String> {
    state.set_mic(device)
}

/// Which of the microphone's channels feed the cable (`stereo` / `left` / `right` /
/// `mix`). Re-opens the capture, so the panel says it is opening the microphone.
#[tauri::command]
fn set_mic_channels(state: State<'_, Soundboard>, value: String) -> Result<(), String> {
    state.set_mic_channels(&value)
}

#[tauri::command]
fn set_mic_gain(state: State<'_, Soundboard>, value: f32) {
    state.set_mic_gain(value)
}

/// Microphone trim in dB ("Mic gain"): the DSP chain's `Gain` algorithm, applied to
/// the panel's own passthrough - up to +24 dB, ramped, live.
#[tauri::command]
fn set_mic_boost(state: State<'_, Soundboard>, value: f32) {
    state.set_mic_boost(value)
}

#[tauri::command]
fn stop_all(state: State<'_, Soundboard>) {
    state.stop_track()
}

/// Makes `id` the current track and plays it from the top. Decoding the first time
/// takes a few dozen milliseconds, so the call leaves the UI thread.
#[tauri::command]
async fn play_track(app: tauri::AppHandle, id: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Soundboard>().play_track(id))
        .await
        .map_err(|err| err.to_string())?
}

/// Play / pause of the current track (a finished track starts over).
#[tauri::command]
fn toggle_track(state: State<'_, Soundboard>) -> Result<(), String> {
    state.toggle_track()
}

/// Moves the playhead of the current track.
#[tauri::command]
fn seek_track(state: State<'_, Soundboard>, position_ms: f32) {
    state.seek_track(position_ms)
}

/// Pause and rewind.
#[tauri::command]
fn stop_track(state: State<'_, Soundboard>) {
    state.stop_track();
}

#[tauri::command]
async fn measure_latency(app: tauri::AppHandle) -> Result<Option<f32>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Soundboard>().measure())
        .await
        .map_err(|err| err.to_string())?
}

/// The "DSP" tab: bring `kenku.exe` forward and step out of the way.
#[tauri::command]
fn open_dsp(app: tauri::AppHandle) {
    ipc::fire(ipc::SHOW_MAIN);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
}

fn main() {
    let app = tauri::Builder::default()
        .manage(Soundboard::new())
        .manage(app_settings::Settings::new("soundboard"))
        .setup(|app| {
            // Open the cable right away: the stream has to be there before the
            // first click, and its negotiated rate is what files are decoded to.
            if let Err(err) = app.state::<Soundboard>().open() {
                eprintln!("[soundboard] output stream not open: {err}");
            }

            // Hotkeys live in this process: registration runs on its own thread with
            // a message loop (RegisterHotKey is thread-bound), and presses arrive on
            // a channel that a small dispatcher turns into sound or action calls.
            match hotkeys::Service::start() {
                Ok((service, presses)) => {
                    app.manage(service);
                    let handle = app.handle().clone();
                    std::thread::spawn(move || {
                        for id in presses {
                            let soundboard = handle.state::<Soundboard>();
                            // Ids above `ACTION_BASE` are transport actions from the
                            // settings popup, everything below is a sound in the grid.
                            let result = match hotkeys::action_name(id) {
                                Some(hotkeys::ACTION_TOGGLE_TRACK) => soundboard.toggle_track(),
                                Some(_) => Ok(()),
                                None => soundboard.play_track(id),
                            };
                            if let Err(err) = result {
                                eprintln!("[soundboard] hotkey #{id}: {err}");
                            }
                        }
                    });
                    // A combination stored last session may have been taken since
                    // (Discord, Steam, a game): that can only be reported, not fixed.
                    for error in sync_hotkeys(app.handle()) {
                        eprintln!("[soundboard] hotkey: {error}");
                    }
                }
                Err(err) => eprintln!("[soundboard] hotkeys unavailable: {err}"),
            }

            // The colour scheme is shared with the DSP window, and the extra bindings
            // are applied by this process: re-read the file when the other window
            // writes it, and re-register so a binding edited there takes effect.
            app_settings::watch(app.handle(), |handle| {
                for error in sync_hotkeys(handle) {
                    eprintln!("[soundboard] hotkey: {error}");
                }
                // A new theme repaints the window's own background as well.
                app_settings::paint_window_background(handle);
            });

            // The DSP window fires this when its "Soundboard" tab is clicked.
            if let Some(window) = app.get_webview_window("main") {
                // Paint the window with the saved theme's background *before* it is
                // shown: the config's `backgroundColor` is the dark default, and the
                // light theme must not appear on it for a frame.
                app_settings::paint_window_background(app.handle());
                // The window is created hidden (`visible: false`) and un-maximized;
                // this is its first show, so it comes up maximized, and
                // `backgroundColor` in the config paints the frames before the page
                // with the app's own dark colour instead of the webview's white.
                window_fade::show(&window);
                // Same fade-in as the DSP window: the page is still transparent
                // from the hide animation, and `window-show` brings it back.
                let shown = window.clone();
                ipc::listen(ipc::SHOW_SOUNDBOARD, move || window_fade::show(&shown));
                // No minimize hook: the minimize button is a real minimize now, so
                // the panel waits in the taskbar until the user brings it back (or
                // until the DSP window's tab does).
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            soundboard_status,
            soundboard_entries,
            routing_now,
            pick_folder,
            pick_sounds,
            add_sounds,
            drop_sounds,
            remove_sound,
            set_hotkey,
            scan_folder,
            app_settings::app_settings_snapshot,
            app_settings::set_app_appearance,
            app_settings::reset_app_appearance,
            app_settings::set_app_language,
            app_settings::set_app_autostart,
            app_settings::save_app_preset,
            app_settings::apply_app_preset,
            app_settings::delete_app_preset,
            app_settings::pick_wallpaper,
            app_settings::clear_wallpaper,
            app_settings::app_wallpaper,
            set_app_binding,
            set_devices,
            set_master,
            set_monitor_gain,
            set_passthrough,
            set_mic,
            set_mic_channels,
            set_mic_gain,
            set_mic_boost,
            stop_all,
            play_track,
            toggle_track,
            seek_track,
            stop_track,
            measure_latency,
            // The window's own title bar (`src/titlebar.rs`).
            titlebar::window_minimize,
            titlebar::window_close,
            titlebar::window_toggle_maximize,
            titlebar::window_is_maximized,
            titlebar::window_start_drag,
            titlebar::window_snap_overlay,
            open_dsp,
        ])
        .on_window_event(|window, event| {
            match event {
                // Closing the panel only hides it, exactly like the DSP window: the
                // stream has to stay open (that is the whole point of opening it
                // once) and the DSP window's tab - or the tray's `Soundboard` entry -
                // is what brings the panel back. The process itself lives in
                // `kenku.exe`'s job object, so nothing is left behind on quit.
                //
                // Minimizing is not intercepted: it is Windows' own minimize, so the
                // panel waits in the taskbar (and in Alt+Tab) like any other window.
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    api.prevent_close();
                    window_fade::hide(window);
                }
                _ => {}
            }
        })
        // Tauri's codegen reads `<dir>/tauri.conf.json` from the *directory* of
        // the path it is given, so the panel's config lives in its own folder
        // (`src-tauri/soundboard/`) - that is also what keeps its `identifier`
        // (and therefore its WebView2 profile) separate from the DSP app.
        .build(tauri::generate_context!("soundboard/tauri.conf.json"))
        .expect("error while building the soundboard");

    // Diagnostic: the two programs must not share `identifier` (WebView2 keeps
    // its profile under it) or window title, so say which config was embedded.
    eprintln!(
        "[soundboard] identifier={} title={:?} url={:?}",
        app.config().identifier,
        app.config().app.windows.first().map(|w| w.title.clone()),
        app.config().app.windows.first().map(|w| w.url.clone()),
    );

    app.run(|_handle, _event| {});
}

