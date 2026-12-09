const { invoke } = window.__TAURI__.core;

// The gear popup (appearance + the panel's bindings + About) is shared with the
// sound panel: one module, two windows. `sliders.js` is imported for its side effect
// (every range input paints its filled part).
import { initAppSettings } from "./settings.js";
// Every string this page draws comes from here (`src/i18n.js`): `t()` for one line,
// `tn()` for a countable one, `tOptional()` where Rust has a fallback of its own.
import { locale, t, tOptional, tn } from "./i18n.js";
import { paintSlider, paintSliders } from "./sliders.js";
// The window's own title bar (`decorations: false`): buttons, drag, Snap Layouts.
import { initTitlebar } from "./titlebar.js";

const inputSelect = document.querySelector("#input-device");
const monitorSelect = document.querySelector("#monitor-device");
const cableSelect = document.querySelector("#cable-device");
const cableHint = document.querySelector("#cable-hint");
const inputChannelsField = document.querySelector("#input-channels-field");
const inputChannelsSelect = document.querySelector("#input-channels");
const startBtn = document.querySelector("#start-btn");
const stopBtn = document.querySelector("#stop-btn");
const refreshBtn = document.querySelector("#refresh-btn");
const statusDot = document.querySelector("#status-dot");
const statusText = document.querySelector("#status-text");
const dspEnabled = document.querySelector("#dsp-enabled");
const dspValue = document.querySelector("#dsp-value");
const dspDot = document.querySelector("#dsp-dot");
const dspText = document.querySelector("#dsp-text");
const dspBody = document.querySelector("#dsp-body");
const dspOffHint = document.querySelector("#dsp-off-hint");
const dspSlots = document.querySelector("#dsp-slots");
const dspAddSlotBtn = document.querySelector("#dsp-add-slot");
const dspSlotCount = document.querySelector("#dsp-slot-count");
const dspPickerModal = document.querySelector("#dsp-picker-modal");
const dspPicker = document.querySelector("#dsp-picker");
const dspPickerTitle = document.querySelector("#dsp-picker-title");
const dspPickerClose = document.querySelector("#dsp-picker-close");
const dspParamsModal = document.querySelector("#dsp-params-modal");
const dspParamsTitle = document.querySelector("#dsp-params-title");
const dspParamsDescription = document.querySelector("#dsp-params-description");
const dspParamsList = document.querySelector("#dsp-params");
const dspParamsClose = document.querySelector("#dsp-params-close");
const dspParamsRemove = document.querySelector("#dsp-params-remove");
const dspParamsHint = document.querySelector("#dsp-params-hint");
const vstPath = document.querySelector("#vst-path");
const vstLoadBtn = document.querySelector("#vst-load-btn");
const vstSlots = document.querySelector("#vst-slots");
const vstAddSlotBtn = document.querySelector("#vst-add-slot");
const vstSlotCount = document.querySelector("#vst-slot-count");
const vstDot = document.querySelector("#vst-dot");
const vstText = document.querySelector("#vst-text");
const vstBrowseBtn = document.querySelector("#vst-browse-btn");
const vstModal = document.querySelector("#vst-modal");
const vstModalClose = document.querySelector("#vst-modal-close");
const vstModalList = document.querySelector("#vst-modal-list");
const vstModalBrowse = document.querySelector("#vst-modal-browse");
const vstScanPanel = document.querySelector("#vst-scan");
const vstScanFill = document.querySelector("#vst-scan-fill");
const vstScanCurrent = document.querySelector("#vst-scan-current");
const vstScanCounts = document.querySelector("#vst-scan-counts");
const vstScanHint = document.querySelector("#vst-scan-hint");
const vstSearch = document.querySelector("#vst-search");
const bufferSizeSelect = document.querySelector("#buffer-size");
const cpuValue = document.querySelector("#cpu-value");
const ramValue = document.querySelector("#ram-value");
const vstCpuValue = document.querySelector("#vst-cpu-value");
const vstRamValue = document.querySelector("#vst-ram-value");
const latencyValue = document.querySelector("#latency-value");
const xrunValue = document.querySelector("#xrun-value");
const sampleRateValue = document.querySelector("#sample-rate-value");
const sinksValue = document.querySelector("#sinks-value");
const cableMeter = document.querySelector("#cable-meter");
const micMeter = document.querySelector("#mic-meter");
const micMeterFill = document.querySelector("#mic-meter-fill");
const micMeterPeak = document.querySelector("#mic-meter-peak");
const micMeterLabel = document.querySelector("#mic-meter-label");
const micTestEnabledEl = document.querySelector("#mic-test-enabled");
const monitorSwitch = document.querySelector("#monitor-switch");
const monitorEnabled = document.querySelector("#monitor-enabled");
const monitorValue = document.querySelector("#monitor-value");
const monitorDefaultHint = document.querySelector("#monitor-default-hint");
const monitorGainRow = document.querySelector("#monitor-gain-row");
const monitorGain = document.querySelector("#monitor-gain");
const monitorGainValue = document.querySelector("#monitor-gain-value");
const presetName = document.querySelector("#preset-name");
const presetSaveBtn = document.querySelector("#preset-save-btn");
const presetList = document.querySelector("#preset-list");
const presetCount = document.querySelector("#preset-count");

let running = false;
let scannedPlugins = [];
let currentSlot = 0;
let lastVstSignature = "";

// The transport line, kept as a key rather than as text: a language change repaints
// it without asking the backend anything. A message the backend wrote (an error
// string, a device name) is passed through as itself - `t()` hands back a string it
// has no key for unchanged.
let statusKind = "";
let statusKey = "common.stopped";
let statusParams = {};
/// Set once `init()` has drawn the window: only then does a language change have
/// anything of its own to repaint (see `relocalize`).
let pageReady = false;

function setStatus(kind, key, params) {
  statusKind = kind;
  statusKey = key;
  statusParams = params ?? {};
  paintStatus();
}

function paintStatus() {
  statusDot.className = "status-dot" + (statusKind ? ` ${statusKind}` : "");
  statusText.textContent = t(statusKey, statusParams);
  // The markup carries `data-i18n` for the first paint; this one is the truth.
  statusText.removeAttribute("data-i18n");
}

function setRunning(value) {
  running = value;
  startBtn.disabled = value;
  stopBtn.disabled = !value;
  inputSelect.disabled = value;
  monitorSelect.disabled = value;
  cableSelect.disabled = value;
  // The channel picker is only live for a multi-channel input (and only while
  // the pipeline is stopped, because a start rebuilds the capture stream).
  syncChannelChoices();
  // The mic test bar follows the transport: its own preview capture must let go
  // of the microphone once the pipeline opens it.
  syncMicPreview();
}

// Everything the engine knows about one endpoint, as the tooltip of its entry.
// The picker only shows the name and the channel count; the rest is one hover
// away, which keeps the list readable while still answering "what is this thing".
function deviceDetails(device) {
  const parts = [];
  if (device.channels > 0) {
    const rate = device.sample_rate ? `${device.sample_rate / 1000} kHz ` : "";
    parts.push(
      t("device.details", {
        channels: device.channels,
        rate,
        format: device.sample_format ?? "",
      }),
    );
  }
  for (const value of [device.driver, device.interface, device.device_type, device.id]) {
    if (value) parts.push(value);
  }
  return parts.join(" · ");
}

// Fill a device select. `emptyLabel` adds a "nothing selected" entry.
function renderSelect(select, devices, emptyLabel) {
  const previous = select.value;
  select.innerHTML = "";
  if (emptyLabel) {
    const none = document.createElement("option");
    none.value = "";
    none.textContent = emptyLabel;
    select.appendChild(none);
  }
  for (const device of devices) {
    const option = document.createElement("option");
    option.value = device.name;
    // The channel count is the number that explains most "why does it sound like
    // this" questions (a mono microphone behind a 2-channel endpoint), so it goes
    // into the label itself.
    option.textContent =
      device.name +
      (device.is_default ? t("device.defaultSuffix") : "") +
      (device.is_virtual ? t("device.virtualSuffix") : "") +
      (device.channels > 0 ? t("device.channelsSuffix", { channels: device.channels }) : "");
    option.title = deviceDetails(device);
    option.dataset.channels = String(device.channels ?? 0);
    // "This is the device Windows plays everything on" - the monitor warning needs
    // it, and it survives a re-render of the list.
    option.dataset.default = device.is_default ? "1" : "0";
    select.appendChild(option);
  }
  if ([...select.options].some((option) => option.value === previous)) {
    select.value = previous;
  }
}

// Shows the mono/stereo picker only for an input with more than one channel and
// restores the saved choice for it.
//
// The picker belongs to the *device* - input 1 of an interface arrives on the left
// channel of a stereo endpoint, so its voice would only be heard on the left side.
// Like every other device choice it is locked while the pipeline runs, because a
// start rebuilds the capture stream.
function syncChannelChoices() {
  const channels = Number(inputSelect.selectedOptions[0]?.dataset.channels ?? 0);
  const isMultiChannel = channels > 1;
  inputChannelsField.hidden = !isMultiChannel;
  inputChannelsSelect.disabled = running || !isMultiChannel;
  if (!isMultiChannel) {
    // Nothing to fold: a mono endpoint keeps its only channel either way.
    return;
  }
  const wanted = loadPrefs().channels;
  if (wanted && [...inputChannelsSelect.options].some((o) => o.value === wanted)) {
    inputChannelsSelect.value = wanted;
  }
}

// Saved device choices, so the app comes back the way it was left.
const PREFS_KEY = "kenku.devices";

function loadPrefs() {
  try {
    return JSON.parse(localStorage.getItem(PREFS_KEY) || "{}") || {};
  } catch {
    return {};
  }
}

