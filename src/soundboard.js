// The sound panel's UI. Everything audio-related lives in Rust
// (`src-tauri/src/soundboard/`); this file only renders the library and asks for
// playback. Same conventions as `src/main.js`: no framework, one small function
// per job, IPC calls wrapped so a failure lands in the status line instead of the
// console.

const { invoke } = window.__TAURI__.core;

const cableSelect = document.querySelector("#cable-device");
const cableHint = document.querySelector("#cable-hint");
const monitorSelect = document.querySelector("#monitor-device");
const monitorGain = document.querySelector("#monitor-gain");
const applyBtn = document.querySelector("#apply-btn");
const browseBtn = document.querySelector("#browse-btn");
const folderPath = document.querySelector("#folder-path");
const scanBtn = document.querySelector("#scan-btn");
const search = document.querySelector("#search");
const grid = document.querySelector("#sound-grid");
const libraryCount = document.querySelector("#library-count");
const statusDot = document.querySelector("#status-dot");
const statusText = document.querySelector("#status-text");
const masterSlider = document.querySelector("#master");
const stopBtn = document.querySelector("#stop-btn");
const measureBtn = document.querySelector("#measure-btn");
const latencyValue = document.querySelector("#latency-value");
const latencyHint = document.querySelector("#latency-hint");
const streamValue = document.querySelector("#stream-value");
const periodValue = document.querySelector("#period-value");
const voicesValue = document.querySelector("#voices-value");
const tabDsp = document.querySelector("#tab-dsp");
const playBtn = document.querySelector("#play-btn");
const prevBtn = document.querySelector("#prev-btn");
const nextBtn = document.querySelector("#next-btn");
const seek = document.querySelector("#seek");
const playerName = document.querySelector("#player-name");
const playerTime = document.querySelector("#player-time");
const hotkeyModal = document.querySelector("#hotkey-modal");
const hotkeyTitle = document.querySelector("#hotkey-title");
const hotkeyCapture = document.querySelector("#hotkey-capture");
const hotkeyError = document.querySelector("#hotkey-error");
const hotkeySaveBtn = document.querySelector("#hotkey-save");
const hotkeyClearBtn = document.querySelector("#hotkey-clear");
const hotkeyCloseBtn = document.querySelector("#hotkey-close");
const micSelect = document.querySelector("#mic-device");
const micGain = document.querySelector("#mic-gain");
const passthroughEnabled = document.querySelector("#passthrough-enabled");
const passthroughValue = document.querySelector("#passthrough-value");
const micState = document.querySelector("#mic-state");
const micDot = document.querySelector("#mic-dot");
const micHint = document.querySelector("#mic-hint");

/// The panel's own explanation of the mode; restored whenever passthrough is off
/// or healthy, so a transient error does not stick around forever.
const MIC_HINT_IDLE =
  "Use either this or the DSP window for the microphone, not both - two voices in the cable arrive out of sync. While passthrough is on, stop the DSP pipeline so the other side hears one voice.";

/// The last scan. Ids are indices into this list - that is what `play` takes.
let sounds = [];
/// Coalesces slider drags into one IPC call.
let masterTimer = 0;
let micTimer = 0;
let monitorTimer = 0;
/// Last track the backend reported (id, playhead, length, playing).
let currentTrack = null;
/// True while the user drags the timeline, so polling does not fight the slider.
let seeking = false;
/// Tile currently marked as "the one playing", so the poll only touches it once.
let markedId = null;
/// Sound the hotkey popup is editing, and the combination being captured.
let hotkeyTarget = null;
let pendingHotkey = null;

function setStatus(kind, text) {
  statusDot.className = "status-dot" + (kind ? ` ${kind}` : "");
  statusText.textContent = text;
}

// Fill a device select, keeping the current choice when it is still there.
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

function updateCount() {
  libraryCount.textContent =
    sounds.length === 0
      ? "no sounds"
      : sounds.length === 1
        ? "1 sound"
        : `${sounds.length} sounds`;
}

