pub mod capture;
pub mod channels;
pub mod device;
pub mod dsp;
pub mod effects;
pub mod engine;
pub mod gain;
pub mod host;
pub mod pe;
pub mod preset;
pub mod rt;
pub mod shared;
pub mod trust;
pub mod vst_state;

use std::collections::HashSet;

use tauri::{Manager, State};

use device::DeviceList;
/// The mono/stereo mapping of the microphone, shared with the sound panel
/// (`audio/channels.rs`), so both windows mean the same thing by it.
pub use channels::InputChannelMode;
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
///
/// `inputChannels` folds the microphone's device channels into the bus: `stereo`
/// (default), `left`, `right` or `mix`. A single microphone on a stereo endpoint -
/// input 1 of an audio interface, a webcam, most USB microphones - is only on the
/// left channel, and picking `left` is what puts it in the centre of what Discord
/// or OBS records.
#[tauri::command]
pub fn start(
    state: State<'_, AudioEngine>,
    input_device: String,
    monitor_device: Option<String>,
    output_device: Option<String>,
    buffer_size: u32,
    input_channels: Option<String>,
) -> Result<(), String> {
    let input_channels = input_channels
        .as_deref()
        .map(InputChannelMode::parse)
        .unwrap_or_default();
    state.start(
        &input_device,
        monitor_device.as_deref(),
        output_device.as_deref(),
        buffer_size,
        input_channels,
    )
}

/// Stops the audio pipeline and releases the audio devices.
#[tauri::command]
pub fn stop(state: State<'_, AudioEngine>) -> Result<(), String> {
    state.stop()
}

// --- Built-in DSP chain ------------------------------------------------------
//
// The "DSP effects" card is a rack of built-in effects, modelled on the VST one
// below: a slot holds an effect, the picker fills a slot, and every effect
// publishes the parameters it has (`dsp_status`). The whole stage is off by
// default and takes a bit-exact bypass while it is.

/// Turns the built-in effect chain on or off (off by default).
#[tauri::command]
pub fn set_dsp_enabled(state: State<'_, AudioEngine>, enabled: bool) -> Result<(), String> {
    state.set_dsp_enabled(enabled)
}

/// Puts a built-in effect into a slot (`kind` is the id from `dsp_status`).
#[tauri::command]
pub fn load_dsp(state: State<'_, AudioEngine>, slot: usize, kind: String) -> Result<(), String> {
    let parsed =
        effects::EffectKind::parse(&kind).ok_or_else(|| format!("unknown effect: {kind}"))?;
    state.load_dsp(slot, parsed)
}

/// Empties a slot.
#[tauri::command]
pub fn remove_dsp(state: State<'_, AudioEngine>, slot: usize) -> Result<(), String> {
    state.remove_dsp(slot)
}

/// Moves an effect to another slot; an occupied destination swaps.
#[tauri::command]
pub fn move_dsp(state: State<'_, AudioEngine>, from: usize, to: usize) -> Result<(), String> {
    state.move_dsp(from, to)
}

/// Sets one parameter of one slot (values are clamped by the effect's own
/// range).
#[tauri::command]
pub fn set_dsp_param(
    state: State<'_, AudioEngine>,
    slot: usize,
    index: usize,
    value: f32,
) -> Result<(), String> {
    state.set_dsp_param(slot, index, value)
}

/// The effect catalog plus the current rack - the UI builds the picker and the
/// sliders from this.
#[tauri::command]
pub fn dsp_status(state: State<'_, AudioEngine>) -> dsp::DspStatus {
    state.dsp_status()
}

/// Turns local monitoring ("hear myself") on or off while the pipeline runs.
///
/// The virtual output - and therefore the application that records it - keeps
/// receiving the processed voice either way.
#[tauri::command]
pub fn set_monitor(state: State<'_, AudioEngine>, enabled: bool) -> Result<(), String> {
    state.set_monitor(enabled)
}

