// The sound panel's UI. Everything audio-related lives in Rust
// (`src-tauri/src/soundboard/`); this file only renders the library and asks for
// playback. Same conventions as `src/main.js`: no framework, one small function
// per job, IPC calls wrapped so a failure lands in the status line instead of the
// console.

const { invoke } = window.__TAURI__.core;

// Shared with the DSP window: the gear popup (appearance + these extra bindings +
// About) and the "key press -> combination" rules both live in single modules, so
// the two windows cannot disagree about either.
import { initAppSettings } from "./settings.js";
import { comboFromEvent, isModifierCode, modifierPreview, reservedReason } from "./hotkey-input.js";
// Every line of text this panel draws comes from here (`src/i18n.js`).
import { t, tn } from "./i18n.js";
// Every range input paints its filled part (see `sliders.js`).
import { paintSlider, paintSliders } from "./sliders.js";
// The window's own title bar (`decorations: false`): buttons, drag, Snap Layouts.
import { initTitlebar } from "./titlebar.js";

const cableSelect = document.querySelector("#cable-device");
const cableHint = document.querySelector("#cable-hint");
const monitorSelect = document.querySelector("#monitor-device");
const monitorDefaultHint = document.querySelector("#monitor-default-hint");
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
const hotkeyReserved = document.querySelector("#hotkey-reserved");
const hotkeySaveBtn = document.querySelector("#hotkey-save");
const hotkeyClearBtn = document.querySelector("#hotkey-clear");
const hotkeyCloseBtn = document.querySelector("#hotkey-close");
const micSelect = document.querySelector("#mic-device");
const micChannelsField = document.querySelector("#mic-channels-field");
const micChannels = document.querySelector("#mic-channels");
const micGain = document.querySelector("#mic-gain");
const micBoost = document.querySelector("#mic-boost");
const passthroughEnabled = document.querySelector("#passthrough-enabled");
const passthroughValue = document.querySelector("#passthrough-value");
const micState = document.querySelector("#mic-state");
const micDot = document.querySelector("#mic-dot");
const micHint = document.querySelector("#mic-hint");

/// The last scan. Ids are indices into this list - that is what `play` takes.
let sounds = [];
/// Inputs from the last enumeration. The microphone picker has a "system default"
/// entry that has no numbers of its own, so the channel picker resolves the device
/// the panel would really open through this list.
let inputDevices = [];
/// Coalesces slider drags into one IPC call.
let masterTimer = 0;
let micTimer = 0;
let micBoostTimer = 0;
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
/// Channel mapping that was just sent to the backend. While the capture re-opens,
/// the status poll must not pull the picker back to the value it still reports.
let micChannelsPending = null;

// The transport line, kept as a key rather than as text (see `paintStatus`).
let statusKind = "";
let statusKey = "common.starting";
let statusParams = {};
/// Set once `init()` has drawn the panel: only then does a language change have
/// anything of its own to repaint (see `relocalize`).
let pageReady = false;

function setStatus(kind, key, params) {
  statusKind = kind;
  statusKey = key;
  statusParams = params ?? {};
  paintStatus();
}

/// See `src/i18n.js`: a key that does not exist comes back as itself, which is how a
/// message the backend wrote reaches the line unchanged.
function paintStatus() {
  statusDot.className = "status-dot" + (statusKind ? ` ${statusKind}` : "");
  statusText.textContent = t(statusKey, statusParams);
  statusText.removeAttribute("data-i18n");
}

// Everything the engine knows about one endpoint, as the tooltip of its entry. The
// picker shows the name and the channel count; the rest is one hover away, which
// keeps the list readable while still answering "what is this thing".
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
    // The channel count is what explains the mono/stereo picker under the list, so
    // it goes into the label itself.
    option.textContent =
      device.name +
      (device.is_default ? t("device.defaultSuffix") : "") +
      (device.is_virtual ? t("device.virtualSuffix") : "") +
      (device.channels > 0 ? t("device.channelsSuffix", { channels: device.channels }) : "");
    option.title = deviceDetails(device);
    // "This is the device Windows plays everything on" - the monitor warning needs
    // it, and it survives a re-render of the list.
    option.dataset.default = device.is_default ? "1" : "0";
    select.appendChild(option);
  }
  if ([...select.options].some((option) => option.value === previous)) {
    select.value = previous;
  }
}