/// The sounds the grid currently shows - also the order "next" walks through.
function visibleSounds() {
  const query = search.value.trim().toLowerCase();
  if (!query) return sounds;
  return sounds.filter(
    (sound) =>
      sound.name.toLowerCase().includes(query) ||
      sound.folder.toLowerCase().includes(query),
  );
}

/// Draws the tiles. Filtering is client-side: the list is already in memory, and
/// a round trip per keystroke would be pointless.
function renderGrid() {
  const visible = visibleSounds();

  grid.innerHTML = "";
  if (visible.length === 0) {
    const empty = document.createElement("p");
    empty.className = "sound-empty";
    empty.textContent =
      sounds.length === 0
        ? "Add sounds with Browse… - or add a whole folder at once."
        : "Nothing matches that filter.";
    grid.appendChild(empty);
    return;
  }

  const fragment = document.createDocumentFragment();
  for (const sound of visible) {
    // The tile and its "remove" button are siblings: a button inside a button is
    // invalid HTML and would swallow the click.
    const cell = document.createElement("div");
    cell.className = "sound-cell";

    const tile = document.createElement("button");
    tile.type = "button";
    tile.className = "sound-tile";
    tile.dataset.id = String(sound.id);
    tile.title = sound.path;

    const name = document.createElement("span");
    name.className = "sound-tile-name";
    name.textContent = sound.name;
    tile.appendChild(name);

    if (sound.folder) {
      const folder = document.createElement("span");
      folder.className = "sound-tile-folder";
      folder.textContent = sound.folder;
      tile.appendChild(folder);
    }
    if (sound.hotkey) {
      // Bottom of the tile, in grey: the combination this sound answers to.
      const badge = document.createElement("span");
      badge.className = "sound-tile-hotkey";
      badge.textContent = sound.hotkey;
      tile.appendChild(badge);
    }
    cell.appendChild(tile);

    const actions = document.createElement("div");
    actions.className = "sound-actions";

    const gear = document.createElement("button");
    gear.type = "button";
    gear.className = "sound-gear";
    gear.dataset.id = String(sound.id);
    gear.title = "Set a hotkey";
    gear.textContent = "⚙";
    actions.appendChild(gear);

    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "sound-remove";
    remove.dataset.id = String(sound.id);
    remove.title = "Remove from the library";
    remove.textContent = "×";
    actions.appendChild(remove);

    cell.appendChild(actions);

    fragment.appendChild(cell);
  }
  grid.appendChild(fragment);
  // The tiles are new elements: let the next status poll re-mark the current one.
  markedId = null;
}

async function loadEntries() {
  applyEntries(await invoke("soundboard_entries"));
}

/// Replaces the grid with a list the backend just returned (add/scan/remove all
/// answer with the whole list, so the UI never guesses).
function applyEntries(entries) {
  sounds = entries;
  updateCount();
  renderGrid();
}

/// Applies a `LibraryUpdate`: the whole list plus whatever the system refused to
/// register (a hotkey another application already owns).
function applyUpdate(update) {
  applyEntries(update.sounds ?? []);
  if (update.errors && update.errors.length > 0) {
    setStatus("error", update.errors.join("; "));
  } else {
    setStatus("running", "ready");
  }
}

async function addFolder() {
  let folder = folderPath.value.trim();
  if (!folder) {
    // Nothing typed: offer the native folder picker instead of doing nothing.
    folder = (await invoke("pick_folder").catch(() => null)) || "";
    if (!folder) return;
    folderPath.value = folder;
  }
  setStatus("", "adding the folder…");
  try {
    applyUpdate(await invoke("scan_folder", { folder }));
  } catch (err) {
    setStatus("error", `${err}`);
  }
}