function savePrefs() {
  try {
    localStorage.setItem(
      PREFS_KEY,
      JSON.stringify({
        input: inputSelect.value,
        channels: inputChannelsSelect.value,
        monitor: monitorSelect.value,
        cable: cableSelect.value,
        monitorOn: monitorEnabled.checked,
        monitorGain: Number(monitorGain.value),
        micTestOn: micTestEnabled,
      }),
    );
  } catch {
    // Preferences are a convenience; ignore storage failures.
  }

  // The sound panel is a different process: it cannot read this webview's
  // localStorage, so the same routing is mirrored into
  // %LOCALAPPDATA%\kenku\routing.json (see `routing.rs`).
  invoke("save_routing", {
    input: inputSelect.value,
    monitor: monitorSelect.value,
    cable: cableSelect.value,
    monitorOn: monitorEnabled.checked,
  }).catch(() => {
    // No panel, no problem - the DSP side does not depend on it.
  });
}

// --- Panel tabs --------------------------------------------------------------
//
// The sound panel is its own program. Clicking its tab starts it (if needed) and
// hides this window; the panel's own "DSP" tab fires a named event that brings
// this window back (`open_soundboard` / `save_routing` in `src-tauri/src/lib.rs`).
const tabSoundboard = document.querySelector("#tab-soundboard");

tabSoundboard.addEventListener("click", async () => {
  try {
    await invoke("open_soundboard");
    // The window is hidden by now; when it comes back the transport line should
    // not still say "opening the sound panel…".
    setStatus(
      running ? "running" : "",
      running ? "common.running" : "common.stopped",
    );
  } catch (err) {
    setStatus("error", "dsp.soundboardFailed", { error: err });
  }
});

// --- Local monitoring ("hear myself") --------------------------------------
//
// Hearing yourself is useful while tuning the voice, but during a call it only
// gets in the way (and with speakers it feeds back into the microphone). It also
// starts **off**: the monitor plays on the default playback device, and that is
// exactly the endpoint a Discord screen share records.
//
// The switch is live: the Rust side keeps the monitor stream open and writes silence
// into it, so the virtual output - and therefore Discord - is not affected at
// all and toggling back on is instant.

/// Shows the hint that explains the screen-share consequence: a monitor on the
/// *default* playback device is what a Discord screen share puts into the stream.
/// Only while it is really playing - with the switch off there is nothing to hear.
function syncMonitorDefaultWarning(hasDevice, enabled) {
  const option = monitorSelect.selectedOptions[0];
  monitorDefaultHint.hidden = !(hasDevice && enabled && option?.dataset.default === "1");
}

function renderMonitorLabel(hasDevice, enabled) {
  monitorValue.textContent = !hasDevice
    ? t("common.noDevice")
    : enabled
      ? t("common.on")
      : t("common.muted");
  monitorValue.classList.toggle("off", !hasDevice || !enabled);
  monitorEnabled.disabled = !hasDevice;
  // The level only exists while there is something to hear.
  monitorGainRow.hidden = !hasDevice || !enabled;
  monitorSwitch.title = !hasDevice
    ? t("monitor.pickTitle")
    : enabled
      ? t("monitor.onTitle")
      : t("monitor.offTitle");
  syncMonitorDefaultWarning(hasDevice, enabled);
}

function applyMonitor(send = true) {
  const enabled = monitorEnabled.checked;
  const hasDevice = Boolean(monitorSelect.value);
  renderMonitorLabel(hasDevice, enabled);
  if (!send) return;
  invoke("set_monitor", { enabled }).catch((err) =>
    setStatus("error", "monitor.toggleFailed", { error: err }),
  );
  savePrefs();
}

/// The "hear myself" level, live and debounced - one IPC call per drag, like the
/// panel's sliders. It scales the headphones only: the cable keeps the voice at the
/// level Discord expects, so turning yourself down never quietens the call.
let monitorGainTimer = 0;

function applyMonitorGain(send = true) {
  const percent = Number(monitorGain.value);
  monitorGainValue.textContent = `${percent}%`;
  if (!send) return;
  clearTimeout(monitorGainTimer);
  monitorGainTimer = setTimeout(() => {
    invoke("set_monitor_gain", { value: percent / 100 }).catch((err) =>
      setStatus("error", "monitor.volumeFailed", { error: err }),
    );
    savePrefs();
  }, 120);
}

monitorGain.addEventListener("input", () => applyMonitorGain());

function shortDeviceName(name) {
  const core = name.match(/\(([^)]+)\)/);
  return core ? core[1].trim() : name;
}

/// How many virtual cables the last enumeration found: the hint under the picker is
/// rebuilt from it on a language change, without asking the engine again.
let lastVirtualCount = 0;

function updateCableHint(virtualCount) {
  lastVirtualCount = virtualCount;
  if (virtualCount === 0) {
    cableHint.textContent = t("routing.cableMissing");
    cableHint.classList.add("warn");
  } else {
    cableHint.textContent = t("routing.cableHint");
    cableHint.classList.remove("warn");
  }
}

async function refreshDevices() {
  try {
    const list = await invoke("list_devices");
    const prefs = loadPrefs();

    renderSelect(inputSelect, list.inputs);
    if (prefs.input && list.inputs.some((d) => d.name === prefs.input)) {
      inputSelect.value = prefs.input;
    }
    // The mono/stereo picker depends on the selected device's channel count.
    syncChannelChoices();

    // Real hardware only for local monitoring.
    const monitorDevices = list.outputs.filter((d) => !d.is_virtual);
    renderSelect(monitorSelect, monitorDevices, t("common.none"));
    if (
      prefs.monitor !== undefined &&
      [...monitorSelect.options].some((o) => o.value === prefs.monitor)
    ) {
      monitorSelect.value = prefs.monitor;
    } else {
      const preferred =
        monitorDevices.find((d) => d.is_default) ?? monitorDevices[0];
      if (preferred) monitorSelect.value = preferred.name;
    }

    // Virtual cables only for the "send it to another app" output.
    const virtualDevices = list.outputs.filter((d) => d.is_virtual);
    renderSelect(cableSelect, virtualDevices, t("common.none"));
    if (prefs.cable && virtualDevices.some((d) => d.name === prefs.cable)) {
      cableSelect.value = prefs.cable;
    } else if (virtualDevices.length > 0) {
      cableSelect.value = virtualDevices[0].name;
    }

    updateCableHint(virtualDevices.length);
    applyMonitor(true);
    // The list (and the selection) may have changed: the preview stream of the
    // mic test bar has to follow the selected device.
    syncMicPreview();
  } catch (err) {
    setStatus("error", "dsp.listDevicesFailed", { error: err });
  }
}

async function start() {
  if (!monitorSelect.value && !cableSelect.value) {
    setStatus("error", "dsp.selectFirst");
    return;
  }
  try {
    setStatus("", "common.starting");
    await invoke("start", {
      inputDevice: inputSelect.value,
      monitorDevice: monitorSelect.value || null,
      outputDevice: cableSelect.value || null,
      bufferSize: Number(bufferSizeSelect.value),
      inputChannels: inputChannelsSelect.value,
    });
    setRunning(true);
    setStatus("running", "common.running");
  } catch (err) {
    // The engine reports partial failures (e.g. the cable could not be opened)
    // as an error even though the rest of the pipeline is up, so ask it what
    // actually happened instead of guessing.
    const audio = await invoke("audio_stats").catch(() => null);
    setRunning(Boolean(audio && audio.running));
    setStatus("error", `${err}`);
  }
}

async function stop() {
  try {
    await invoke("stop");
    setRunning(false);
    setStatus("", "common.stopped");
  } catch (err) {
    setStatus("error", "dsp.stopFailed", { error: err });
  }
}

// --- Microphone test meter ---------------------------------------------------
//
// The bar under the input picker answers "is anything arriving at all, and how
// loud is it?" - but only when the "Mic test" switch asks for it. Measuring all
// the time is tiring (a blinking bar next to a mic picker) and it keeps the
// microphone open, so the meter is armed by hand like a real audio-settings
// dialog and the choice survives a restart.
//
// While the switch is on and the pipeline is stopped the engine meters the
// selected microphone with its own preview capture (`start_mic_monitor`); while
// the pipeline runs the level of the real capture is used. The level is polled a
// few dozen times a second and drawn every animation frame, so the bar snaps up
// with the voice and eases back down - the way Discord's "Let's Check" meter
// behaves.
//
// The preview is only open while the switch is on, the window is on screen and
// nothing else needs the microphone: a recording LED that stays on for a stopped
// voice changer is a good way to make people distrust it.

/// How often the engine is asked for the level: fast enough for a 60 fps bar,
/// rarely enough for the polling to stay invisible.
const MIC_POLL_MS = 60;
/// Bottom of the scale: anything quieter reads as silence. A voice sits around
/// -30 .. -15 dBFS, which fills a readable part of the bar.
const MIC_FLOOR_DB = -60;

/// Device the engine currently has open for the preview (`null` = closed).
let micPreviewOpen = null;
/// Device whose preview could not be opened; not retried until something
/// changes (another device, a hide/show pair).
let micPreviewFailed = null;
/// What the preview should be on right now (`null` = off).
let micPreviewWanted = null;
let micPreviewBusy = false;
/// The last preview attempt failed: the bar says so instead of "nothing is
/// metering".
let micPreviewError = false;
/// The "Mic test" switch: nothing is measured, opened or animated while it is
/// off (see `applyMicTest`).
let micTestEnabled = false;

let micTarget = 0; // latest level from the engine, mapped onto the bar's 0..1
let micShown = 0; // smoothed level that is actually drawn
let micPeakHold = 0; // falling peak marker
let micPeakAt = 0;
let micPollAt = 0;
let micPolling = false;
let micWidth = -1; // last width written, the DOM is only touched on change
let micLabelState = ""; // signature of what the label currently shows
/// Set by the tray events: the window is hidden and the preview is not needed.
let windowHidden = false;

// Linear amplitude -> bar position. A dB scale is what makes a voice readable:
// a quiet talker peaks around -35 dBFS, i.e. far below "35 % of full scale".
function micScale(level) {
  if (!(level > 0)) return 0;
  const db = 20 * Math.log10(level);
  return Math.min(1, Math.max(0, (db - MIC_FLOOR_DB) / -MIC_FLOOR_DB));
}

