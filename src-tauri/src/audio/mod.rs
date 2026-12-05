pub mod capture;
pub mod device;
pub mod effects;
pub mod engine;
pub mod host;
pub mod pe;
pub mod preset;
pub mod rt;
pub mod shared;
pub mod vst_state;

use std::collections::HashSet;

use tauri::{Manager, State};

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

/// Loads a VST2 plugin (.dll) into a slot. Slots are indexed from 0 here (the
/// protocol and the state files use 0..=9); the window shows them as 1..=10.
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

// --- Presets ----------------------------------------------------------------
//
// A preset is the whole voice setup under a name the user picks: the pitch and
// noise-reduction settings plus every occupied slot with its plugin path and
// parameter values. The files live in `%LOCALAPPDATA%\kenku\presets`
// (`audio/preset.rs`), so they survive restarts and deleting a preset removes
// the file from the PC as well.

/// Lists the saved presets (newest data read straight from disk).
#[tauri::command]
pub async fn list_presets() -> Vec<preset::PresetSummary> {
    tauri::async_runtime::spawn_blocking(preset::list)
        .await
        .unwrap_or_default()
}

/// Saves the current settings under `name`, replacing a preset of that name.
///
/// Every occupied slot is asked for its parameter values as they are *now*, so
/// the preset captures the knobs the user just turned instead of whatever was
/// last written to the per-slot state files.
#[tauri::command]
pub async fn save_preset(
    app: tauri::AppHandle,
    name: String,
    pitch_enabled: bool,
    pitch_semitones: f32,
    denoise_enabled: bool,
    denoise_intensity: f32,
) -> Result<preset::PresetSummary, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let engine = app.state::<AudioEngine>();
        let mut slots = Vec::new();
        for (slot, plugin, path) in engine.vst_slots() {
            let params = engine
                .dump_vst_params(slot)
                .map_err(|err| format!("slot {} ({plugin}): {err}", shared::slot_no(slot)))?;
            slots.push(preset::PresetSlot {
                slot,
                name: plugin,
                path,
                params,
            });
        }
        let stored = preset::Preset {
            version: preset::PRESET_VERSION,
            name,
            pitch_enabled,
            pitch_semitones,
            denoise_enabled,
            denoise_intensity,
            slots,
        };
        preset::save(&stored)
    })
    .await
    .map_err(|err| err.to_string())?
}

/// Result of `load_preset`.
#[derive(serde::Serialize)]
pub struct PresetLoadResult {
    /// The preset that was applied, so the UI can mirror the voice switches.
    pub preset: preset::Preset,
    /// Slots that could not be restored (a plugin was moved or uninstalled).
    pub warnings: Vec<String>,
}

/// Applies a preset: the voice settings, then every slot of the chain.
///
/// A preset *is* the chain, so slots it does not use are emptied. A missing
/// plugin does not abort the rest - it is reported back as a warning.
#[tauri::command]
pub async fn load_preset(
    app: tauri::AppHandle,
    name: String,
) -> Result<PresetLoadResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let preset = preset::load(&name)?;
        let engine = app.state::<AudioEngine>();

        // The voice section first: it is instant and always applies.
        let pitch = if preset.pitch_enabled {
            preset.pitch_semitones
        } else {
            0.0
        };
        let denoise = if preset.denoise_enabled {
            preset.denoise_intensity
        } else {
            0.0
        };
        engine
            .set_pitch(pitch)
            .map_err(|err| format!("pitch shift: {err}"))?;
        engine
            .set_denoise(denoise)
            .map_err(|err| format!("noise reduction: {err}"))?;

        let wanted: HashSet<usize> = preset.slots.iter().map(|slot| slot.slot).collect();
        for (slot, _, _) in engine.vst_slots() {
            if !wanted.contains(&slot) {
                let _ = engine.remove_vst(slot);
            }
        }

        let mut warnings = Vec::new();
        for slot in &preset.slots {
            if slot.slot >= shared::MAX_SLOTS {
                warnings.push(format!("slot {} is out of range", shared::slot_no(slot.slot)));
                continue;
            }
            if !std::path::Path::new(&slot.path).exists() {
                warnings.push(format!(
                    "slot {}: {} was not found",
                    shared::slot_no(slot.slot),
                    slot.name
                ));
                continue;
            }
            if let Err(err) =
                engine.load_vst_with_values(slot.slot, &slot.path, slot.params.clone())
            {
                warnings.push(format!("slot {}: {err}", shared::slot_no(slot.slot)));
            }
        }

        Ok(PresetLoadResult { preset, warnings })
    })
    .await
    .map_err(|err| err.to_string())?
}

/// Deletes a preset and with it its JSON file on the PC.
#[tauri::command]
pub async fn delete_preset(name: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || preset::delete(&name))
        .await
        .map_err(|err| err.to_string())?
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