async function loadDevices() {
  try {
    const [list, routing] = await Promise.all([
      invoke("list_devices"),
      invoke("routing_now"),
    ]);

    // Only virtual cables make sense as "send it to another application"; the
    // same rule `src/main.js` uses for the DSP window's Virtual output.
    const cables = list.outputs.filter((device) => device.is_virtual);
    renderSelect(cableSelect, cables, "— none —");
    if (routing.cable && cables.some((device) => device.name === routing.cable)) {
      cableSelect.value = routing.cable;
    } else if (cables.length > 0) {
      cableSelect.value = cables[0].name;
    }
    cableHint.textContent =
      cables.length === 0
        ? "No virtual cable found - install VB-CABLE (or VoiceMeeter) to send sounds to Discord/OBS."
        : "Taken from the DSP window; picking another one applies at once.";
    cableHint.classList.toggle("warn", cables.length === 0);

    // The monitor is opt-in: hearing your own memes is not what most people want
    // from a sound panel, so it starts at "none".
    const monitors = list.outputs.filter((device) => !device.is_virtual);
    renderSelect(monitorSelect, monitors, "— none —");

    // Passthrough microphone: every input, plus "system default".
    renderSelect(micSelect, list.inputs, "— system default —");
    if (routing.input && list.inputs.some((device) => device.name === routing.input)) {
      micSelect.value = routing.input;
    }
  } catch (err) {
    setStatus("error", `Devices: ${err}`);
  }
}


/// Picks `name` in a device select, when that device is still listed.
function selectDevice(select, name) {
  if (!name) return;
  if ([...select.options].some((option) => option.value === name)) {
    select.value = name;
  }
}

// --- Status ------------------------------------------------------------------
//
// The playing counter and the stream numbers change on their own, so they are
// polled: 400 ms is slow enough to stay invisible and fast enough that the
// "playing" number does not look broken.
let statusInFlight = false;

async function refreshStatus() {
  if (statusInFlight) return;
  statusInFlight = true;
  try {
    const status = await invoke("soundboard_status");
    setStatus(
      status.running ? "running" : "error",
      status.running ? "streaming" : status.error || "stream closed",
    );
    streamValue.textContent = status.device
      ? `${(status.device.sample_rate / 1000).toFixed(1)} kHz · ${status.device.channels} ch`
      : "—";
    periodValue.textContent =
      status.device && status.device.period_ms > 0
        ? `${status.device.period_ms.toFixed(1)} ms`
        : "unknown";
    voicesValue.textContent = String(status.voices);
    if (status.latency_ms != null) {
      latencyValue.textContent = `${status.latency_ms.toFixed(1)} ms`;
    }
    // The headphone slider does nothing until a monitor device is actually open.
    monitorGain.disabled = !status.monitor_device;
    renderMic(status);
    renderPlayer(status);
  } catch (err) {
    setStatus("error", `${err}`);
  } finally {
    statusInFlight = false;
  }
}

// --- Mini-player -------------------------------------------------------------
//
// One track at a time: a tile click makes that sound the current track, and the
// transport in the title bar owns it from then on (pause, seek, next). The
// playhead comes from the audio callback through `soundboard_status`, so what the
// slider shows is what the cable is really playing.

/// Mirrors the transport into the title bar and marks the playing tile.
function renderPlayer(status) {
  currentTrack = status.track ?? null;
  const track = currentTrack;
  playBtn.textContent = track && track.playing ? "⏸" : "▶";
  playBtn.title = track && track.playing ? "Pause" : "Play";
  seek.disabled = !track;

  if (!track) {
    playerName.textContent = "nothing selected";
    playerTime.textContent = "0:00";
    seek.value = "0";
    markCurrent(null);
    return;
  }

  const entry = sounds.find((sound) => sound.id === track.id);
  playerName.textContent = entry ? entry.name : `#${track.id}`;
  if (!seeking) {
    playerTime.textContent = `${formatTime(track.position_ms)} / ${formatTime(track.duration_ms)}`;
    const ratio = track.duration_ms > 0 ? track.position_ms / track.duration_ms : 0;
    seek.value = String(Math.round(ratio * 1000));
  }
  markCurrent(track.id);
}