function micDbText(level) {
  if (!(level > 0)) return t("mic.silent");
  return `${Math.max(MIC_FLOOR_DB, 20 * Math.log10(level)).toFixed(0)} dB`;
}

function renderMicLabel(text, kind) {
  const signature = `${kind}:${text}`;
  if (signature === micLabelState) return;
  micLabelState = signature;
  micMeterLabel.textContent = text;
  micMeterLabel.classList.toggle("is-live", kind === "live");
  micMeterLabel.classList.toggle("is-warn", kind === "warn");
  micMeter.classList.toggle("is-off", kind === "off" || kind === "warn");
  micMeter.setAttribute("aria-valuetext", text);
}

// Puts the bar back into its "off" look: empty, dimmed and silent.
function resetMicMeter() {
  micTarget = 0;
  micShown = 0;
  micPeakHold = 0;
  micPeakAt = 0;
  micWidth = 0;
  micMeterFill.style.width = "0%";
  micMeterPeak.style.opacity = "0";
  micMeter.setAttribute("aria-valuenow", "0");
  micMeter.title = t("mic.meterOffTitle");
  renderMicLabel(t("common.off"), "off");
}

// The "Mic test" switch. Off is the default: no preview stream is opened, the
// engine is not polled and the bar stays empty - nothing blinks at the user and
// the microphone stays free.
function applyMicTest() {
  micTestEnabled = micTestEnabledEl.checked;
  if (micTestEnabled) {
    // Turning it on is a fresh chance for a device that failed to open.
    micPreviewFailed = null;
    micMeter.title = t("mic.liveTitle");
    renderMicLabel("—", "idle");
  } else {
    resetMicMeter();
  }
  savePrefs();
  // Opens the preview capture (or closes it when the switch just went off).
  syncMicPreview();
}

async function pollMicLevel() {
  if (!micTestEnabled || micPolling) return;
  micPolling = true;
  try {
    const level = await invoke("mic_level");
    // The switch may have gone off while the answer was on its way.
    if (!micTestEnabled) return;
    if (typeof level === "number") {
      micTarget = micScale(level);
      renderMicLabel(micDbText(level), level > 0 ? "live" : "idle");
    } else {
      // Nothing is metering right now: a device switch, a preview that is
      // still opening, or no microphone selected at all.
      micTarget = 0;
      if (micPreviewError) renderMicLabel(t("mic.unavailable"), "warn");
      else renderMicLabel("—", "idle");
    }
  } catch (err) {
    micTarget = 0;
    if (micTestEnabled) renderMicLabel(t("mic.unavailable"), "warn");
  } finally {
    micPolling = false;
  }
}

function drawMicMeter(now) {
  requestAnimationFrame(drawMicMeter);

  // Nothing to poll or draw until the "Mic test" switch arms the bar.
  if (!micTestEnabled) return;

  if (now - micPollAt >= MIC_POLL_MS) {
    micPollAt = now;
    pollMicLevel();
  }

  // Fast attack, slow release: the bar snaps up with every syllable and eases
  // back down instead of flickering around the raw readings.
  const rate = micTarget > micShown ? 0.6 : 0.14;
  micShown += (micTarget - micShown) * rate;
  if (micShown < 0.002) micShown = 0;

  if (micShown >= micPeakHold) {
    micPeakHold = micShown;
    micPeakAt = now;
  } else if (now - micPeakAt > 800) {
    micPeakHold = Math.max(micShown, micPeakHold - 0.01);
  }

  const width = Math.round(micShown * 1000) / 10;
  if (width !== micWidth) {
    micWidth = width;
    micMeterFill.style.width = `${width}%`;
    micMeter.setAttribute("aria-valuenow", String(Math.round(width)));
  }
  if (micPeakHold > 0.02) {
    micMeterPeak.style.left = `${Math.round(micPeakHold * 1000) / 10}%`;
    micMeterPeak.style.opacity = "1";
  } else {
    micMeterPeak.style.opacity = "0";
  }
}

// Opens / closes the preview capture so it matches the switch, the window and
// the pipeline: it is only needed while the mic test is on, the pipeline is
// stopped and the window is on screen, and it must never hold the microphone the
// pipeline is about to open.
function syncMicPreview() {
  const device = inputSelect.value;
  micPreviewWanted =
    micTestEnabled && !running && device !== "" && !windowHidden ? device : null;
  // Leaving the "off" state is also a fresh chance for a device that failed.
  if (micPreviewWanted === null) {
    micPreviewFailed = null;
    micPreviewError = false;
  }
  void runMicPreview();
}

// One command at a time: a device switch while the previous stream is still
// opening must not leave the engine metering the microphone picked before.
async function runMicPreview() {
  if (micPreviewBusy) return; // the running loop re-checks state when it ends
  micPreviewBusy = true;
  try {
    while (micPreviewWanted !== micPreviewOpen) {
      const wanted = micPreviewWanted;
      // Already tried and failed: wait for the user to change something.
      if (wanted === micPreviewFailed) break;

      if (wanted === null) {
        micPreviewOpen = null;
        await invoke("stop_mic_monitor").catch(() => {});
      } else {
        micPreviewOpen = wanted;
        try {
          await invoke("start_mic_monitor", { inputDevice: wanted });
          micPreviewFailed = null;
          micPreviewError = false;
          micMeter.title = t("mic.liveTitle");
        } catch (err) {
          micPreviewOpen = null;
          micPreviewFailed = wanted;
          micPreviewError = true;
          renderMicLabel(t("mic.unavailable"), "warn");
          micMeter.title = t("mic.openFailed", { error: err });
        }
      }
    }
  } finally {
    micPreviewBusy = false;
  }
}

// --- System tray ------------------------------------------------------------
//
// The tray icon and its menu live in Rust (`src-tauri/src/tray.rs`): `DSP` and
// `Soundboard` bring a window up, `Закрыть приложение` really quits. The transport
// deliberately has no tray entries - it needs the device pickers next to it, so it
// stays in the window. Closing hides the window in the tray; minimizing is Windows'
// own minimize, so the window just waits in the taskbar. Quitting is a menu entry.

// --- Window show/hide animation ---------------------------------------------
//
// `tray.rs` hides the window only after telling the page to fade itself out,
// and tells it once the window is back. The class lives on `<html>` (styles.css
// animates `body` from it), and the window background sits on `<html>` too, so
// the content fades into the same dark canvas instead of a white flash.

const WINDOW_HIDDEN_CLASS = "is-window-hidden";

async function loadWindowAnimationListeners() {
  try {
    const { listen } = window.__TAURI__.event;
    await listen("window-hide", () => {
      document.documentElement.classList.add(WINDOW_HIDDEN_CLASS);
      // Hidden in the tray: the mic test preview lets go of the microphone.
      windowHidden = true;
      syncMicPreview();
    });
    // The faded-out state is already painted, so dropping the class starts the
    // fade back in right away - no extra frame needed.
    await listen("window-show", () => {
      document.documentElement.classList.remove(WINDOW_HIDDEN_CLASS);
      windowHidden = false;
      syncMicPreview();
    });
  } catch (err) {
    // Without the events the window simply hides and shows without the fade.
  }
}

// Locking the screen, a session switch - or a plain minimize, which is Windows'
// own now - hides the page without going through the tray: the microphone must be
// released there too. The reverse matters just as much: a window restored from the
// taskbar (or Alt+Tab) fires no `window-show`, only this event, so the flag has to
// be cleared here or the mic test would stay off after every minimize.
document.addEventListener("visibilitychange", () => {
  const hidden = document.visibilityState !== "visible";
  if (hidden === windowHidden) return;
  windowHidden = hidden;
  syncMicPreview();
});

// --- Built-in DSP effects ---------------------------------------------------
//
// The card is a rack of slots, modelled on the VST rack below: an empty slot
// opens the picker, an occupied one opens the parameter window, and dragging /
// Alt+arrows reorder the chain. The effects are compiled into the app (see
// `src-tauri/src/audio/effects.rs`), the whole card is off by default and the
// Rust side takes a bit-exact bypass while it is.

/** Same limit the VST rack uses. */
const DSP_MAX_SLOTS = 10;
/** The rack (not the master switch) survives a restart. */
const DSP_RACK_KEY = "kenku.dsp";

/** Last `dsp_status` from the engine: the catalog plus the rack. */
let dspStatus = {
  enabled: false,
  any_effect: false,
  sample_rate: 48000,
  slots: [],
  catalog: [],
  latency_ms: 0,
};
/** How many rows the rack draws right now (1..DSP_MAX_SLOTS). */
let visibleDspSlots = 1;
/** Slot whose parameters are open, or -1. */
let dspParamsSlot = -1;
/** Slot the picker is filling, or -1. */
let dspPickerSlot = -1;
let lastDspSignature = "";

function dspCatalogEntry(kind) {
  return dspStatus.catalog.find((entry) => entry.id === kind) ?? null;
}

/// The effect's name in the current language, with the label Rust sends as the
/// fallback - a language that has not written one yet still shows the effect.
function dspEffectLabel(entry) {
  if (!entry) return "";
  return tOptional(`dsp.effect.${entry.id}.label`) ?? entry.label;
}

/// Same for the one line the picker shows under the name.
function dspEffectDescription(entry) {
  if (!entry) return "";
  return tOptional(`dsp.effect.${entry.id}.description`) ?? entry.description;
}

/// One knob's name: the locale file may know it, the effect's own descriptor always
/// does (`ParamSpec::label` in `audio/effects.rs`).
function dspParamLabel(kind, spec) {
  return tOptional(`dsp.param.${kind}.${spec.id}`) ?? spec.label;
}

/**
 * True when the effect only runs at one sample rate and the pipeline is at
 * another one (DeepFilterNet3 needs 48 kHz). The engine then passes the signal
 * through untouched, so the rack says so instead of looking broken.
 */
