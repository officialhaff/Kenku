const { invoke } = window.__TAURI__.core;

const inputSelect = document.querySelector("#input-device");
const monitorSelect = document.querySelector("#monitor-device");
const cableSelect = document.querySelector("#cable-device");
const cableHint = document.querySelector("#cable-hint");
const startBtn = document.querySelector("#start-btn");
const stopBtn = document.querySelector("#stop-btn");
const refreshBtn = document.querySelector("#refresh-btn");
const statusDot = document.querySelector("#status-dot");
const statusText = document.querySelector("#status-text");
const pitchSlider = document.querySelector("#pitch-slider");
const denoiseSlider = document.querySelector("#denoise-slider");
const pitchValue = document.querySelector("#pitch-value");
const denoiseValue = document.querySelector("#denoise-value");
const pitchEnabled = document.querySelector("#pitch-enabled");
const denoiseEnabled = document.querySelector("#denoise-enabled");
const pitchField = document.querySelector("#pitch-field");
const denoiseField = document.querySelector("#denoise-field");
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
const monitorSwitch = document.querySelector("#monitor-switch");
const monitorEnabled = document.querySelector("#monitor-enabled");
const monitorValue = document.querySelector("#monitor-value");
const presetName = document.querySelector("#preset-name");
const presetSaveBtn = document.querySelector("#preset-save-btn");
const presetList = document.querySelector("#preset-list");
const presetCount = document.querySelector("#preset-count");

let running = false;
let scannedPlugins = [];
let currentSlot = 0;
let lastVstSignature = "";

function setStatus(kind, text) {
  statusDot.className = "status-dot" + (kind ? ` ${kind}` : "");
  statusText.textContent = text;
}

function setRunning(value) {
  // The tray menu mirrors the transport buttons (Start/Stop); only tell it when
  // the state really changes - `refreshStats` calls this once a second.
  if (value !== running) {
    invoke("set_tray_running", { running: value }).catch(() => {
      // No tray icon means nothing to update; the window keeps working.
    });
  }
  running = value;
  startBtn.disabled = value;
  stopBtn.disabled = !value;
  inputSelect.disabled = value;
  monitorSelect.disabled = value;
  cableSelect.disabled = value;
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
    option.textContent =
      device.name +
      (device.is_default ? " (default)" : "") +
      (device.is_virtual ? " · virtual" : "");
    select.appendChild(option);
  }
  if ([...select.options].some((option) => option.value === previous)) {
    select.value = previous;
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
        monitor: monitorSelect.value,
        cable: cableSelect.value,
        monitorOn: monitorEnabled.checked,
      }),
    );
  } catch {
    // Preferences are a convenience; ignore storage failures.
  }
}

// --- Local monitoring ("hear myself") --------------------------------------
//
// Hearing yourself is useful while tuning the voice, but during a call it only
// gets in the way (and with speakers it feeds back into the microphone). The
// switch is live: the Rust side keeps the monitor stream open and writes silence
// into it, so the virtual output - and therefore Discord - is not affected at
// all and toggling back on is instant.

function renderMonitorLabel(hasDevice, enabled) {
  monitorValue.textContent = !hasDevice ? "no device" : enabled ? "on" : "muted";
  monitorValue.classList.toggle("off", !hasDevice || !enabled);
  monitorEnabled.disabled = !hasDevice;
  monitorSwitch.title = !hasDevice
    ? "Pick a monitor device to hear yourself"
    : enabled
      ? "You hear the processed voice on the monitor. Click to mute it (Discord keeps working)."
      : "Monitoring is muted - you don't hear yourself. Click to listen again.";
}

function applyMonitor(send = true) {
  const enabled = monitorEnabled.checked;
  const hasDevice = Boolean(monitorSelect.value);
  renderMonitorLabel(hasDevice, enabled);
  if (!send) return;
  invoke("set_monitor", { enabled }).catch((err) =>
    setStatus("error", `Monitor toggle failed: ${err}`),
  );
  savePrefs();
}

function shortDeviceName(name) {
  const core = name.match(/\(([^)]+)\)/);
  return core ? core[1].trim() : name;
}