function markCurrent(id) {
  if (markedId === id) return;
  markedId = id;
  for (const tile of grid.querySelectorAll(".sound-tile.is-playing")) {
    tile.classList.remove("is-playing");
  }
  if (id == null) return;
  const tile = grid.querySelector(`.sound-tile[data-id="${id}"]`);
  if (tile) tile.classList.add("is-playing");
}

function formatTime(ms) {
  const total = Math.max(0, Math.round(ms / 1000));
  return `${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`;
}

async function startTrack(id) {
  try {
    await invoke("play_track", { id });
  } catch (err) {
    setStatus("error", `${err}`);
  }
  await refreshStatus();
}

/// Previous / next in the visible order, wrapping around.
async function stepTrack(delta) {
  const list = visibleSounds();
  if (list.length === 0) return;
  const index = list.findIndex((sound) => sound.id === currentTrack?.id);
  const next =
    index < 0
      ? delta > 0
        ? 0
        : list.length - 1
      : (index + delta + list.length) % list.length;
  await startTrack(list[next].id);
}

// --- Hotkey popup ------------------------------------------------------------
//
// The backend owns the rules (which keys are allowed, what is already taken), so
// this side only turns a key press into a name and shows what comes back.

/// `KeyboardEvent.code` -> the name the Rust parser knows. Layout-independent on
/// purpose: pressing the physical Q key binds `Q`, whatever the layout prints.
const CODE_NAMES = {
  Space: "Space",
  Tab: "Tab",
  Backspace: "Backspace",
  Insert: "Insert",
  Delete: "Delete",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
  ArrowLeft: "Left",
  ArrowUp: "Up",
  ArrowRight: "Right",
  ArrowDown: "Down",
  Minus: "-",
  Equal: "=",
  BracketLeft: "[",
  BracketRight: "]",
  Backslash: "\\",
  Semicolon: ";",
  Quote: "'",
  Comma: ",",
  Period: ".",
  Slash: "/",
  Backquote: "`",
  NumpadAdd: "NumpadAdd",
  NumpadSubtract: "NumpadSub",
  NumpadMultiply: "NumpadMul",
  NumpadDivide: "NumpadDiv",
  NumpadDecimal: "NumpadDecimal",
};

function keyNameFromCode(code) {
  if (!code) return null;
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^Numpad[0-9]$/.test(code)) return code;
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  return CODE_NAMES[code] ?? null;
}

function hotkeyOpen() {
  return !hotkeyModal.classList.contains("hidden");
}

function showHotkeyError(text) {
  hotkeyError.textContent = text;
}

function openHotkey(id) {
  hotkeyTarget = id;
  const entry = sounds.find((sound) => sound.id === id);
  hotkeyTitle.textContent = `Hotkey for ${entry ? entry.name : `#${id}`}`;
  pendingHotkey = entry?.hotkey ?? null;
  hotkeyCapture.textContent = pendingHotkey ?? "press a key…";
  hotkeyCapture.classList.toggle("is-set", Boolean(pendingHotkey));
  showHotkeyError("");
  hotkeyModal.classList.remove("hidden");
  hotkeyCapture.focus();
}

function closeHotkey() {
  hotkeyTarget = null;
  pendingHotkey = null;
  hotkeyModal.classList.add("hidden");
}

async function saveHotkey() {
  if (hotkeyTarget == null || !pendingHotkey) {
    closeHotkey();
    return;
  }
  try {
    applyUpdate(await invoke("set_hotkey", { id: hotkeyTarget, hotkey: pendingHotkey }));
    closeHotkey();
  } catch (err) {
    showHotkeyError(`${err}`);
  }
}

