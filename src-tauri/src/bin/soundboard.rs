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
#[path = "../routing.rs"]
#[allow(dead_code)] // shared with `lib.rs`, which writes the file
mod routing;
#[path = "../soundboard/mod.rs"]
mod soundboard;

use tauri::{Manager, State};

use soundboard::device::{self, DeviceList};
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

#[tauri::command]
async fn pick_folder() -> Option<String> {
    tauri::async_runtime::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Select a folder with sounds")
            .pick_folder()
            .map(|path| path.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

/// Walks the folder off the UI thread and streams nothing back - the grid is
/// drawn from what this returns. A 5 000-file library is a few hundred
/// milliseconds, and the scan never decodes anything.
#[tauri::command]
async fn scan_folder(app: tauri::AppHandle, folder: String) -> Result<Vec<SoundEntry>, String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Soundboard>().scan(&folder))
        .await
        .map_err(|err| err.to_string())?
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

#[tauri::command]
fn set_mic_gain(state: State<'_, Soundboard>, value: f32) {
    state.set_mic_gain(value)
}

#[tauri::command]
fn stop_all(state: State<'_, Soundboard>) {
    state.stop_all()
}

/// Decoding the first time a sound is triggered takes a few dozen milliseconds,
/// so the call leaves the UI thread (the panel stays responsive and a slow file
/// cannot freeze the window).
#[tauri::command]
async fn play(app: tauri::AppHandle, id: u32) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || app.state::<Soundboard>().play(id))
        .await
        .map_err(|err| err.to_string())?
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
        .plugin(tauri_plugin_opener::init())
        .manage(Soundboard::new())
        .setup(|app| {
            // Open the cable right away: the stream has to be there before the
            // first click, and its negotiated rate is what files are decoded to.
            if let Err(err) = app.state::<Soundboard>().open() {
                eprintln!("[soundboard] output stream not open: {err}");
            }

            // The DSP window fires this when its "Soundboard" tab is clicked.
            if let Some(window) = app.get_webview_window("main") {
                ipc::listen(ipc::SHOW_SOUNDBOARD, move || {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_devices,
            soundboard_status,
            soundboard_entries,
            routing_now,
            pick_folder,
            scan_folder,
            set_devices,
            set_master,
            set_monitor_gain,
            set_passthrough,
            set_mic,
            set_mic_gain,
            stop_all,
            play,
            measure_latency,
            open_dsp,
        ])
        .on_window_event(|window, event| {
            // Closing the panel only hides it, exactly like the DSP window: the
            // stream has to stay open (that is the whole point of opening it
            // once) and the DSP window's tab is what brings the panel back. The
            // process itself lives in `kenku.exe`'s job object, so nothing is
            // left behind when the app really quits.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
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