function updateCableHint(virtualCount) {
  if (virtualCount === 0) {
    cableHint.textContent =
      "Virtual cable not found. Install VB-CABLE (or VoiceMeeter) to send the processed voice to Discord/OBS.";
    cableHint.classList.add("warn");
  } else {
    cableHint.textContent =
      "In the other app pick the cable's recording device as microphone and disable its noise suppression / echo cancellation / AGC.";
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

    // Real hardware only for local monitoring.
    const monitorDevices = list.outputs.filter((d) => !d.is_virtual);
    renderSelect(monitorSelect, monitorDevices, "— none —");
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
    renderSelect(cableSelect, virtualDevices, "— none —");
    if (prefs.cable && virtualDevices.some((d) => d.name === prefs.cable)) {
      cableSelect.value = prefs.cable;
    } else if (virtualDevices.length > 0) {
      cableSelect.value = virtualDevices[0].name;
    }

    updateCableHint(virtualDevices.length);
    applyMonitor(true);
  } catch (err) {
    setStatus("error", `Failed to list devices: ${err}`);
  }
}

async function start() {
  if (!monitorSelect.value && !cableSelect.value) {
    setStatus("error", "Select a monitor and/or a virtual output first");
    return;
  }
  try {
    setStatus("", "starting…");
    await invoke("start", {
      inputDevice: inputSelect.value,
      monitorDevice: monitorSelect.value || null,
      outputDevice: cableSelect.value || null,
      bufferSize: Number(bufferSizeSelect.value),
    });
    setRunning(true);
    setStatus("running", "running");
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
    setStatus("", "stopped");
  } catch (err) {
    setStatus("error", `Stop failed: ${err}`);
  }
}

// --- System tray ------------------------------------------------------------
//
// The tray icon and its menu live in Rust (`src-tauri/src/tray.rs`). Start/Stop
// there are forwarded here, so the device picks, the transport buttons and the
// status text stay in sync. Closing or minimizing the window only hides it -
// quitting is a menu entry.

async function loadTrayListeners() {
  try {
    const { listen } = window.__TAURI__.event;
    await listen("tray-start", () => {
      if (!running) start();
    });
    await listen("tray-stop", () => {
      if (running) stop();
    });
  } catch (err) {
    // No tray icon: the window itself still works.
  }
}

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
    });
    // The faded-out state is already painted, so dropping the class starts the
    // fade back in right away - no extra frame needed.
    await listen("window-show", () => {
      document.documentElement.classList.remove(WINDOW_HIDDEN_CLASS);
    });
  } catch (err) {
    // Without the events the window simply hides and shows without the fade.
  }
}

// --- Built-in effects ------------------------------------------------------
//
// Each effect has an on/off switch. Switching it off sends the neutral value, so
// the Rust side takes its bit-exact bypass path: no copies, no denoiser, no
// pitch shifter, and the slider is hidden so it cannot be changed by accident.

function applyPitch() {
  const enabled = pitchEnabled.checked;
  pitchField.hidden = !enabled;
  const semitones = enabled ? Number(pitchSlider.value) : 0;
  pitchValue.textContent = enabled
    ? (semitones > 0 ? "+" : "") + semitones + " st"
    : "off";
  pitchValue.classList.toggle("off", !enabled);
  syncSliderFill(pitchSlider);
  queueParam("set_pitch", { semitones });
}

function applyDenoise() {
  const enabled = denoiseEnabled.checked;
  denoiseField.hidden = !enabled;
  const percent = enabled ? Number(denoiseSlider.value) : 0;
  denoiseValue.textContent = enabled ? `${percent}%` : "off";
  denoiseValue.classList.toggle("off", !enabled);
  syncSliderFill(denoiseSlider);
  queueParam("set_denoise", { intensity: percent / 100 });
}

// The track is drawn with a gradient that follows the value (see styles.css).
function syncSliderFill(slider) {
  const min = Number(slider.min);
  const max = Number(slider.max);
  const value = Number(slider.value);
  const percent = max > min ? ((value - min) / (max - min)) * 100 : 0;
  slider.style.setProperty("--fill", `${percent.toFixed(2)}%`);
}

// Sliders fire hundreds of events per second while dragging. Sending one IPC
// call per event floods the webview and the audio thread's parameter store, so
// only the latest value per parameter is sent once per animation frame.
const pendingParams = new Map();
let paramFrame = 0;

function queueParam(command, args) {
  pendingParams.set(command, args);
  if (paramFrame) return;
  paramFrame = requestAnimationFrame(async () => {
    paramFrame = 0;
    const entries = [...pendingParams.entries()];
    pendingParams.clear();
    for (const [cmd, payload] of entries) {
      try {
        await invoke(cmd, payload);
      } catch (err) {
        setStatus("error", `${cmd} failed: ${err}`);
      }
    }
  });
}