async function clearHotkey() {
  if (hotkeyTarget == null) {
    closeHotkey();
    return;
  }
  try {
    applyUpdate(await invoke("set_hotkey", { id: hotkeyTarget, hotkey: null }));
    closeHotkey();
  } catch (err) {
    showHotkeyError(`${err}`);
  }
}

hotkeyCapture.addEventListener("keydown", (event) => {
  event.preventDefault();
  event.stopPropagation();

  if (event.code === "Escape") {
    closeHotkey();
    return;
  }
  // Enter with no modifiers saves; with modifiers it is the Enter key itself (which
  // the backend refuses bare anyway).
  if (event.code === "Enter" && !event.ctrlKey && !event.altKey && !event.shiftKey) {
    saveHotkey();
    return;
  }

  const modifiers = [];
  if (event.ctrlKey) modifiers.push("Ctrl");
  if (event.altKey) modifiers.push("Alt");
  if (event.shiftKey) modifiers.push("Shift");
  if (event.metaKey) modifiers.push("Win");

  // A modifier on its own only updates the preview - it is not a combination yet.
  if (/^(Control|Alt|Shift|Meta)/.test(event.code)) {
    hotkeyCapture.textContent = modifiers.length ? `${modifiers.join("+")}+…` : "press a key…";
    return;
  }

  const name = keyNameFromCode(event.code);
  if (!name) {
    showHotkeyError(`that key cannot be used here (${event.code})`);
    return;
  }
  showHotkeyError("");
  pendingHotkey = [...modifiers, name].join("+");
  hotkeyCapture.textContent = pendingHotkey;
  hotkeyCapture.classList.add("is-set");
});

hotkeyCapture.addEventListener("click", () => hotkeyCapture.focus());
hotkeySaveBtn.addEventListener("click", saveHotkey);
hotkeyClearBtn.addEventListener("click", clearHotkey);
hotkeyCloseBtn.addEventListener("click", closeHotkey);
hotkeyModal.addEventListener("click", (event) => {
  // Clicking the dim background closes the popup, like the plugin picker.
  if (event.target === hotkeyModal) closeHotkey();
});

// --- Actions -----------------------------------------------------------------

// A click makes the sound the current track: it plays from the top and the
// mini-player takes it over.
grid.addEventListener("click", async (event) => {
  const gear = event.target.closest(".sound-gear");
  if (gear) {
    event.stopPropagation();
    openHotkey(Number(gear.dataset.id));
    return;
  }
  const remove = event.target.closest(".sound-remove");
  if (remove) {
    event.stopPropagation();
    try {
      applyUpdate(await invoke("remove_sound", { id: Number(remove.dataset.id) }));
    } catch (err) {
      setStatus("error", `${err}`);
    }
    return;
  }
  const tile = event.target.closest(".sound-tile");
  if (!tile) return;
  await startTrack(Number(tile.dataset.id));
});

playBtn.addEventListener("click", async () => {
  try {
    await invoke("toggle_track");
  } catch (err) {
    setStatus("error", `${err}`);
  }
  await refreshStatus();
});

prevBtn.addEventListener("click", () => stepTrack(-1));
nextBtn.addEventListener("click", () => stepTrack(1));

// Dragging the timeline: the label follows the finger, the seek is sent once the
// drag ends (and polling keeps its hands off the slider meanwhile).
seek.addEventListener("pointerdown", () => {
  seeking = true;
});
window.addEventListener("pointerup", () => {
  seeking = false;
});
seek.addEventListener("input", () => {
  const track = currentTrack;
  if (!track || track.duration_ms <= 0) return;
  const position = (Number(seek.value) / 1000) * track.duration_ms;
  playerTime.textContent = `${formatTime(position)} / ${formatTime(track.duration_ms)}`;
});
seek.addEventListener("change", async () => {
  const track = currentTrack;
  seeking = false;
  if (!track || track.duration_ms <= 0) return;
  const position = (Number(seek.value) / 1000) * track.duration_ms;
  try {
    await invoke("seek_track", { positionMs: position });
  } catch (err) {
    setStatus("error", `${err}`);
  }
  await refreshStatus();
});