function updateCount() {
  libraryCount.textContent =
    sounds.length === 0 ? t("sound.countNone") : tn("sound.count", sounds.length);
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
    empty.textContent = sounds.length === 0 ? t("sound.empty") : t("sound.noMatch");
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
    gear.title = t("sound.setHotkey");
    gear.textContent = "⚙";
    actions.appendChild(gear);

    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "sound-remove";
    remove.dataset.id = String(sound.id);
    remove.title = t("sound.remove");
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
    setStatus("running", "panel.ready");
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
  setStatus("", "panel.addingFolder");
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
    // Remembered for `relocalize`: a language change repaints the pickers from this
    // list instead of enumerating the hardware again.
    lastDevices = { outputs: list.outputs, inputs: list.inputs };

    // Only virtual cables make sense as "send it to another application"; the
    // same rule `src/main.js` uses for the DSP window's Virtual output. "Automatic"
    // is a real choice: the panel then picks the machine's first cable itself, which
    // is why it plays without the DSP window being configured.
    const cables = list.outputs.filter((device) => device.is_virtual);
    renderSelect(cableSelect, cables, t("panel.cableAuto"));
    if (routing.cable && cables.some((device) => device.name === routing.cable)) {
      cableSelect.value = routing.cable;
    } else if (cables.length > 0) {
      cableSelect.value = cables[0].name;
    }
    updateCableHint(cables.length);

    // The monitor is opt-in: hearing your own memes is not what most people want
    // from a sound panel, so it starts at "none".
    const monitors = list.outputs.filter((device) => !device.is_virtual);
    renderSelect(monitorSelect, monitors, t("common.none"));

    // Passthrough microphone: every input, plus "system default".
    inputDevices = list.inputs;
    renderSelect(micSelect, list.inputs, t("common.systemDefault"));
    if (routing.input && list.inputs.some((device) => device.name === routing.input)) {
      micSelect.value = routing.input;
    }
    // The channel picker depends on the microphone that is selected now.
    syncMicChannels();
    // ...and the monitor hint on the device it ended up on.
    syncMonitorDefaultWarning();
  } catch (err) {
    setStatus("error", "panel.devicesFailed", { error: err });
  }
}

/// The devices the last enumeration returned, so [`relocalize`] can repaint the
/// pickers - their labels carry translated suffixes - without asking the engine
/// again. `renderSelect` puts back the value each one had.
let lastDevices = null;
/// How many virtual cables were found: the hint under the picker reads it.
let lastCableCount = 0;

function updateCableHint(cables) {
  lastCableCount = cables;
  cableHint.textContent = cables === 0 ? t("panel.cableMissing") : t("panel.cableHint");
  cableHint.classList.toggle("warn", cables === 0);
}

/// The monitor plays on the default playback device, and that is exactly the
/// endpoint a Discord screen share records - so the hint under the picker says what
/// the viewers would hear. The panel has no on/off switch: a selected device *is*
/// playing.
function syncMonitorDefaultWarning() {
  const option = monitorSelect.selectedOptions[0];
  monitorDefaultHint.hidden = !(Boolean(monitorSelect.value) && option?.dataset.default === "1");
}