function dspRateMismatch(entry) {
  return Boolean(entry?.sample_rate) && dspStatus.sample_rate !== entry.sample_rate;
}

/** Formats one parameter value the way its unit expects. */
function formatParamValue(spec, value) {
  // A "%" unit means the value is a 0..1 fraction shown as a percentage.
  if (spec.unit === "%") return `${Math.round(value * 100)}%`;
  const digits = spec.step >= 1 ? 0 : spec.step >= 0.1 ? 1 : 2;
  const text = value.toFixed(digits);
  return spec.unit ? `${text} ${spec.unit}` : text;
}

/** "−4 st · 35%" - the summary an occupied row shows next to the name. */
function dspSlotSummary(slot) {
  const entry = dspCatalogEntry(slot.kind);
  if (!entry) return "";
  return entry.params
    .map((spec, index) => formatParamValue(spec, slot.params[index] ?? spec.default))
    .join(" · ");
}

function renderDsp() {
  const enabled = Boolean(dspStatus.enabled);
  const effects = dspStatus.slots.filter(Boolean).length;

  dspEnabled.checked = enabled;
  dspBody.hidden = !enabled;
  dspOffHint.hidden = enabled;
  dspValue.textContent = enabled ? t("common.on") : t("common.off");
  dspValue.classList.toggle("off", !enabled);
  dspDot.className = "status-dot" + (enabled && effects > 0 ? " running" : "");
  dspText.textContent = !enabled
    ? t("common.off")
    : effects === 0
      ? t("dsp.noEffects")
      : tn("dsp.effects", effects) +
        (dspStatus.latency_ms >= 0.5
          ? t("dsp.latency", { ms: Math.round(dspStatus.latency_ms) })
          : "");

  if (!enabled) {
    dspSlots.innerHTML = "";
    lastDspSignature = "";
    return;
  }

  // Grow the rack to whatever the engine reports; a preset can fill slots above
  // the rows that are currently drawn.
  dspStatus.slots.forEach((slot, index) => {
    if (slot) visibleDspSlots = Math.max(visibleDspSlots, index + 1);
  });
  visibleDspSlots = Math.min(Math.max(visibleDspSlots, 1), DSP_MAX_SLOTS);

  const full = visibleDspSlots >= DSP_MAX_SLOTS;
  dspAddSlotBtn.disabled = full;
  dspAddSlotBtn.title = full
    ? t("common.allSlotsUsed", { max: DSP_MAX_SLOTS })
    : t("common.addSlotTitle", { max: DSP_MAX_SLOTS });
  dspSlotCount.textContent = t("common.slotCount", {
    used: visibleDspSlots,
    total: DSP_MAX_SLOTS,
  });

  // Polling every 1.5 s must not rebuild the DOM (that also destroys button
  // focus/hover); only re-render when something actually changed.
  const signature = JSON.stringify([
    visibleDspSlots,
    dspStatus.slots
      .slice(0, visibleDspSlots)
      .map((slot) => (slot ? [slot.kind, slot.params] : null)),
  ]);
  if (signature === lastDspSignature) return;
  lastDspSignature = signature;

  dspSlots.innerHTML = "";
  for (let index = 0; index < visibleDspSlots; index++) {
    dspSlots.appendChild(buildDspRow(index, dspStatus.slots[index] ?? null));
  }
}

/** One row of the rack: an occupied slot or an empty one. */
function buildDspRow(index, slot) {
  const row = document.createElement("div");
  row.className = "vst-slot dsp-slot " + (slot ? "occupied" : "is-empty");
  row.dataset.slot = String(index);

  const idx = document.createElement("span");
  idx.className = "vst-slot-index";
  idx.textContent = "#" + (index + 1);

  if (slot) {
    const entry = dspCatalogEntry(slot.kind);
    const label = dspEffectLabel(entry) || slot.label;

    const handle = document.createElement("span");
    handle.className = "drag-handle";
    handle.title = t("common.dragHandle");
    handle.setAttribute("aria-hidden", "true");

    const name = document.createElement("span");
    name.className = "vst-slot-name";
    name.textContent = label;
    name.title = label;

    const values = document.createElement("span");
    values.className = "dsp-slot-value";
    const mismatch = dspRateMismatch(entry);
    if (mismatch) {
      const needed = entry.sample_rate / 1000;
      const actual = (dspStatus.sample_rate / 1000).toFixed(1);
      values.textContent = t("dsp.inactiveRate", { rate: needed });
      values.classList.add("warn");
      values.title = t("dsp.inactiveRateTitle", { needed, actual });
    } else {
      values.textContent = dspSlotSummary(slot);
    }

    const controls = document.createElement("button");
    controls.className = "btn";
    controls.textContent = t("dsp.controls");
    controls.title = t("dsp.controlsTitle", { label });
    controls.addEventListener("click", (event) => {
      event.stopPropagation();
      openDspParams(index);
    });

    const remove = document.createElement("button");
    remove.className = "btn btn-ghost";
    remove.textContent = "×";
    remove.title = t("dsp.removeTitle");
    remove.addEventListener("click", (event) => {
      event.stopPropagation();
      removeDsp(index);
    });

    row.append(idx, handle, name, values, controls, remove);
    row.tabIndex = 0;
    row.title = t("dsp.rowTitle");
    row.addEventListener("click", () => openDspParams(index));
    row.addEventListener("keydown", (event) => onSlotKeydown(event, index, moveDsp));
    bindSlotDrag(row, index, { container: dspSlots, onMove: moveDsp });
    return row;
  }

  const add = document.createElement("button");
  add.className = "btn vst-add-btn";
  add.textContent = t("dsp.addEffect");
  add.title = t("dsp.addEffectTitle", { slot: index + 1 });
  add.addEventListener("click", (event) => {
    event.stopPropagation();
    openDspPicker(index);
  });

  row.append(idx, add);

  // Only the last, still empty row can be collapsed again.
  if (index === visibleDspSlots - 1 && visibleDspSlots > 1) {
    const collapse = document.createElement("button");
    collapse.className = "btn btn-ghost";
    collapse.textContent = "×";
    collapse.title = t("common.hideEmptySlot");
    collapse.addEventListener("click", (event) => {
      event.stopPropagation();
      removeEmptyDspSlot(index);
    });
    row.appendChild(collapse);
  }

  // The whole empty row is a picker button, not just the small `+ Add effect`.
  row.title = t("dsp.slotPickTitle", { slot: index + 1 });
  row.addEventListener("click", () => openDspPicker(index));
  return row;
}



// --- Picking an effect -----------------------------------------------------

function openDspPicker(slot) {
  dspPickerSlot = slot;
  dspPickerTitle.textContent = t("dsp.pickerSlotTitle", { slot: slot + 1 });
  renderDspPicker();
  dspPickerModal.classList.remove("hidden");
}

/** The picker is a grid of square tiles, one per effect of the catalog. */
function renderDspPicker() {
  dspPicker.innerHTML = "";
  const current = dspStatus.slots[dspPickerSlot] ?? null;

  for (const entry of dspStatus.catalog) {
    const label = dspEffectLabel(entry);
    const description = dspEffectDescription(entry);

    const tile = document.createElement("button");
    tile.type = "button";
    tile.className = "dsp-tile" + (current?.kind === entry.id ? " is-current" : "");
    tile.title = description;

    const name = document.createElement("span");
    name.className = "dsp-tile-name";
    name.textContent = label;

    const line = document.createElement("span");
    line.className = "dsp-tile-description";
    line.textContent = description;

    tile.append(name, line);
    tile.addEventListener("click", () => pickDspEffect(entry.id));
    dspPicker.appendChild(tile);
  }
}

async function pickDspEffect(kind) {
  const slot = dspPickerSlot;
  dspPickerModal.classList.add("hidden");
  if (slot < 0) return;
  try {
    await invoke("load_dsp", { slot, kind });
    await refreshDspStatus();
    // Opening the knobs right away is what makes "I picked an effect" obvious:
    // most effects start neutral and would otherwise do nothing audible yet.
    openDspParams(slot);
    saveDspRack();
  } catch (err) {
    setStatus("error", "dsp.addFailed", { error: err });
  }
}

// --- The parameter window --------------------------------------------------

function openDspParams(slot) {
  const state = dspStatus.slots[slot];
  if (!state) return;
  const entry = dspCatalogEntry(state.kind);
  if (!entry) return;

  dspParamsSlot = slot;
  dspParamsTitle.textContent = t("dsp.slotOf", {
    label: dspEffectLabel(entry) || state.label,
    slot: slot + 1,
  });
  dspParamsDescription.textContent = dspEffectDescription(entry);
  if (dspRateMismatch(entry)) {
    // The effect cannot run at this rate, so say it instead of showing knobs
    // that do nothing.
    dspParamsHint.textContent = t("dsp.needsRate", {
      needed: entry.sample_rate / 1000,
      actual: (dspStatus.sample_rate / 1000).toFixed(1),
    });
  } else {
    dspParamsHint.textContent = tn("dsp.parameters", entry.params.length);
  }
  dspParamsHint.title = dspParamsHint.textContent;
  dspParamsHint.classList.toggle("warn", dspRateMismatch(entry));
  dspParamsList.innerHTML = "";

  entry.params.forEach((spec, index) => {
    const row = document.createElement("div");
    row.className = "dsp-param";

    const head = document.createElement("div");
    head.className = "dsp-param-head";

    const label = document.createElement("span");
    label.className = "dsp-param-label";
    label.textContent = dspParamLabel(state.kind, spec);

    const value = document.createElement("span");
    value.className = "dsp-param-value";

    const slider = document.createElement("input");
    slider.type = "range";
    slider.min = String(spec.min);
    slider.max = String(spec.max);
    slider.step = String(spec.step);
    slider.value = String(state.params[index] ?? spec.default);
    value.textContent = formatParamValue(spec, Number(slider.value));
    paintSlider(slider);

    slider.addEventListener("input", () => {
      const next = Number(slider.value);
      value.textContent = formatParamValue(spec, next);
      paintSlider(slider);
      queueDspParam(slot, index, next);
    });

    head.append(label, value);
    row.append(head, slider);
    dspParamsList.appendChild(row);
  });

  dspParamsModal.classList.remove("hidden");
}