// Browse is the main way in: pick the files you actually want - they are added to
// the list and remembered (Soundpad works the same way).
browseBtn.addEventListener("click", async () => {
  try {
    const paths = await invoke("pick_sounds");
    if (paths.length === 0) return; // cancelled: the library stays as it is
    applyUpdate(await invoke("add_sounds", { paths }));
  } catch (err) {
    setStatus("error", `${err}`);
  }
});

// The folder route: everything inside it is added (and the path is remembered).
scanBtn.addEventListener("click", addFolder);

folderPath.addEventListener("keydown", (event) => {
  if (event.key === "Enter") addFolder();
});

search.addEventListener("input", renderGrid);

stopBtn.addEventListener("click", () => {
  invoke("stop_all").catch(() => {});
});

// Escape is the panic button people expect: silence everything. It closes the
// hotkey popup first - stopping the track is the second meaning.
document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape" || hotkeyOpen()) return;
  invoke("stop_all").catch(() => {});
});

// Space is the transport key people expect - but not while typing in the filter or
// capturing a hotkey.
document.addEventListener("keydown", (event) => {
  if (event.code !== "Space" || event.target.closest("input, select, textarea")) return;
  if (hotkeyOpen()) return;
  event.preventDefault();
  playBtn.click();
});

// The slider is 0..150 % so a quiet meme can be pushed up; the player clamps at
// 2.0. One IPC call per drag, not per pixel.
masterSlider.addEventListener("input", () => {
  clearTimeout(masterTimer);
  masterTimer = setTimeout(() => {
    invoke("set_master", { value: Number(masterSlider.value) / 100 }).catch(() => {});
  }, 120);
});

// Headphone level: separate from the cable's, so a sound can be loud for the
// others and quiet in the user's ears.
monitorGain.addEventListener("input", () => {
  clearTimeout(monitorTimer);
  monitorTimer = setTimeout(() => {
    invoke("set_monitor_gain", { value: Number(monitorGain.value) / 100 }).catch(() => {});
  }, 120);
});

// --- Microphone passthrough --------------------------------------------------
//
// Turning it on re-opens the streams: the microphone ring only exists when the
// microphone does, which keeps the audio callback free of locks. The checkbox
// therefore waits for the answer instead of flipping optimistically.

/// Mirrors the passthrough state: off, live (with the stream numbers), or an error.
function renderMic(status) {
  passthroughEnabled.checked = status.passthrough;
  passthroughValue.textContent = status.passthrough ? "on" : "off";
  passthroughValue.classList.toggle("off", !status.passthrough);

  if (status.mic_error) {
    micDot.className = "status-dot error";
    micState.textContent = "error";
    micHint.textContent = status.mic_error;
    micHint.classList.add("warn");
    return;
  }
  if (status.passthrough && status.mic_info) {
    micDot.className = "status-dot running";
    micState.textContent = "live";
    micHint.textContent =
      `${(status.mic_info.sample_rate / 1000).toFixed(1)} kHz · ` +
      `${status.mic_info.channels} ch · xruns ${status.mic_xruns}, slips ${status.mic_slips}`;
    micHint.classList.remove("warn");
    return;
  }
  micDot.className = "status-dot";
  micState.textContent = "off";
  micHint.textContent = MIC_HINT_IDLE;
  micHint.classList.remove("warn");
}

async function applyPassthrough(enabled) {
  setStatus("", enabled ? "opening the microphone…" : "closing the microphone…");
  try {
    await invoke("set_passthrough", { enabled });
  } catch (err) {
    // The switch has to tell the truth even when the open failed.
    passthroughEnabled.checked = !enabled;
    setStatus("error", `Microphone: ${err}`);
  }
  await refreshStatus();
}