/// Repaints the four device pickers from the list already in memory.
function relabelDevices() {
  if (!lastDevices) return;
  const cables = lastDevices.outputs.filter((device) => device.is_virtual);
  const monitors = lastDevices.outputs.filter((device) => !device.is_virtual);
  renderSelect(cableSelect, cables, t("panel.cableAuto"));
  renderSelect(monitorSelect, monitors, t("common.none"));
  renderSelect(micSelect, lastDevices.inputs, t("common.systemDefault"));
  updateCableHint(lastCableCount);
  // `renderSelect` kept the selection; the hint has to follow it (and its text is
  // repainted by `initI18n` on its own).
  syncMonitorDefaultWarning();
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

/// Polls the engine and repaints the status line, the stream numbers, the
/// microphone card and the mini-player. Returns what it read, so a caller that
/// just changed a device can put the pickers back in step with the backend
/// (`undefined` when another poll was already in flight).
async function refreshStatus() {
  if (statusInFlight) return undefined;
  statusInFlight = true;
  try {
    // The moment the status is asked for: the playhead it carries is read between
    // this and the answer, and `renderPlayer` extrapolates from it from then on.
    const askedAt = performance.now();
    const status = await invoke("soundboard_status");
    setStatus(
      status.running ? "running" : "error",
      status.running ? "panel.streaming" : status.error || "panel.streamClosed",
    );
    streamValue.textContent = status.device
      ? t("panel.streamInfo", {
          rate: (status.device.sample_rate / 1000).toFixed(1),
          channels: status.device.channels,
        })
      : "—";
    periodValue.textContent =
      status.device && status.device.period_ms > 0
        ? `${status.device.period_ms.toFixed(1)} ms`
        : t("panel.periodUnknown");
    voicesValue.textContent = String(status.voices);
    if (status.latency_ms != null) {
      latencyValue.textContent = `${status.latency_ms.toFixed(1)} ms`;
    }
    // The headphone slider does nothing until a monitor device is actually open.
    monitorGain.disabled = !status.monitor_device;
    renderMic(status);
    renderPlayer(status, askedAt);
    return status;
  } catch (err) {
    setStatus("error", `${err}`);
    return undefined;
  } finally {
    statusInFlight = false;
  }
}

// --- Mini-player -------------------------------------------------------------
//
// One track at a time: a tile click makes that sound the current track, and the
// transport in the title bar owns it from then on (pause, seek, next). The playhead
// comes from the audio callback through `soundboard_status` - that is the truth - but
// the status is polled every 400 ms, so the timeline is *drawn* on every animation
// frame instead: it starts from the reported position and advances with the wall
// clock until the next report arrives. Without that the slider only moved twice a
// second, in visible steps.

/// The last position the engine reported, when that report was *asked for*
/// (`performance.now()`, the clock the animation frames use), and whether time may
/// advance on its own. `null` until a track is loaded.
let trackAnchor = null;
/// The animation frame driving the transport; 0 while it is idle.
let transportFrame = 0;
/// What the slider and the clock show right now, in ms.
let shownPosition = 0;
/// Last value written into the slider (0..1000): a frame only repaints on change.
let shownTick = -1;

/// Where the playhead is *now*: the reported position plus the time since it was
/// reported (nothing while the track is paused).
function playheadNow(now) {
  const anchor = trackAnchor;
  if (!anchor) return 0;
  const elapsed = anchor.playing ? Math.max(0, now - anchor.receivedAt) : 0;
  return Math.min(anchor.position + elapsed, anchor.duration);
}

/// Paints the slider and the clock from `shownPosition`.
function paintTransport() {
  const duration = trackAnchor?.duration ?? 0;
  if (duration <= 0) return;
  const tick = Math.round((shownPosition / duration) * 1000);
  if (tick !== shownTick) {
    shownTick = tick;
    seek.value = String(tick);
    // The filled part is a custom property, and a programmatic `value =` fires no
    // `input` event for `sliders.js`.
    paintSlider(seek);
  }
  const label = `${formatTime(shownPosition)} / ${formatTime(duration)}`;
  if (playerTime.textContent !== label) playerTime.textContent = label;
}

/// One animation frame of the transport.
function stepTransport(now) {
  transportFrame = 0;
  const anchor = trackAnchor;
  if (!anchor || !anchor.playing) return;
  // While the user drags the timeline, the thumb is the truth.
  if (!seeking) {
    shownPosition = playheadNow(now);
    paintTransport();
  }
  transportFrame = requestAnimationFrame(stepTransport);
}

function startTransportLoop() {
  if (!transportFrame) transportFrame = requestAnimationFrame(stepTransport);
}

function stopTransportLoop() {
  if (transportFrame) cancelAnimationFrame(transportFrame);
  transportFrame = 0;
}

/// Mirrors the transport into the title bar and marks the playing tile.
///
/// `askedAt` is the moment `soundboard_status` was requested: the position it carries
/// was read somewhere between then and now, so anchoring the extrapolation there keeps
/// the playhead from stepping back a few milliseconds on every poll.
function renderPlayer(status, askedAt) {
  currentTrack = status.track ?? null;
  const track = currentTrack;
  const playing = Boolean(track && track.playing);
  playBtn.textContent = playing ? "⏸" : "▶";
  playBtn.title = playing ? t("sound.pause") : t("sound.play");
  seek.disabled = !track;

  if (!track) {
    trackAnchor = null;
    stopTransportLoop();
    playerName.textContent = t("sound.nothingSelected");
    playerTime.textContent = "0:00";
    if (shownTick !== -1) {
      shownTick = -1;
      seek.value = "0";
      paintSlider(seek);
    }
    markCurrent(null);
    return;
  }

  const entry = sounds.find((sound) => sound.id === track.id);
  playerName.textContent = entry ? entry.name : `#${track.id}`;
  markCurrent(track.id);

  const duration = Math.max(0, track.duration_ms);
  trackAnchor = {
    position: Math.min(Math.max(0, track.position_ms), duration),
    receivedAt: Number.isFinite(askedAt) ? askedAt : performance.now(),
    playing,
    duration,
  };
  // A drag owns the slider until it ends (see the `change` handler).
  if (seeking) return;

  shownPosition = playheadNow(performance.now());
  paintTransport();
  if (playing) startTransportLoop();
  else stopTransportLoop();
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

/// `KeyboardEvent.code` -> the name the Rust parser knows. Lives in
/// `hotkey-input.js` because the settings popup captures keys with the same rules.

// `Win+Z` is registered by Windows for Snap Layouts, so the capture box never sees
// the press at all (and the panel cannot take it either - `RegisterHotKey` is refused
// with "already registered"). Saying it up front is the only honest option: without
// the note, pressing Win+Z looks like a broken box.
/// Paints that note; `reservedReason` hands back an i18n key (see `hotkey-input.js`).
function relabelReserved() {
  hotkeyReserved.textContent = t(reservedReason("Win+Z") ?? "");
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
  hotkeyTitle.textContent = t("hotkey.titleFor", { name: entry ? entry.name : `#${id}` });
  pendingHotkey = entry?.hotkey ?? null;
  hotkeyCapture.textContent = pendingHotkey ?? t("common.pressKey");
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

  // A modifier on its own only updates the preview - it is not a combination yet.
  if (isModifierCode(event.code)) {
    hotkeyCapture.textContent = modifierPreview(event);
    return;
  }

  const combo = comboFromEvent(event);
  if (!combo) {
    showHotkeyError(t("hotkey.keyUnusable", { code: event.code }));
    return;
  }
  // A reserved combination can still be captured, the yellow hint says why "Done"
  // will refuse it - the same message a bare `A` gets, only before the click.
  showHotkeyError(t(reservedReason(combo) ?? ""));
  pendingHotkey = combo;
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

// Dragging the timeline: the thumb is the truth while the finger is down (the
// animation frame skips the slider then), the seek is sent once the drag ends, and
// the clock keeps following the finger through `paintSlider` in `sliders.js`.
seek.addEventListener("pointerdown", () => {
  seeking = true;
  stopTransportLoop();
});
window.addEventListener("pointerup", () => {
  seeking = false;
  // A click on the thumb changes nothing, so no `change` follows: restart the
  // animation anyway, or the timeline would stand still until the next poll.
  if (trackAnchor?.playing) startTransportLoop();
});
seek.addEventListener("input", () => {
  const track = currentTrack;
  if (!track || track.duration_ms <= 0) return;
  const position = (Number(seek.value) / 1000) * track.duration_ms;
  shownPosition = position;
  playerTime.textContent = `${formatTime(position)} / ${formatTime(track.duration_ms)}`;
});
seek.addEventListener("change", async () => {
  const track = currentTrack;
  seeking = false;
  if (!track || track.duration_ms <= 0) return;
  const position = (Number(seek.value) / 1000) * track.duration_ms;
  // Draw from the new position immediately: waiting for the next poll would show
  // the playhead jumping back to where the drag started.
  if (trackAnchor) {
    trackAnchor = { ...trackAnchor, position, receivedAt: performance.now() };
    shownPosition = position;
    paintTransport();
    if (trackAnchor.playing) startTransportLoop();
  }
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

/// True while any dialog is open (the per-sound hotkey popup, the settings gear):
/// the transport keys must not fire behind it.
function anyModalOpen() {
  return Boolean(document.querySelector(".modal-overlay:not(.hidden)"));
}

// Space is the transport key people expect - but not while typing in the filter or
// with a dialog on screen.
document.addEventListener("keydown", (event) => {
  if (event.code !== "Space" || event.target.closest("input, select, textarea")) return;
  if (hotkeyOpen() || anyModalOpen()) return;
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

// --- Drag & drop -------------------------------------------------------------
//
// Files (and whole folders) dragged from Explorer land straight in the library.
// The panel runs with Tauri's own drop handler (`dragDropEnabled` in
// `soundboard/tauri.conf.json`), because a web page cannot learn the *path* of a
// dropped file on Windows: an HTML5 `drop` event carries a `File` object with no
// path, and the decoder needs the path. Tauri reports the paths instead, as a
// `tauri://drag-*` event on this window.

/// Paints (or clears) the dashed drop frame: it names what the drop will do, so a
/// drag over the window is never a guess.
function paintDrag(active) {
  document.body.classList.toggle("is-file-drag", Boolean(active));
}

async function loadDropListeners() {
  try {
    const { listen } = window.__TAURI__.event;
    await listen("tauri://drag-enter", () => paintDrag(true));
    // The frame has to go when the pointer leaves the window - and after a drop.
    await listen("tauri://drag-leave", () => paintDrag(false));
    await listen("tauri://drag-drop", async (event) => {
      paintDrag(false);
      const paths = event.payload?.paths ?? [];
      if (paths.length === 0) return;
      setStatus("", "panel.addingFiles");
      try {
        // One command for the whole drop: the backend adds the files and scans
        // the folders, and answers with the complete list.
        applyUpdate(await invoke("drop_sounds", { paths }));
      } catch (err) {
        setStatus("error", `${err}`);
      }
    });
  } catch (err) {
    // No event API: the panel has no drag & drop, and Browse… still works.
  }
}

// --- Microphone passthrough --------------------------------------------------
//
// Turning it on re-opens the streams: the microphone ring only exists when the
// microphone does, which keeps the audio callback free of locks. The checkbox
// therefore waits for the answer instead of flipping optimistically.

/// Shows the mono/stereo picker only for a microphone with more than one channel and
/// keeps it in step with what the capture really uses (`status.mic_channels`).
///
/// The mapping belongs to the device - input 1 of an interface arrives on the left
/// channel of a stereo endpoint, so the raw mapping would put the voice on one side
/// of the cable - which is why it sits next to the microphone picker.
function syncMicChannels(status) {
  // "System default" has no numbers of its own; the device the panel would really
  // open does, so both paths are resolved through the enumerated list.
  const name = micSelect.value;
  const device = name
    ? inputDevices.find((entry) => entry.name === name)
    : inputDevices.find((entry) => entry.is_default);
  const channels = device?.channels ?? 0;
  const isMultiChannel = channels > 1;
  micChannelsField.hidden = !isMultiChannel;
  micChannels.disabled = !isMultiChannel;
  // A pending change is already on its way; the poll would only fight it.
  if (!isMultiChannel || micChannelsPending !== null) return;
  const saved = status?.mic_channels;
  if (saved && micChannels.value !== saved) {
    if ([...micChannels.options].some((option) => option.value === saved)) {
      micChannels.value = saved;
    }
  }
}

/// Mirrors the passthrough state: off, live (with the stream numbers), or an error.
function renderMic(status) {
  syncMicChannels(status);
  passthroughEnabled.checked = status.passthrough;
  passthroughValue.textContent = status.passthrough ? t("common.on") : t("common.off");
  passthroughValue.classList.toggle("off", !status.passthrough);

  if (status.mic_error) {
    micDot.className = "status-dot error";
    micState.textContent = t("common.error");
    micHint.textContent = status.mic_error;
    micHint.classList.add("warn");
    return;
  }
  if (status.passthrough && status.mic_info) {
    micDot.className = "status-dot running";
    micState.textContent = t("mic.stateLive");
    micHint.textContent = t("mic.info", {
      rate: (status.mic_info.sample_rate / 1000).toFixed(1),
      channels: status.mic_info.channels,
      xruns: status.mic_xruns,
      slips: status.mic_slips,
    });
    micHint.classList.remove("warn");
    return;
  }
  micDot.className = "status-dot";
  micState.textContent = t("common.off");
  micHint.textContent = t("mic.hint");
  micHint.classList.remove("warn");
}

async function applyPassthrough(enabled) {
  setStatus("", enabled ? "mic.opening" : "mic.closing");
  try {
    await invoke("set_passthrough", { enabled });
  } catch (err) {
    // The switch has to tell the truth even when the open failed.
    passthroughEnabled.checked = !enabled;
    setStatus("error", "mic.failed", { error: err });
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
    setStatus("error", "mic.failed", { error: err });
  }
  // The channel picker belongs to the microphone that is selected now.
  syncMicChannels();
  await refreshStatus();
});

micChannels.addEventListener("change", async () => {
  micChannelsPending = micChannels.value;
  setStatus("", "mic.reopening");
  try {
    await invoke("set_mic_channels", { value: micChannels.value });
  } catch (err) {
    setStatus("error", "mic.channelsFailed", { error: err });
  }
  micChannelsPending = null;
  // A failed re-open may have kept the old mapping: the poll shows which one the
  // capture really uses, so the picker can never lie about it.
  await refreshStatus();
});

micGain.addEventListener("input", () => {
  clearTimeout(micTimer);
  micTimer = setTimeout(() => {
    invoke("set_mic_gain", { value: Number(micGain.value) / 100 }).catch(() => {});
  }, 120);
});

/// The trim in dB - the panel's copy of the DSP chain's Gain effect. Live, no
/// re-open: the backend ramps it (20 ms), so dragging this is click-free.
micBoost.addEventListener("input", () => {
  clearTimeout(micBoostTimer);
  micBoostTimer = setTimeout(() => {
    invoke("set_mic_boost", { value: Number(micBoost.value) }).catch(() => {});
  }, 120);
});

/// Re-opens the streams on whatever the selects say. Called on every device
/// change: a select that shows something the backend is not playing is exactly the
/// confusion this panel had, so the two can never disagree.
async function applyDevices() {
  setStatus("", "panel.openingDevices");
  try {
    await invoke("set_devices", {
      cable: cableSelect.value,
      monitor: monitorSelect.value,
    });
  } catch (err) {
    setStatus("error", `${err}`);
  }
  // The backend resolves "automatic" (and replaces a cable that is gone), so the
  // picker is put back in step with what is really open instead of keeping a guess.
  const status = await refreshStatus();
  if (status) selectDevice(cableSelect, status.cable);
  // A monitor the panel has just started playing on may be the default device.
  syncMonitorDefaultWarning();
}

applyBtn.addEventListener("click", applyDevices);
cableSelect.addEventListener("change", applyDevices);
monitorSelect.addEventListener("change", applyDevices);

measureBtn.addEventListener("click", async () => {
  measureBtn.disabled = true;
  setStatus("", "panel.measuring");
  try {
    const measured = await invoke("measure_latency");
    if (measured == null) {
      latencyValue.textContent = t("panel.noSignal");
      latencyHint.textContent = t("panel.noSignalHint");
    } else {
      latencyValue.textContent = `${measured.toFixed(1)} ms`;
      latencyHint.textContent = t("panel.measuredHint");
    }
    setStatus("running", "panel.ready");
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
// background sits on `html` so there is no white flash). Closing the panel therefore
// looks exactly like closing the DSP window. Minimizing fires neither event: the
// panel is simply minimized into the taskbar, so it has to come back un-faded.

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

/// Rebuilds the text this panel writes itself after the language changed: the
/// markup is repainted by `initI18n`, the counts, hints and tooltips built here are
/// not. Nothing is thrown away that the user is working on.
///
/// Before `init()` has finished the panel is drawing itself for the first time (in
/// the language that was just loaded), so there is nothing to repaint yet.
function relocalize() {
  if (!pageReady) return;
  paintStatus();
  relabelReserved();
  relabelDevices();
  updateCount();
  renderGrid();
  if (currentTrack) {
    playBtn.title = currentTrack.playing ? t("sound.pause") : t("sound.play");
  }
  // The mic card and the transport line are refreshed from the engine on the next
  // poll (400 ms); the idle hint is repainted here, an error the backend wrote is
  // left alone.
  if (!currentTrack) playerName.textContent = t("sound.nothingSelected");
  if (!micHint.classList.contains("warn")) micHint.textContent = t("mic.hint");
}

window.addEventListener("i18n:changed", relocalize);

async function init() {
  loadWindowAnimationListeners();
  // Files dragged from Explorer are added to the library (see the drag & drop
  // section below).
  loadDropListeners();
  // The gear popup: appearance, these extra bindings, About - and the language,
  // which is read from `settings.json` before anything draws text.
  await initAppSettings();
  // The window's own title bar: buttons, dragging, Snap Layouts.
  initTitlebar();
  relabelReserved();
  await loadDevices();

  const status = await invoke("soundboard_status").catch(() => null);
  if (status) {
    masterSlider.value = String(Math.round((status.master ?? 0.5) * 100));
    monitorGain.value = String(Math.round((status.monitor_gain ?? 0.5) * 100));
    micGain.value = String(Math.round((status.mic_gain ?? 1) * 100));
    micBoost.value = String(status.mic_boost ?? 0);
    // Restored from the engine, not dragged: the filled part needs a repaint.
    paintSliders();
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
    // The status may have picked a monitor the enumeration would not have: the
    // warning follows the selection that is really playing.
    syncMonitorDefaultWarning();
  }

  await loadEntries().catch((err) => setStatus("error", `${err}`));

  // From here on a language change repaints this panel as well (`relocalize`).
  pageReady = true;
  setInterval(refreshStatus, 400);
  refreshStatus();
}

init();