/// Level of "hear myself" (`0.0 ..= 1.5` in the UI, i.e. 0-150 %).
///
/// Only the headphones are scaled: the virtual output keeps the voice at the level
/// the slider on the sounds does not touch, so the call is never quietened by it.
#[tauri::command]
pub fn set_monitor_gain(state: State<'_, AudioEngine>, value: f32) {
    state.set_monitor_gain(value);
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

// --- Microphone level bar ----------------------------------------------------
//
// The bar under the input picker has to answer "is the microphone picking
// anything up?" before the pipeline is started, so the window opens a preview
// capture on the selected device (`start_mic_monitor`) and reads its level a
// few dozen times a second (`mic_level`, 0.0 ..= 1.0). Once the pipeline runs
// the preview is closed and the command reports the level of the real capture.

/// Opens (or switches) the preview capture that feeds the microphone level bar.
#[tauri::command]
pub fn start_mic_monitor(
    state: State<'_, AudioEngine>,
    input_device: String,
) -> Result<(), String> {
    state.start_mic_monitor(&input_device)
}

/// Closes the preview capture (the pipeline started, the window went to the
/// tray, or no device is selected).
#[tauri::command]
pub fn stop_mic_monitor(state: State<'_, AudioEngine>) {
    state.stop_mic_monitor()
}

/// Level of the selected microphone, 0.0 ..= 1.0; `None` when nothing is being
/// metered (no device, no preview and no running pipeline).
#[tauri::command]
pub fn mic_level(state: State<'_, AudioEngine>) -> Option<f32> {
    state.mic_level()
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
        // The built-in chain is the engine's own desired state - it never has to
        // be scraped from the worker.
        let dsp = engine.dsp_state();
        let dsp_slots = dsp
            .slots
            .iter()
            .enumerate()
            .filter_map(|(slot, entry)| {
                entry.as_ref().map(|entry| preset::PresetDspSlot {
                    slot,
                    kind: entry.kind,
                    params: entry.params.clone(),
                })
            })
            .collect();
        let stored = preset::Preset {
            version: preset::PRESET_VERSION,
            name,
            dsp_enabled: dsp.enabled,
            dsp_slots,
            slots,
            // Version 1 fields: kept at their defaults on purpose, the chain
            // above is what this version of the app writes.
            pitch_enabled: false,
            pitch_semitones: 0.0,
            denoise_enabled: false,
            denoise_intensity: 0.0,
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

/// Applies a preset: the built-in effect chain, then every VST slot.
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

        // The built-in chain first: it is instant and always applies. A version
        // 1 preset has no chain, and `dsp_state()` rebuilds the two effects its
        // switches used to describe.
        engine
            .apply_dsp_state(preset.dsp_state())
            .map_err(|err| format!("dsp effects: {err}"))?;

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
            // A preset is a JSON file anybody can write, so it may only restore a
            // plugin the user has picked themselves at least once: that click is
            // what put the file into the trust list (`audio/trust.rs`). Everything
            // else is reported instead of executed (SECURITY-AUDIT.md, S-2).
            if !engine.plugin_trusted(&slot.path) {
                let name = if slot.name.trim().is_empty() {
                    &slot.path
                } else {
                    &slot.name
                };
                warnings.push(format!(
                    "slot {}: {name} is not trusted yet - add it once in the plugin \
                     list to let presets use it",
                    shared::slot_no(slot.slot)
                ));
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
///
/// The dialog is drawn by Windows, so its title comes from the backend's small
/// translation table (`app_settings::tr`) rather than from a locale file.
#[tauri::command]
pub async fn pick_folder(app: tauri::AppHandle) -> Option<String> {
    use tauri::Manager;
    let language = app
        .try_state::<crate::app_settings::Settings>()
        .map(|state| state.language())
        .unwrap_or_else(|| crate::app_settings::DEFAULT_LANGUAGE.to_string());
    tauri::async_runtime::spawn_blocking(move || {
        rfd::FileDialog::new()
            .set_title(crate::app_settings::tr(
                &language,
                "Select VST plugins folder",
                "Выберите папку с плагинами VST",
            ))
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
