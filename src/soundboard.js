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

/// Draws the tiles. Filtering is client-side: the list is already in memory, and
/// a round trip per keystroke would be pointless.
function renderGrid() {
  const query = search.value.trim().toLowerCase();
  const visible = query
    ? sounds.filter(
        (sound) =>
          sound.name.toLowerCase().includes(query) ||
          sound.folder.toLowerCase().includes(query),
      )
    : sounds;

  grid.innerHTML = "";
  if (visible.length === 0) {
    const empty = document.createElement("p");
    empty.className = "sound-empty";
    empty.textContent =
      sounds.length === 0
        ? "Point the panel at a folder with sounds and press Scan."
        : "Nothing matches that filter.";
    grid.appendChild(empty);
    return;
  }

  const fragment = document.createDocumentFragment();
  for (const sound of visible) {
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
    fragment.appendChild(tile);
  }
  grid.appendChild(fragment);
}

async function loadEntries() {
  sounds = await invoke("soundboard_entries");
  updateCount();
  renderGrid();
}

async function scan() {
  const folder = folderPath.value.trim();
  if (!folder) {
    setStatus("error", "Pick a folder first");
    return;
  }
  setStatus("", "scanning…");
  try {
    sounds = await invoke("scan_folder", { folder });
    updateCount();
    renderGrid();
    setStatus("running", "ready");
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
        : "Taken from the DSP window; you can override it here.";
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
  } catch (err) {
    setStatus("error", `${err}`);
  } finally {
    statusInFlight = false;
  }
}

// --- Actions -----------------------------------------------------------------

// One delegated listener instead of one per tile: the grid is rebuilt on every
// scan and on every filter keystroke.
grid.addEventListener("click", async (event) => {
  const tile = event.target.closest(".sound-tile");
  if (!tile) return;
  const id = Number(tile.dataset.id);
  tile.classList.add("is-playing");
  setTimeout(() => tile.classList.remove("is-playing"), 220);
  try {
    await invoke("play", { id });
  } catch (err) {
    setStatus("error", `${err}`);
  }
});

browseBtn.addEventListener("click", async () => {
  const folder = await invoke("pick_folder").catch(() => null);
  if (!folder) return;
  folderPath.value = folder;
  await scan();
});

scanBtn.addEventListener("click", scan);

folderPath.addEventListener("keydown", (event) => {
  if (event.key === "Enter") scan();
});

search.addEventListener("input", renderGrid);

stopBtn.addEventListener("click", () => {
  invoke("stop_all").catch(() => {});
});

// Escape is the panic button people expect: silence everything.
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    invoke("stop_all").catch(() => {});
  }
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

applyBtn.addEventListener("click", async () => {
  setStatus("", "opening devices…");
  try {
    await invoke("set_devices", {
      cable: cableSelect.value,
      monitor: monitorSelect.value,
    });
    await refreshStatus();
  } catch (err) {
    setStatus("error", `${err}`);
  }
});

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

async function init() {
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
  }

  await loadEntries().catch((err) => setStatus("error", `${err}`));

  setInterval(refreshStatus, 400);
  refreshStatus();
}

init();