function closeDspParams() {
  dspParamsModal.classList.add("hidden");
  dspParamsSlot = -1;
}

// Slider moves fire hundreds of events per second; the engine gets one call per
// (slot, parameter) per animation frame, the same coalescing the rest of the UI
// uses. The local state is updated right away so the rack row follows the knob.
const pendingDspParams = new Map();
let dspParamFrame = 0;

function queueDspParam(slot, index, value) {
  pendingDspParams.set(`${slot}:${index}`, { slot, index, value });
  if (dspParamFrame) return;
  dspParamFrame = requestAnimationFrame(async () => {
    dspParamFrame = 0;
    const entries = [...pendingDspParams.values()];
    pendingDspParams.clear();
    for (const entry of entries) {
      try {
        await invoke("set_dsp_param", entry);
      } catch (err) {
        setStatus("error", "dsp.parameterFailed", { error: err });
      }
    }
    for (const entry of entries) {
      const state = dspStatus.slots[entry.slot];
      if (state) state.params[entry.index] = entry.value;
    }
    renderDsp();
    saveDspRack();
  });
}

// --- Rack actions ----------------------------------------------------------

/** Master switch. The card is off by default, and off is a bit-exact bypass. */
async function applyDspEnabled() {
  const enabled = dspEnabled.checked;
  // Optimistic: the rack appears/disappears immediately, the engine confirms.
  dspStatus.enabled = enabled;
  renderDsp();
  try {
    await invoke("set_dsp_enabled", { enabled });
    await refreshDspStatus();
  } catch (err) {
    setStatus("error", "dsp.switchFailed", { error: err });
    await refreshDspStatus();
  }
}

function addDspSlot() {
  if (slotDrag?.active || visibleDspSlots >= DSP_MAX_SLOTS) return;
  visibleDspSlots += 1;
  renderDsp();
}

/** Collapses the last row of the rack (it has to be the empty one). */
function removeEmptyDspSlot(index) {
  if (index !== visibleDspSlots - 1 || visibleDspSlots <= 1) return;
  visibleDspSlots -= 1;
  renderDsp();
}

async function removeDsp(slot) {
  try {
    await invoke("remove_dsp", { slot });
    if (dspParamsSlot === slot) closeDspParams();
    await refreshDspStatus();
    saveDspRack();
  } catch (err) {
    setStatus("error", "dsp.removeFailed", { error: err });
  }
}

async function moveDsp(from, to) {
  try {
    await invoke("move_dsp", { from, to });
    if (dspParamsSlot === from) dspParamsSlot = to;
    else if (dspParamsSlot === to) dspParamsSlot = from;
    await refreshDspStatus();
    saveDspRack();
  } catch (err) {
    setStatus("error", "dsp.moveFailed", { error: err });
  }
}

let dspStatusInFlight = false;

/** Pulls the catalog + rack from the engine and redraws. */
async function refreshDspStatus() {
  if (dspStatusInFlight) return;
  dspStatusInFlight = true;
  try {
    dspStatus = await invoke("dsp_status");
    // The parameter window follows the engine: an effect that disappeared (a
    // preset load, a removal elsewhere) closes it.
    if (dspParamsSlot >= 0 && !dspStatus.slots[dspParamsSlot]) {
      closeDspParams();
    }
    renderDsp();
  } catch (err) {
    // Transient while the engine starts; keep the last known state.
  } finally {
    dspStatusInFlight = false;
  }
}

// --- Remembering the rack --------------------------------------------------
//
// The rack itself survives a restart, the master switch does not: the card
// always comes up off. Presets are the shareable version of the same thing.

function rackSnapshot() {
  return dspStatus.slots
    .map((slot, index) => (slot ? { slot: index, kind: slot.kind, params: slot.params } : null))
    .filter(Boolean);
}

/** Coalesced write: a slider drag would otherwise hit localStorage 60x a second. */
let saveRackTimer = 0;

function saveDspRack() {
  if (saveRackTimer) return;
  saveRackTimer = setTimeout(() => {
    saveRackTimer = 0;
    try {
      localStorage.setItem(DSP_RACK_KEY, JSON.stringify(rackSnapshot()));
    } catch {
      // Preferences are a convenience; ignore storage failures.
    }
  }, 300);
}

/** Replays the saved rack into the engine (the effects stay switched off). */
async function restoreDspRack() {
  let saved = [];
  try {
    saved = JSON.parse(localStorage.getItem(DSP_RACK_KEY) || "[]");
  } catch {
    saved = [];
  }
  if (!Array.isArray(saved)) return;
  for (const entry of saved) {
    if (!entry || typeof entry.slot !== "number" || typeof entry.kind !== "string") continue;
    try {
      await invoke("load_dsp", { slot: entry.slot, kind: entry.kind });
      const params = Array.isArray(entry.params) ? entry.params : [];
      for (let index = 0; index < params.length; index++) {
        await invoke("set_dsp_param", { slot: entry.slot, index, value: params[index] });
      }
      visibleDspSlots = Math.max(visibleDspSlots, entry.slot + 1);
    } catch {
      // An effect this build no longer knows is simply skipped.
    }
  }
}


// Slider moves are coalesced per parameter in `queueDspParam`; nothing else in
// the window streams values continuously.

startBtn.addEventListener("click", start);
stopBtn.addEventListener("click", stop);
refreshBtn.addEventListener("click", refreshDevices);
inputSelect.addEventListener("change", () => {
  savePrefs();
  // The channel picker follows the device (channel count, saved choice).
  syncChannelChoices();
  // The mic test bar follows the newly selected device immediately.
  syncMicPreview();
});
inputChannelsSelect.addEventListener("change", savePrefs);
micTestEnabledEl.addEventListener("change", applyMicTest);
monitorSelect.addEventListener("change", () => applyMonitor(true));
cableSelect.addEventListener("change", savePrefs);
monitorEnabled.addEventListener("change", () => applyMonitor(true));
dspEnabled.addEventListener("change", applyDspEnabled);
dspAddSlotBtn.addEventListener("click", addDspSlot);
dspPickerClose.addEventListener("click", () => dspPickerModal.classList.add("hidden"));
dspParamsClose.addEventListener("click", closeDspParams);
dspParamsRemove.addEventListener("click", () => {
  if (dspParamsSlot >= 0) removeDsp(dspParamsSlot);
});
vstLoadBtn.addEventListener("click", loadVst);
vstAddSlotBtn.addEventListener("click", addSlot);

// --- The rack: a dynamic list of slots --------------------------------------
//
// The host always has `MAX_SLOTS` slots, but nobody fills ten of them: the rack
// only draws the slots that are in use plus the empty ones the user asked for
// with `+ Add slot`, so a two-plugin chain is two rows instead of ten. Slot
// indices are the chain order, so a hidden slot is simply an empty one.

const MAX_SLOTS = 10;
/// How many rows the rack shows right now (1..MAX_SLOTS).
let visibleSlots = 1;
/// Last status from the host; the row renderer and the preset loader both read
/// it, and `+ Add slot` has to know which slots are free.
let vstStatus = { slots: [], alive: false, ready: false, error: null };

/// First slot without a plugin, or -1 when every slot is taken.
function firstFreeSlot() {
  for (let index = 0; index < MAX_SLOTS; index++) {
    if (!vstStatus.slots[index]?.name) return index;
  }
  return -1;
}

/// Grows the rack so every plugin the host reports has a row (a preset can fill
/// slots above the rows that are currently drawn).
function fitSlotsToRack(slots) {
  let needed = 0;
  slots.forEach((slot, index) => {
    if (slot.name) needed = Math.max(needed, index + 1);
  });
  if (needed > visibleSlots) visibleSlots = Math.min(needed, MAX_SLOTS);
}

/// `+ Add slot`: appends an empty row (up to `MAX_SLOTS`) and nothing else.
///
/// It used to open the picker right away, which decided *for* the user where the
/// plugin goes; now the new row simply exists and its `+ Add plugin` button opens
/// the picker whenever - and for whichever slot - the user wants it.
function addSlot() {
  if (slotDrag?.active || visibleSlots >= MAX_SLOTS) return;
  visibleSlots += 1;
  renderVstSlots();
}

/// Collapses the last row of the rack (it has to be the empty one).
function removeEmptySlot(index) {
  if (index !== visibleSlots - 1 || visibleSlots <= 1) return;
  visibleSlots -= 1;
  renderVstSlots();
}