passthroughEnabled.addEventListener("change", () =>
  applyPassthrough(passthroughEnabled.checked),
);

micSelect.addEventListener("change", async () => {
  try {
    await invoke("set_mic", { device: micSelect.value });
  } catch (err) {
    setStatus("error", `Microphone: ${err}`);
  }
  await refreshStatus();
});

micGain.addEventListener("input", () => {
  clearTimeout(micTimer);
  micTimer = setTimeout(() => {
    invoke("set_mic_gain", { value: Number(micGain.value) / 100 }).catch(() => {});
  }, 120);
});

/// Re-opens the streams on whatever the selects say. Called on every device
/// change: a select that shows something the backend is not playing is exactly the
/// confusion this panel had, so the two can never disagree.
async function applyDevices() {
  setStatus("", "opening devices…");
  try {
    await invoke("set_devices", {
      cable: cableSelect.value,
      monitor: monitorSelect.value,
    });
  } catch (err) {
    setStatus("error", `${err}`);
  }
  await refreshStatus();
}

applyBtn.addEventListener("click", applyDevices);
cableSelect.addEventListener("change", applyDevices);
monitorSelect.addEventListener("change", applyDevices);

measureBtn.addEventListener("click", async () => {
  measureBtn.disabled = true;
  setStatus("", "measuring…");
  try {
    const measured = await invoke("measure_latency");
    if (measured == null) {
      latencyValue.textContent = "no signal";
      latencyHint.textContent =
        "The click never came back. Check that VB-CABLE is installed, that the cable's recording side is not muted, and that nothing else holds the cable exclusively.";
    } else {
      latencyValue.textContent = `${measured.toFixed(1)} ms`;
      latencyHint.textContent =
        "Median of 7 clicks, measured through the cable itself (write -> recording side). VB-CABLE buffers around 100 ms on its own, so the number says more about the cable than about the panel.";
    }
    setStatus("running", "ready");
  } catch (err) {
    latencyValue.textContent = "—";
    setStatus("error", `${err}`);
  } finally {
    measureBtn.disabled = false;
  }
});

// The "DSP" tab: the other window is a different process, so this is an event,
// not a window switch.
tabDsp.addEventListener("click", async () => {
  try {
    await invoke("open_dsp");
  } catch (err) {
    setStatus("error", `${err}`);
  }
});

// --- Window show/hide animation ---------------------------------------------
//
// `window_fade.rs` hides the panel only after telling the page to fade itself out,
// and tells it again once the window is back - the same two events and the same
// CSS class the DSP window uses (`styles.css` animates `body`, the window
// background sits on `html` so there is no white flash). Closing or minimizing the
// panel therefore looks exactly like closing the DSP window.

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

async function init() {
  loadWindowAnimationListeners();
  await loadDevices();

  const status = await invoke("soundboard_status").catch(() => null);
  if (status) {
    masterSlider.value = String(Math.round((status.master ?? 0.5) * 100));
    monitorGain.value = String(Math.round((status.monitor_gain ?? 0.5) * 100));
    micGain.value = String(Math.round((status.mic_gain ?? 1) * 100));
    if (status.folder) folderPath.value = status.folder;
    if (status.latency_ms != null) {
      latencyValue.textContent = `${status.latency_ms.toFixed(1)} ms`;
    }
    // The backend is the source of truth for the devices: the monitor (and the
    // passthrough microphone) are remembered in `soundboard.json` and opened at
    // startup, so a select that reads "none" while the headphones are playing
    // would simply be lying. Devices that are gone keep the select at "none".
    selectDevice(cableSelect, status.cable);
    selectDevice(monitorSelect, status.monitor);
    selectDevice(micSelect, status.mic);
  }

  await loadEntries().catch((err) => setStatus("error", `${err}`));

  setInterval(refreshStatus, 400);
  refreshStatus();
}

init();
