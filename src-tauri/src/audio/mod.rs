pub mod capture;
pub mod device;
pub mod effects;
pub mod engine;
pub mod host;
pub mod pe;
pub mod rt;
pub mod shared;
pub mod vst_state;

use tauri::State;

use device::DeviceList;
pub use engine::{AudioEngine, AudioStats};

/// Returns the available input (microphone) and output (monitor) devices.
#[tauri::command]
pub fn list_devices() -> DeviceList {
    device::list_devices()
}

/// Starts the audio pipeline: microphone capture -> DSP -> VST -> destinations.
///
/// `monitorDevice` is the local monitoring device (headphones/speakers) and
/// `outputDevice` an extra destination such as a virtual cable; either may be
/// omitted, but not both.
#[tauri::command]
pub fn start(
    state: State<'_, AudioEngine>,
    input_device: String,
    monitor_device: Option<String>,
    output_device: Option<String>,
    buffer_size: u32,
) -> Result<(), String> {
    state.start(
        &input_device,
        monitor_device.as_deref(),
        output_device.as_deref(),
        buffer_size,
    )
}

/// Stops the audio pipeline and releases the audio devices.
#[tauri::command]
pub fn stop(state: State<'_, AudioEngine>) -> Result<(), String> {
    state.stop()
}

/// Sets the pitch-shift amount in semitones (clamped to [-12, +12]).
#[tauri::command]
pub fn set_pitch(state: State<'_, AudioEngine>, semitones: f32) -> Result<(), String> {
    state.set_pitch(semitones)
}

/// Sets the noise-reduction intensity in [0.0, 1.0].
#[tauri::command]
pub fn set_denoise(state: State<'_, AudioEngine>, intensity: f32) -> Result<(), String> {
    state.set_denoise(intensity)
}

/// Turns local monitoring ("hear myself") on or off while the pipeline runs.
///
/// The virtual output - and therefore the application that records it - keeps
/// receiving the processed voice either way.
#[tauri::command]
pub fn set_monitor(state: State<'_, AudioEngine>, enabled: bool) -> Result<(), String> {
    state.set_monitor(enabled)
}

/// Loads a VST2 plugin (.dll) into a slot (0..=9).
#[tauri::command]
pub fn load_vst(state: State<'_, AudioEngine>, slot: usize, path: String) -> Result<(), String> {
    state.load_vst(slot, &path)
}

/// Removes the plugin from a slot.
#[tauri::command]
pub fn remove_vst(state: State<'_, AudioEngine>, slot: usize) -> Result<(), String> {
    state.remove_vst(slot)
}

/// Moves the plugin of one slot into another (drag and drop); an occupied
/// destination swaps places with the source.
#[tauri::command]
pub fn move_vst(
    state: State<'_, AudioEngine>,
    from: usize,
    to: usize,
) -> Result<(), String> {
    state.move_vst(from, to)
}

/// Opens the plugin's native editor window.
#[tauri::command]
pub fn open_vst_editor(state: State<'_, AudioEngine>, slot: usize) -> Result<(), String> {
    state.open_vst_editor(slot)
}

/// Closes the plugin's editor window (the plugin keeps playing and its state).
#[tauri::command]
pub fn close_vst_editor(state: State<'_, AudioEngine>, slot: usize) -> Result<(), String> {
    state.close_vst_editor(slot)
}

/// Returns the VST host status and the plugins loaded in each slot.
#[tauri::command]
pub fn vst_status(state: State<'_, AudioEngine>) -> host::VstStatus {
    state.vst_status()
}

/// Returns live audio pipeline diagnostics (latency, xruns, drops).
#[tauri::command]
pub fn audio_stats(state: State<'_, AudioEngine>) -> AudioStats {
    state.audio_stats()
}

/// Opens a native folder picker and returns the selected path.
#[tauri::command]
pub async fn pick_folder() -> Option<String> {
    tauri::async_runtime::spawn_blocking(|| {
        rfd::FileDialog::new()
            .set_title("Select VST plugins folder")
            .pick_folder()
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .ok()
    .flatten()
}

/// Scans a folder for VST2 plugins (`.dll` files exporting `VSTPluginMain`) and
/// streams progress to the UI.
#[tauri::command]
pub async fn scan_vst_folder(
    app: tauri::AppHandle,
    folder: String,
) -> Vec<host::VstPluginInfo> {
    use tauri::Emitter;

    tauri::async_runtime::spawn_blocking(move || {
        host::scan_vst_folder_with_progress(&folder, |progress| {
            let _ = app.emit("vst-scan", progress);
        })
    })
    .await
    .unwrap_or_default()
}