function renderVstSlots() {
  // A drag in progress owns the DOM: rebuilding the rows now would cancel it.
  if (slotDrag?.active) return;

  const { slots, alive, ready, error } = vstStatus;
  fitSlotsToRack(slots);

  const full = visibleSlots >= MAX_SLOTS;
  vstAddSlotBtn.disabled = full;
  vstAddSlotBtn.title = full
    ? t("common.allSlotsUsed", { max: MAX_SLOTS })
    : t("common.addSlotTitle", { max: MAX_SLOTS });
  vstSlotCount.textContent = t("common.slotCount", { used: visibleSlots, total: MAX_SLOTS });

  // Polling every second must not rebuild the DOM (that also destroys button
  // focus/hover); only re-render when something actually changed.
  const signature = JSON.stringify([
    alive,
    ready,
    error,
    visibleSlots,
    slots.slice(0, visibleSlots).map((slot) => [slot.name, slot.loading, slot.editor_open]),
  ]);
  if (signature === lastVstSignature) return;
  lastVstSignature = signature;

  vstSlots.innerHTML = "";
  for (let index = 0; index < visibleSlots; index++) {
    // The host reports all ten slots; the rack only shows the first N.
    const slot = slots[index] ?? { name: null, loading: false, editor_open: false };
    const row = document.createElement("div");
    row.className = "vst-slot " + (slot.name ? "occupied" : "is-empty");
    row.dataset.slot = String(index);

    const idx = document.createElement("span");
    idx.className = "vst-slot-index";
    // The protocol counts slots from 0; people (and the host's own messages)
    // count them from 1, so the rack shows #1 for the first slot.
    idx.textContent = "#" + (index + 1);

    if (slot.name) {
      // Drag the whole row; the dots on the left advertise it.
      const handle = document.createElement("span");
      handle.className = "drag-handle";
      handle.title = t("common.dragHandle");
      handle.setAttribute("aria-hidden", "true");

      const name = document.createElement("span");
      name.className = "vst-slot-name";
      name.textContent = slot.loading ? t("vst.loading", { name: slot.name }) : slot.name;
      name.title = slot.name;

      const openBtn = document.createElement("button");
      openBtn.className = "btn";
      if (slot.editor_open) {
        openBtn.textContent = t("common.close");
        openBtn.title = t("vst.closeTitle");
        openBtn.addEventListener("click", () => closeVstEditor(index));
      } else {
        openBtn.textContent = t("vst.open");
        openBtn.title = t("vst.openTitle");
        openBtn.addEventListener("click", () => openVstEditor(index));
      }

      const removeBtn = document.createElement("button");
      removeBtn.className = "btn btn-ghost";
      removeBtn.textContent = "×";
      removeBtn.title = t("common.remove");
      removeBtn.addEventListener("click", () => removeVst(index));

      row.appendChild(idx);
      row.appendChild(handle);
      row.appendChild(name);
      row.appendChild(openBtn);
      row.appendChild(removeBtn);

      row.tabIndex = 0;
      row.title = t("vst.rowTitle");
      row.addEventListener("keydown", (event) => onSlotKeydown(event, index, moveVst));
      bindSlotDrag(row, index, { container: vstSlots, onMove: moveVst });
    } else {
      const addBtn = document.createElement("button");
      addBtn.className = "btn vst-add-btn";
      addBtn.textContent = t("vst.addPlugin");
      addBtn.title = t("vst.addPluginTitle", { slot: index + 1 });
      addBtn.addEventListener("click", () => openPicker(index));

      row.appendChild(idx);
      row.appendChild(addBtn);

      // An empty row that was added with `+ Add slot` can be collapsed again -
      // only the last one, otherwise the rows below it would change number.
      if (index === visibleSlots - 1 && visibleSlots > 1) {
        const collapseBtn = document.createElement("button");
        collapseBtn.className = "btn btn-ghost";
        collapseBtn.textContent = "×";
        collapseBtn.title = t("common.hideEmptySlot");
        collapseBtn.addEventListener("click", () => removeEmptySlot(index));
        row.appendChild(collapseBtn);
      }
    }

    vstSlots.appendChild(row);
  }

  vstDot.className =
    "status-dot" + (error ? " error" : alive ? " running" : "");

  if (error) {
    vstText.textContent = t("vst.hostError", { error });
  } else if (!alive) {
    vstText.textContent = t("vst.hostStopped");
  } else {
    vstText.textContent = ready ? t("vst.hostRunning") : t("vst.hostStarting");
  }
}

// --- Moving plugins between slots ------------------------------------------
//
// This uses pointer events instead of HTML5 drag and drop: on Windows Tauri
// replaces the WebView2 drag-drop handler (to report OS file drops), and that
// stops `dragstart`/`drop` from ever firing inside the page. Pointer events are
// unaffected - and they let the dragged slot follow the cursor.
//
// The slot index is the order in which the host runs the plugins, so dragging a
// plugin to another slot changes the chain; the host re-creates the instance and
// restores its parameters from disk (see `audio/vst_state.rs`).

/// Movement in pixels before a press turns into a drag.
const SLOT_DRAG_THRESHOLD = 5;

let slotDrag = null;

/// Wires the drag gesture of one rack row.
///
/// `target.container` is the rack element (only `.vst-slot` rows inside it are
/// drop targets, which is what keeps the two racks apart) and
/// `target.onMove(from, to)` performs the move.
function bindSlotDrag(row, index, target) {
  row.addEventListener("pointerdown", (event) => onSlotPointerDown(event, index, target));
  row.addEventListener("pointermove", onSlotPointerMove);
  row.addEventListener("pointerup", onSlotPointerUp);
  row.addEventListener("pointercancel", onSlotPointerCancel);
}

function onSlotPointerDown(event, from, target) {
  if (event.button !== 0) return;
  // Open / × / Controls must keep working, and a click on them must not start
  // a drag.
  if (event.target.closest("button")) return;

  const row = event.currentTarget;
  slotDrag = {
    from,
    row,
    container: target.container,
    onMove: target.onMove,
    pointerId: event.pointerId,
    startX: event.clientX,
    startY: event.clientY,
    active: false,
    ghost: null,
    target: null,
  };
  // Keep receiving move/up even when the cursor leaves the row.
  try {
    row.setPointerCapture?.(event.pointerId);
  } catch {
    // Synthetic events (and a few environments) have no capturable pointer.
  }
}

function onSlotPointerMove(event) {
  const drag = slotDrag;
  if (!drag || event.pointerId !== drag.pointerId) return;

  if (!drag.active) {
    const moved = Math.hypot(
      event.clientX - drag.startX,
      event.clientY - drag.startY,
    );
    if (moved < SLOT_DRAG_THRESHOLD) return;
    beginSlotDrag(drag);
  }

  event.preventDefault();
  placeGhost(drag, event.clientX, event.clientY);
  highlightSlotUnder(drag, event.clientX, event.clientY);
}

function onSlotPointerUp(event) {
  const drag = slotDrag;
  if (!drag || event.pointerId !== drag.pointerId) return;
  slotDrag = null;

  const wasActive = drag.active;
  const target = drag.target;
  finishSlotDrag(drag);

  if (wasActive && target !== null && target !== drag.from) {
    drag.onMove(drag.from, target);
  }
}

function onSlotPointerCancel() {
  const drag = slotDrag;
  slotDrag = null;
  if (drag) finishSlotDrag(drag);
}

function beginSlotDrag(drag) {
  drag.active = true;
  drag.row.classList.add("is-dragging");
  document.body.classList.add("slot-dragging");

  const ghost = drag.row.cloneNode(true);
  ghost.classList.remove("is-dragging", "is-drop-target");
  ghost.classList.add("slot-ghost");
  ghost.style.width = `${drag.row.getBoundingClientRect().width}px`;
  ghost.querySelectorAll("button").forEach((button) => button.remove());
  document.body.appendChild(ghost);
  drag.ghost = ghost;
}

function placeGhost(drag, x, y) {
  if (!drag.ghost) return;
  const rect = drag.ghost.getBoundingClientRect();
  drag.ghost.style.left = `${x - rect.width / 2}px`;
  drag.ghost.style.top = `${y - rect.height / 2}px`;
}

function highlightSlotUnder(drag, x, y) {
  // The ghost has `pointer-events: none`, so this hits the row below it.
  const element = document.elementFromPoint(x, y);
  const row = element?.closest(".vst-slot") ?? null;
  const target =
    row && drag.container.contains(row) ? Number(row.dataset.slot) : null;
  if (target === drag.target) return;

  drag.target = target;
  drag.container
    .querySelectorAll(".is-drop-target")
    .forEach((node) => node.classList.remove("is-drop-target"));
  if (target !== null && target !== drag.from) row.classList.add("is-drop-target");
}

function finishSlotDrag(drag) {
  drag.active = false;
  drag.target = null;
  drag.ghost?.remove();
  drag.ghost = null;
  drag.row.classList.remove("is-dragging");
  document.body.classList.remove("slot-dragging");
  drag.container
    .querySelectorAll(".is-drop-target")
    .forEach((node) => node.classList.remove("is-drop-target"));
}

function onSlotKeydown(event, index, onMove) {
  if (!event.altKey) return;
  const delta = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
  if (delta === 0) return;
  const target = index + delta;
  // Moving down past the last row grows the rack: the chain just gets longer.
  if (target < 0 || target >= MAX_SLOTS) return;
  event.preventDefault();
  onMove(index, target);
}

async function moveVst(from, to) {
  try {
    await invoke("move_vst", { from, to });
    setStatus("", "vst.moveDone", { from: from + 1, to: to + 1 });
  } catch (err) {
    setStatus("error", "dsp.moveFailed", { error: err });
  }
  await refreshVstStatus();
}

let vstStatusInFlight = false;

async function refreshVstStatus() {
  if (vstStatusInFlight) return;
  vstStatusInFlight = true;
  try {
    vstStatus = await invoke("vst_status");
    renderVstSlots();
  } catch (err) {
    // The VST host may not be running yet; ignore transient errors.
  } finally {
    vstStatusInFlight = false;
  }
}

async function loadVst() {
  const path = vstPath.value.trim();
  if (!path) {
    setStatus("error", "vst.enterPath");
    return;
  }
  // There is no slot picker any more: a typed path goes into the first free slot.
  const slot = firstFreeSlot();
  if (slot < 0) {
    setStatus("error", "vst.allUsed", { max: MAX_SLOTS });
    return;
  }
  try {
    await invoke("load_vst", { slot, path });
    vstPath.value = "";
    await refreshVstStatus();
  } catch (err) {
    setStatus("error", "vst.loadFailed", { error: err });
  }
}

async function removeVst(slot) {
  try {
    await invoke("remove_vst", { slot });
    await refreshVstStatus();
  } catch (err) {
    setStatus("error", "vst.removeFailed", { error: err });
  }
}

async function openVstEditor(slot) {
  try {
    await invoke("open_vst_editor", { slot });
  } catch (err) {
    setStatus("error", "vst.openEditorFailed", { error: err });
  }
  // The window is created on the host's editor thread; give it a moment before
  // the status poll picks up the new state.
  setTimeout(refreshVstStatus, 120);
}