startBtn.addEventListener("click", start);
stopBtn.addEventListener("click", stop);
refreshBtn.addEventListener("click", refreshDevices);
inputSelect.addEventListener("change", savePrefs);
monitorSelect.addEventListener("change", () => applyMonitor(true));
cableSelect.addEventListener("change", savePrefs);
monitorEnabled.addEventListener("change", () => applyMonitor(true));
pitchEnabled.addEventListener("change", applyPitch);
denoiseEnabled.addEventListener("change", applyDenoise);
pitchSlider.addEventListener("input", applyPitch);
denoiseSlider.addEventListener("input", applyDenoise);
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
    ? "All 10 slots are in use"
    : "Add an empty slot (up to 10)";
  vstSlotCount.textContent = `${visibleSlots} / ${MAX_SLOTS} slots`;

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
      handle.title = "Drag onto another slot to move or swap";
      handle.setAttribute("aria-hidden", "true");

      const name = document.createElement("span");
      name.className = "vst-slot-name";
      name.textContent = slot.loading ? `${slot.name} (loading…)` : slot.name;
      name.title = slot.name;

      const openBtn = document.createElement("button");
      openBtn.className = "btn";
      if (slot.editor_open) {
        openBtn.textContent = "Close";
        openBtn.title = "Close the plugin window";
        openBtn.addEventListener("click", () => closeVstEditor(index));
      } else {
        openBtn.textContent = "Open";
        openBtn.title = "Open the plugin window";
        openBtn.addEventListener("click", () => openVstEditor(index));
      }

      const removeBtn = document.createElement("button");
      removeBtn.className = "btn btn-ghost";
      removeBtn.textContent = "×";
      removeBtn.title = "Remove";
      removeBtn.addEventListener("click", () => removeVst(index));

      row.appendChild(idx);
      row.appendChild(handle);
      row.appendChild(name);
      row.appendChild(openBtn);
      row.appendChild(removeBtn);

      row.tabIndex = 0;
      row.title = "Drag to another slot, or press Alt+↑/↓";
      row.addEventListener("pointerdown", (event) => onSlotPointerDown(event, index));
      row.addEventListener("pointermove", onSlotPointerMove);
      row.addEventListener("pointerup", onSlotPointerUp);
      row.addEventListener("pointercancel", onSlotPointerCancel);
      row.addEventListener("keydown", (event) => onSlotKeydown(event, index));
    } else {
      const addBtn = document.createElement("button");
      addBtn.className = "btn vst-add-btn";
      addBtn.textContent = "+ Add plugin";
      addBtn.title = `Load a plugin into slot ${index + 1}`;
      addBtn.addEventListener("click", () => openPicker(index));

      row.appendChild(idx);
      row.appendChild(addBtn);

      // An empty row that was added with `+ Add slot` can be collapsed again -
      // only the last one, otherwise the rows below it would change number.
      if (index === visibleSlots - 1 && visibleSlots > 1) {
        const collapseBtn = document.createElement("button");
        collapseBtn.className = "btn btn-ghost";
        collapseBtn.textContent = "×";
        collapseBtn.title = "Hide this empty slot";
        collapseBtn.addEventListener("click", () => removeEmptySlot(index));
        row.appendChild(collapseBtn);
      }
    }

    vstSlots.appendChild(row);
  }

  vstDot.className =
    "status-dot" + (error ? " error" : alive ? " running" : "");

  if (error) {
    vstText.textContent = `vst host: ${error}`;
  } else if (!alive) {
    vstText.textContent = "vst host: stopped";
  } else {
    vstText.textContent = ready ? "vst host: running" : "vst host: starting…";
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

function onSlotPointerDown(event, from) {
  if (event.button !== 0) return;
  // Open / × must keep working, and a click on them must not start a drag.
  if (event.target.closest("button")) return;

  const row = event.currentTarget;
  slotDrag = {
    from,
    row,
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
    moveVst(drag.from, target);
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
  const target = row && vstSlots.contains(row) ? Number(row.dataset.slot) : null;
  if (target === drag.target) return;

  drag.target = target;
  vstSlots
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
  vstSlots
    .querySelectorAll(".is-drop-target")
    .forEach((node) => node.classList.remove("is-drop-target"));
}

function onSlotKeydown(event, index) {
  if (!event.altKey) return;
  const delta = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
  if (delta === 0) return;
  const target = index + delta;
  // Moving down past the last row grows the rack: the chain just gets longer.
  if (target < 0 || target >= MAX_SLOTS) return;
  event.preventDefault();
  moveVst(index, target);
}

async function moveVst(from, to) {
  try {
    await invoke("move_vst", { from, to });
    setStatus("", `Moved plugin from slot ${from + 1} to slot ${to + 1}`);
  } catch (err) {
    setStatus("error", `Move failed: ${err}`);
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
    setStatus("error", "Enter a plugin path");
    return;
  }
  // There is no slot picker any more: a typed path goes into the first free slot.
  const slot = firstFreeSlot();
  if (slot < 0) {
    setStatus("error", `All ${MAX_SLOTS} slots are in use — remove a plugin first`);
    return;
  }
  try {
    await invoke("load_vst", { slot, path });
    vstPath.value = "";
    await refreshVstStatus();
  } catch (err) {
    setStatus("error", `Load VST failed: ${err}`);
  }
}

async function removeVst(slot) {
  try {
    await invoke("remove_vst", { slot });
    await refreshVstStatus();
  } catch (err) {
    setStatus("error", `Remove VST failed: ${err}`);
  }
}

async function openVstEditor(slot) {
  try {
    await invoke("open_vst_editor", { slot });
  } catch (err) {
    setStatus("error", `Open editor failed: ${err}`);
  }
  // The window is created on the host's editor thread; give it a moment before
  // the status poll picks up the new state.
  setTimeout(refreshVstStatus, 120);
}

async function closeVstEditor(slot) {
  try {
    await invoke("close_vst_editor", { slot });
  } catch (err) {
    setStatus("error", `Close editor failed: ${err}`);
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
      setStatus("error", `All ${MAX_SLOTS} slots are in use — remove a plugin first`);
      return;
    }
    currentSlot = target;
  }

  let folder;
  try {
    folder = await invoke("pick_folder");
  } catch (err) {
    setStatus("error", `Folder picker failed: ${err}`);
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
    setStatus("error", `Scan failed: ${err}`);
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
  vstScanCurrent.textContent = "Looking for .dll files…";
  vstScanCurrent.title = "";
  vstScanCounts.textContent = "";
  vstScanPanel.classList.remove("is-done");
  loadScanListener();
}

function finishScanUi(folder, plugins) {
  scanning = false;
  vstScanFill.style.width = "100%";
  const count = plugins.length;
  vstScanCurrent.textContent =
    count === 0 ? "No VST2 plugins found" : `Found ${count} plugin${count === 1 ? "" : "s"}`;
  vstScanCurrent.title = "";
  vstScanHint.textContent = folder;
  vstScanHint.title = folder;
  vstScanCounts.textContent = scanState.total > 0 ? `${scanState.total} files checked` : "";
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
  vstScanCounts.textContent =
    `${scanned} / ${progress.total} files · ${scanState.found} plugin` +
    (scanState.found === 1 ? "" : "s");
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
      ? "Nothing matches that filter"
      : scanning
        ? "Searching for VST2 plugins…"
        : "No plugins scanned yet — use 'Browse folder…'";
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
    setStatus("error", `Load VST failed: ${err}`);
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
  const parts = [
    plugins === 0 ? "voice only" : `${plugins} plugin${plugins === 1 ? "" : "s"}`,
  ];
  if (preset.modified) {
    parts.push(
      new Date(preset.modified).toLocaleDateString(undefined, {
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
    presets.length === 0
      ? "no presets"
      : `${presets.length} preset${presets.length === 1 ? "" : "s"}`;

  if (presets.length === 0) {
    const empty = document.createElement("div");
    empty.className = "preset-empty";
    empty.textContent = "No presets yet — name the chain above and press Save.";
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
    load.title = `Load "${preset.name}"`;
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
    remove.title = "Delete this preset (removes its file too)";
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
    button.textContent = "Delete?";
    button.classList.add("is-confirming");
    button.title = "Click again to delete this preset from this PC";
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
  pendingPresetDelete.button.title = "Delete this preset (removes its file too)";
  pendingPresetDelete = null;
}

async function refreshPresets() {
  try {
    presets = await invoke("list_presets");
  } catch (err) {
    presets = [];
    setStatus("error", `Could not read the presets: ${err}`);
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
    setStatus("error", "Give the preset a name first");
    presetName.focus();
    return;
  }

  presetBusy = true;
  presetSaveBtn.disabled = true;
  presetSaveBtn.textContent = "Saving…";
  try {
    // The switches and sliders are the source of truth for the voice section:
    // the engine knows the values, but not whether an effect is enabled.
    const saved = await invoke("save_preset", {
      name,
      pitchEnabled: pitchEnabled.checked,
      pitchSemitones: Number(pitchSlider.value),
      denoiseEnabled: denoiseEnabled.checked,
      denoiseIntensity: Number(denoiseSlider.value) / 100,
    });
    activePreset = saved.name;
    presetName.value = saved.name;
    await refreshPresets();
    setStatus("", `Preset "${saved.name}" saved`);
  } catch (err) {
    setStatus("error", `Save preset failed: ${err}`);
  } finally {
    presetBusy = false;
    presetSaveBtn.disabled = false;
    presetSaveBtn.textContent = "Save";
  }
}

async function loadPreset(name) {
  if (presetBusy) return;
  presetBusy = true;
  setStatus("", `loading "${name}"…`);
  try {
    const result = await invoke("load_preset", { name });
    const preset = result.preset;

    // Rust already applied the voice settings; mirror them in the controls so
    // the switches match what is being heard.
    pitchEnabled.checked = Boolean(preset.pitch_enabled);
    pitchSlider.value = String(Math.round(preset.pitch_semitones));
    applyPitch();
    denoiseEnabled.checked = Boolean(preset.denoise_enabled);
    denoiseSlider.value = String(Math.round(preset.denoise_intensity * 100));
    applyDenoise();

    activePreset = preset.name;
    presetName.value = preset.name;
    renderPresets();
    await refreshVstStatus();

    const warnings = result.warnings ?? [];
    if (warnings.length === 0) {
      setStatus("", `Preset "${preset.name}" loaded`);
    } else {
      // The full list goes to the console, the bar gets the short version.
      console.warn(`Preset "${preset.name}" loaded with problems:`, warnings);
      setStatus(
        "error",
        warnings.length === 1
          ? warnings[0]
          : `${warnings.length} plugins of "${preset.name}" were not restored`,
      );
    }
  } catch (err) {
    setStatus("error", `Load preset failed: ${err}`);
  } finally {
    presetBusy = false;
  }
}

async function deletePreset(name) {
  try {
    await invoke("delete_preset", { name });
    if (activePreset === name) activePreset = "";
    await refreshPresets();
    setStatus("", `Preset "${name}" deleted`);
  } catch (err) {
    setStatus("error", `Delete preset failed: ${err}`);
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
      ? `${xruns}${dropped > 0 ? ` · ${dropped} drop` : ""}`
      : "—";
    xrunValue.classList.toggle("stat-bad", xruns + dropped > 0);

    sinksValue.textContent =
      audio.running && audio.sinks.length > 0
        ? audio.sinks.map((sink) => shortDeviceName(sink.name)).join(" + ")
        : "—";
    sinksValue.title =
      audio.running && audio.sinks.length > 0
        ? audio.sinks
            .map(
              (sink) =>
                `${sink.role}: ${sink.name} (xruns ${sink.xruns}, dropped ${sink.dropped}, resync ${sink.resyncs})`,
            )
            .join("\n")
        : "";
    const hasMonitorSink = audio.sinks.some((sink) => sink.role === "monitor");
    if (audio.running) {
      if (hasMonitorSink) {
        // While the pipeline runs the engine is the source of truth.
        monitorEnabled.checked = audio.monitor_enabled;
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
        ? `Cable level ${(20 * Math.log10(peak)).toFixed(0)} dBFS — the other app should see it`
        : "Nothing arriving on the cable"
      : "Not running";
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
// Escape closes the picker, like every other dialog.
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && !vstModal.classList.contains("hidden")) {
    vstModal.classList.add("hidden");
  }
});

async function init() {
  loadScanListener();
  loadTrayListeners();
  loadWindowAnimationListeners();
  // Restore "hear myself" before the devices are rendered: `refreshDevices`
  // pushes the value to the engine.
  const prefs = loadPrefs();
  monitorEnabled.checked = prefs.monitorOn !== false;
  await refreshDevices();
  await refreshVstStatus();
  await refreshPresets();
  refreshStats();
  applyPitch();
  applyDenoise();
  setStatus("", "stopped");
  setInterval(refreshVstStatus, 1500);
  setInterval(refreshStats, 1000);
}

init();