async function closeVstEditor(slot) {
  try {
    await invoke("close_vst_editor", { slot });
  } catch (err) {
    setStatus("error", "vst.closeEditorFailed", { error: err });
  }
  setTimeout(refreshVstStatus, 120);
}

function openPicker(slot) {
  currentSlot = slot;
  renderVstModal(scannedPlugins);
  vstModal.classList.remove("hidden");
  // Typing right away is what people do with a long plugin list.
  setTimeout(() => vstSearch.focus(), 30);
}

/// Applies the search box to a plugin list ("cortex comp" matches both words).
function filterPlugins(plugins) {
  const query = vstSearch.value.trim().toLowerCase();
  if (!query) return plugins;
  const terms = query.split(/\s+/);
  return plugins.filter((plugin) => {
    const haystack = `${plugin.name} ${plugin.path}`.toLowerCase();
    return terms.every((term) => haystack.includes(term));
  });
}

let scanning = false;
let scanRaf = 0;
let scanStartedAt = 0;
let scanUnlisten = null;
const scanState = { total: 0, found: 0, list: [] };
// A fast folder finishes in a few milliseconds; showing the progress UI for a
// moment avoids a jarring flash and makes it clear a scan happened.
const MIN_SCAN_DISPLAY_MS = 450;

async function browseVst() {
  if (scanning) return;

  // Opened from a row's picker, that row stays the target. Opened from the bar
  // next to the path field, the first slot that is still free is the target.
  if (vstModal.classList.contains("hidden")) {
    const target = firstFreeSlot();
    if (target < 0) {
      setStatus("error", "vst.allUsed", { max: MAX_SLOTS });
      return;
    }
    currentSlot = target;
  }

  let folder;
  try {
    folder = await invoke("pick_folder");
  } catch (err) {
    setStatus("error", "vst.folderPickerFailed", { error: err });
    return;
  }
  if (!folder) return;

  vstModal.classList.remove("hidden");
  startScanUi(folder);

  try {
    const plugins = await invoke("scan_vst_folder", { folder });
    const elapsed = performance.now() - scanStartedAt;
    if (elapsed < MIN_SCAN_DISPLAY_MS) {
      await new Promise((resolve) =>
        setTimeout(resolve, MIN_SCAN_DISPLAY_MS - elapsed),
      );
    }
    scannedPlugins = plugins;
    finishScanUi(folder, plugins);
    renderVstModal(plugins);
  } catch (err) {
    scanning = false;
    vstScanPanel.classList.add("hidden");
    setStatus("error", "vst.scanFailed", { error: err });
  }
}

function startScanUi(folder) {
  scanning = true;
  scanStartedAt = performance.now();
  scanState.total = 0;
  scanState.found = 0;
  scanState.list = [];
  vstModalList.innerHTML = "";
  vstScanPanel.classList.remove("hidden");
  vstScanHint.textContent = folder;
  vstScanHint.title = folder;
  vstScanFill.style.width = "0%";
  vstScanCurrent.textContent = t("vst.lookingForDlls");
  vstScanCurrent.title = "";
  vstScanCounts.textContent = "";
  vstScanPanel.classList.remove("is-done");
  loadScanListener();
}

function finishScanUi(folder, plugins) {
  scanning = false;
  vstScanFill.style.width = "100%";
  const count = plugins.length;
  vstScanCurrent.textContent = count === 0 ? t("vst.foundNone") : tn("vst.foundPlugins", count);
  vstScanCurrent.title = "";
  vstScanHint.textContent = folder;
  vstScanHint.title = folder;
  vstScanCounts.textContent =
    scanState.total > 0 ? tn("vst.filesChecked", scanState.total) : "";
  // The scan is over: the spinner becomes a static tick.
  vstScanPanel.classList.add("is-done");
}

async function loadScanListener() {
  if (scanUnlisten) return;
  try {
    const { listen } = window.__TAURI__.event;
    scanUnlisten = await listen("vst-scan", (event) => onScanProgress(event.payload));
  } catch (err) {
    // Progress is a nicety; the scan itself still reports its result.
  }
}

function onScanProgress(progress) {
  if (!scanning || progress.done) return;
  scanState.total = progress.total;
  const percent =
    progress.total > 0 ? Math.round((progress.index / progress.total) * 100) : 0;
  vstScanFill.style.width = `${percent}%`;
  vstScanCurrent.textContent = progress.name || "…";
  vstScanCurrent.title = progress.path || progress.name || "";

  if (progress.found) {
    scanState.found += 1;
    scanState.list.push({ name: progress.name, path: progress.path });
    scheduleScanListRender();
  }

  const scanned = progress.index;
  vstScanCounts.textContent = tn("vst.scanProgress", scanState.found, {
    scanned,
    total: progress.total,
  });
}

function scheduleScanListRender() {
  if (scanRaf) return;
  scanRaf = requestAnimationFrame(() => {
    scanRaf = 0;
    renderVstModal(scanState.list, { liveAppend: true });
  });
}

function renderVstModal(plugins, options = {}) {
  // When appending during a scan, keep the items that are already on screen and
  // only animate the ones that appeared since the previous render.
  const alreadyShown = options.liveAppend ? vstModalList.childElementCount : 0;
  vstModalList.innerHTML = "";

  const visible = filterPlugins(plugins ?? []);
  if (visible.length === 0) {
    const empty = document.createElement("div");
    empty.className = "modal-empty";
    const filtered = (plugins?.length ?? 0) > 0;
    empty.textContent = filtered
      ? t("vst.noMatch")
      : scanning
        ? t("vst.searching")
        : t("vst.empty");
    vstModalList.appendChild(empty);
    return;
  }

  visible.forEach((plugin, index) => {
    const item = document.createElement("div");
    item.className = "modal-item";
    if (options.liveAppend && index >= alreadyShown) {
      item.classList.add("is-new");
    }

    const name = document.createElement("span");
    name.className = "modal-item-name";
    name.textContent = plugin.name;

    const path = document.createElement("span");
    path.className = "modal-item-path";
    path.textContent = plugin.path;

    item.appendChild(name);
    item.appendChild(path);
    item.addEventListener("click", () => selectVstPlugin(plugin));
    vstModalList.appendChild(item);
  });
}

async function selectVstPlugin(plugin) {
  vstModal.classList.add("hidden");
  try {
    await invoke("load_vst", { slot: currentSlot, path: plugin.path });
    await refreshVstStatus();
  } catch (err) {
    setStatus("error", "vst.loadFailed", { error: err });
  }
}

// --- Presets ----------------------------------------------------------------
//
// A preset is a named snapshot of the voice settings *and* the plugin rack:
// every occupied slot with its .dll path and parameter values. The Rust side
// writes one JSON file per preset to `%LOCALAPPDATA%\kenku\presets` (see
// `src-tauri/src/audio/preset.rs`), so presets survive a restart and deleting
// one removes its file from the PC as well. The row's × asks for a second click
// on the same row instead of opening a dialog - the window has none.

let presets = [];
let activePreset = "";
let presetBusy = false;
let pendingPresetDelete = null;

function presetMeta(preset) {
  const plugins = preset.slot_count;
  const effects = preset.dsp_count ?? 0;
  const parts = [];
  parts.push(
    plugins === 0 ? t("preset.metaNoPlugins") : tn("preset.metaPlugins", plugins),
  );
  if (effects > 0) {
    parts.push(tn("dsp.effects", effects));
  }
  if (preset.modified) {
    parts.push(
      // The date reads the way the language writes dates, not the way the PC is set
      // up: a window in Russian should not print "12/08/2026" for August.
      new Date(preset.modified).toLocaleDateString(locale(), {
        day: "2-digit",
        month: "2-digit",
        year: "numeric",
      }),
    );
  }
  return parts.join(" · ");
}

function renderPresets() {
  resetPendingPresetDelete();
  presetList.innerHTML = "";
  presetCount.textContent =
    presets.length === 0 ? t("preset.countNone") : tn("preset.count", presets.length);

  if (presets.length === 0) {
    const empty = document.createElement("div");
    empty.className = "preset-empty";
    empty.textContent = t("preset.empty");
    presetList.appendChild(empty);
    return;
  }

  for (const preset of presets) {
    const row = document.createElement("div");
    row.className = "preset-row" + (preset.name === activePreset ? " is-active" : "");
    row.dataset.name = preset.name;

    // The whole left side loads the preset, so the row works with the keyboard.
    const load = document.createElement("button");
    load.type = "button";
    load.className = "preset-load";
    load.title = t("preset.loadTitle", { name: preset.name });
    load.addEventListener("click", () => loadPreset(preset.name));

    const name = document.createElement("span");
    name.className = "preset-name";
    name.textContent = preset.name;

    const meta = document.createElement("span");
    meta.className = "preset-meta";
    meta.textContent = presetMeta(preset);
    if (preset.plugins.length > 0) meta.title = preset.plugins.join("\n");

    load.appendChild(name);
    load.appendChild(meta);

    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "btn btn-ghost preset-delete";
    remove.textContent = "×";
    remove.title = t("preset.deleteTitle");
    remove.addEventListener("click", () => requestDeletePreset(preset.name, remove));

    row.appendChild(load);
    row.appendChild(remove);
    presetList.appendChild(row);
  }
}

function requestDeletePreset(name, button) {
  // The first click arms the button, the second one really deletes.
  if (pendingPresetDelete?.name !== name) {
    resetPendingPresetDelete();
    button.textContent = t("preset.deleteConfirm");
    button.classList.add("is-confirming");
    button.title = t("preset.deleteConfirmTitle");
    const timer = setTimeout(resetPendingPresetDelete, 4000);
    pendingPresetDelete = { name, button, timer };
    return;
  }
  resetPendingPresetDelete();
  deletePreset(name);
}

function resetPendingPresetDelete() {
  if (!pendingPresetDelete) return;
  clearTimeout(pendingPresetDelete.timer);
  pendingPresetDelete.button.textContent = "×";
  pendingPresetDelete.button.classList.remove("is-confirming");
  pendingPresetDelete.button.title = t("preset.deleteTitle");
  pendingPresetDelete = null;
}

async function refreshPresets() {
  try {
    presets = await invoke("list_presets");
  } catch (err) {
    presets = [];
    setStatus("error", "preset.listFailed", { error: err });
  }
  if (activePreset && !presets.some((preset) => preset.name === activePreset)) {
    activePreset = "";
  }
  renderPresets();
}

async function savePreset() {
  if (presetBusy) return;
  const name = presetName.value.trim();
  if (!name) {
    setStatus("error", "preset.nameRequired");
    presetName.focus();
    return;
  }

  presetBusy = true;
  presetSaveBtn.disabled = true;
  presetSaveBtn.textContent = t("preset.saving");
  try {
    // The engine holds the built-in chain itself (it is the desired state the
    // window has been writing to all along), so the preset is captured there -
    // no values have to be passed in from the DOM.
    const saved = await invoke("save_preset", { name });
    activePreset = saved.name;
    presetName.value = saved.name;
    await refreshPresets();
    setStatus("", "preset.saved", { name: saved.name });
  } catch (err) {
    setStatus("error", "preset.saveFailed", { error: err });
  } finally {
    presetBusy = false;
    presetSaveBtn.disabled = false;
    presetSaveBtn.textContent = t("common.save");
  }
}

async function loadPreset(name) {
  if (presetBusy) return;
  presetBusy = true;
  setStatus("", "preset.loading", { name });
  try {
    const result = await invoke("load_preset", { name });
    const preset = result.preset;

    // Rust already applied the built-in chain and the plugin rack; pull both
    // back so the window matches what is being heard.
    activePreset = preset.name;
    presetName.value = preset.name;
    renderPresets();
    await refreshDspStatus();
    await refreshVstStatus();
    saveDspRack();

    const warnings = result.warnings ?? [];
    if (warnings.length === 0) {
      setStatus("", "preset.loaded", { name: preset.name });
    } else {
      // The full list goes to the console, the bar gets the short version.
      console.warn(t("preset.loadedWithProblems", { name: preset.name }), warnings);
      setStatus(
        "error",
        warnings.length === 1
          ? warnings[0]
          : tn("preset.notRestored", warnings.length, { name: preset.name }),
      );
    }
  } catch (err) {
    setStatus("error", "preset.loadFailed", { error: err });
  } finally {
    presetBusy = false;
  }
}

async function deletePreset(name) {
  try {
    await invoke("delete_preset", { name });
    if (activePreset === name) activePreset = "";
    await refreshPresets();
    setStatus("", "preset.deleted", { name });
  } catch (err) {
    setStatus("error", "preset.deleteFailed", { error: err });
  }
}


async function refreshStats() {
  try {
    const stats = await invoke("system_stats");
    cpuValue.textContent = stats.cpu_percent.toFixed(1) + "%";
    ramValue.textContent = stats.memory_mb.toFixed(1) + " MB";
    vstCpuValue.textContent = stats.host_cpu_percent.toFixed(1) + "%";
    vstRamValue.textContent = stats.host_memory_mb.toFixed(1) + " MB";
  } catch (err) {
    // ignore
  }

  try {
    const audio = await invoke("audio_stats");
    setRunning(audio.running);
    latencyValue.textContent = audio.running
      ? `${audio.latency_ms.toFixed(0)} ms`
      : "—";
    sampleRateValue.textContent = audio.running
      ? `${(audio.sample_rate / 1000).toFixed(1)} kHz / ${audio.block_frames}`
      : "—";
    const xruns = audio.output_xruns + audio.input_xruns;
    const dropped = audio.dropped_input + audio.dropped_output;
    xrunValue.textContent = audio.running
      ? `${xruns}${dropped > 0 ? t("stats.dropped", { n: dropped }) : ""}`
      : "—";
    xrunValue.classList.toggle("stat-bad", xruns + dropped > 0);

    sinksValue.textContent =
      audio.running && audio.sinks.length > 0
        ? audio.sinks.map((sink) => shortDeviceName(sink.name)).join(" + ")
        : "—";
    sinksValue.title =
      audio.running && audio.sinks.length > 0
        ? audio.sinks
            .map((sink) =>
              t("stats.sinkLine", {
                role: sink.role,
                name: sink.name,
                xruns: sink.xruns,
                dropped: sink.dropped,
                resyncs: sink.resyncs,
              }),
            )
            .join("\n")
        : "";
    const hasMonitorSink = audio.sinks.some((sink) => sink.role === "monitor");
    if (audio.running) {
      if (hasMonitorSink) {
        // While the pipeline runs the engine is the source of truth.
        monitorEnabled.checked = audio.monitor_enabled;
        // ...for the level too, but not while the user is dragging the slider.
        if (audio.monitor_gain != null && document.activeElement !== monitorGain) {
          const percent = Math.round(audio.monitor_gain * 100);
          if (Number(monitorGain.value) !== percent) {
            monitorGain.value = String(percent);
            monitorGainValue.textContent = `${percent}%`;
            paintSlider(monitorGain);
          }
        }
        renderMonitorLabel(true, audio.monitor_enabled);
      } else {
        // A monitor was selected but its stream is not open: nothing to hear.
        renderMonitorLabel(false, monitorEnabled.checked);
      }
    }
    const peak = audio.cable_peak ?? 0;
    cableMeter.style.width = `${Math.min(100, Math.round(peak * 100))}%`;
    cableMeter.parentElement.title = audio.running
      ? peak > 0.0005
        ? t("stats.cableLevel", { db: (20 * Math.log10(peak)).toFixed(0) })
        : t("stats.cableSilent")
      : t("stats.notRunning");
  } catch (err) {
    // ignore
  }
}

vstBrowseBtn.addEventListener("click", browseVst);
presetSaveBtn.addEventListener("click", savePreset);
presetName.addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    savePreset();
  }
});
vstModalBrowse.addEventListener("click", browseVst);
vstModalClose.addEventListener("click", () => vstModal.classList.add("hidden"));
vstSearch.addEventListener("input", () => {
  renderVstModal(scanning ? scanState.list : scannedPlugins);
});
// Escape closes any dialog, like every other window.
document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  for (const modal of [vstModal, dspPickerModal, dspParamsModal]) {
    modal.classList.add("hidden");
  }
  dspParamsSlot = -1;
});

/// After a language change this page rebuilds the text it writes itself - the
/// markup is repainted by `initI18n`, the counts, hints and tooltips built here are
/// not. The signature caches are dropped on purpose: they exist to keep a poll from
/// rebuilding an unchanged rack, which is exactly what has to happen now.
///
/// Before `init()` has finished the page is drawing itself for the first time (and
/// does it in the language that was just loaded), so there is nothing to repaint -
/// and repainting would only flash a "no cable found" hint before the devices exist.
function relocalize() {
  if (!pageReady) return;
  paintStatus();
  renderMonitorLabel(Boolean(monitorSelect.value), monitorEnabled.checked);
  updateCableHint(lastVirtualCount);
  lastDspSignature = "";
  renderDsp();
  lastVstSignature = "";
  renderVstSlots();
  renderPresets();
  micLabelState = "";
  if (micTestEnabled) {
    micMeter.title = t("mic.liveTitle");
    renderMicLabel("—", "idle");
  } else {
    resetMicMeter();
  }
}

window.addEventListener("i18n:changed", relocalize);

async function init() {
  loadScanListener();
  loadWindowAnimationListeners();
  // The gear popup: appearance, the panel's extra bindings, About - and the
  // language, which is read from `settings.json` before anything draws text: every
  // label below asks `t()` for its words.
  await initAppSettings();
  // The window's own title bar: buttons, dragging, Snap Layouts.
  initTitlebar();
  // The mic test bar runs on its own clock: it polls the engine and animates
  // the level independently of the once-a-second stats refresh.
  requestAnimationFrame(drawMicMeter);
  // Restore "hear myself" before the devices are rendered: `refreshDevices`
  // pushes the value to the engine. Off unless the user left it on - the monitor
  // plays on the default playback device, which a Discord screen share records, so
  // it is opt-in rather than something to discover after the first stream.
  const prefs = loadPrefs();
  monitorEnabled.checked = prefs.monitorOn === true;
  // The level belongs to the headphone path only: it starts from the saved value and
  // is pushed to the engine before the first block plays.
  if (prefs.monitorGain != null) {
    monitorGain.value = String(Math.round(prefs.monitorGain));
  }
  applyMonitorGain(false);
  invoke("set_monitor_gain", { value: Number(monitorGain.value) / 100 }).catch(() => {});
  paintSliders();
  // The mic test is off unless it was left on: measuring all the time is exactly
  // what the switch exists to avoid.
  micTestEnabled = prefs.micTestOn === true;
  micTestEnabledEl.checked = micTestEnabled;
  if (micTestEnabled) {
    micMeter.title = t("mic.liveTitle");
    renderMicLabel("—", "idle");
  } else {
    resetMicMeter();
  }
  await refreshDevices();
  // Mirror the enumerated routing into `routing.json` right away: the sound panel
  // seeds its own device choice from that file, and until now it was only written
  // when the user touched a picker - a fresh install left it missing.
  savePrefs();
  // The built-in rack comes back from local storage, but the master switch
  // always starts off - the card is off by default, every time.
  await restoreDspRack();
  await refreshDspStatus();
  await refreshVstStatus();
  await refreshPresets();
  refreshStats();
  setStatus("", "common.stopped");
  // From here on a language change repaints this page as well (`relocalize`).
  pageReady = true;
  setInterval(refreshVstStatus, 1500);
  setInterval(refreshDspStatus, 1500);
  setInterval(refreshStats, 1000);
}

init();
