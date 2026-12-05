# Kenku — real-time voice changer

A Tauri + Rust voice changer: microphone → built-in DSP → VST2 plugins → monitor.

## How the audio path is built (and why it no longer crackles)

```
 cpal capture callback            worker thread                     cpal playback callback
 ─────────────────────    ──────────────────────────────    ─────────────────────────────
 mic samples  ──ring──▶  DSP (denoise/pitch) -> shared ──▶  … ──ring──▶  monitor
                         │  ring -> kenku-vst-host (VST2)  │
                         └────────── shared memory ────────┘
```

Design rules that the implementation is built around — each one fixes a class of
glitches that the previous version had:

1. **Nothing but ring-buffer copies runs on a device callback.** The neural
   denoiser, the pitch shifter and the whole VST round trip live on a dedicated
   worker thread, so a slow effect or a slow plugin can never stall capture or
   playback.
2. **Everything is frame aligned.** Interleaved audio is only moved in whole
   frames (`audio/shared.rs`, `audio/engine.rs`). Moving a partial frame shifts
   the L/R phase permanently and turns the output into harsh noise.
3. **Plugins always get a full, fixed block.** `kenku-vst-host` accumulates
   capture into exact `block`-sized blocks and calls the plugin with `block`
   fresh frames. Handing a plugin a partial buffer with stale samples at the end
   makes it advance its internal timeline faster than real time, which
   detunes/compresses/garbles everything it outputs.
4. **A real jitter buffer between the device clocks.** Every destination gets its
   own ring buffer, primed with ~4 device periods before the stream starts, and
   its level is regulated: silence is inserted if it starves, the surplus is
   spliced out (short crossfade) if a stall pushed it up, and a big backlog is
   dropped once with a fade. That way the latency stays where it belongs instead
   of growing after every hiccup.
5. **Audio threads use MMCSS** (`Pro Audio` task, `audio/rt.rs`), which is how
   DAWs get scheduled ahead of normal application work.
6. **Nothing heavy runs on the UI path.** The stats command only refreshes the
   two processes it displays, the VST slot list is only re-rendered when it
   actually changes, and slider moves are coalesced to one IPC call per frame.
7. **The plugin scanner never loads a DLL.** Entry points are found by reading
   the PE export table (`audio/pe.rs`) instead of calling `LoadLibrary`, so
   scanning cannot run foreign code (Waves/Arturia/iLok-wrapped plugins can hang
   or pop dialogs when loaded outside a DAW) and a folder of ~80 plugins is
   scanned in tens of milliseconds. Progress is streamed to the UI per file.
8. **The built-in effects are a rack of their own, and off by default.** The
   "DSP effects" card holds a chain of compiled-in effects in slots
   (`audio/dsp.rs`, effects themselves in `audio/effects.rs`), modelled on the VST
   rack: an empty slot opens a picker of square tiles, an occupied one opens a
   window with that effect's knobs (the sliders are generated from the parameter
   table in Rust), and dragging a slot reorders the chain. The card starts every
   session switched off, and off is a bit-exact bypass: the worker does not even
   copy the block, and no effect (not the denoiser's neural model) is ever
   allocated while it is off.
9. **One thread owns every plugin.** In the host process, plugin creation,
   `resume`, editor calls, `suspend` and destruction all run on the GUI thread
   (which also pumps the Win32 message queue); only `process()` runs on the audio
   thread. GUI libraries such as JUCE bind their message manager to the thread
   that instantiated the plugin, so calling `effEditGetRect`/`effEditOpen` from
   another thread deadlocks *inside the plugin* - some editors never appeared and
   the slot stayed "already open" forever (Valhalla plugins did exactly this).
10. **Several destinations at once.** The processed voice is written to an
    optional local monitor (headphones/speakers) *and* to an optional virtual
    output (VB-CABLE, VoiceMeeter, ...) that other applications record. Each
    destination is an independent WASAPI stream with its own clock and buffer, so
    a misbehaving cable cannot disturb monitoring and vice versa. A destination
    that refuses to start (or whose device dies mid-session) is dropped instead of
    being fed forever, and the worker applies back-pressure rather than spinning
    when no destination has room.
11. **Monitoring is a live switch.** "Hear myself" does not restart anything: the
    monitor stream keeps running and simply receives silence while it is off, so
    the virtual output is untouched and the toggle costs no latency. The choice
    survives restarts and is stored in the webview's local storage.
12. **Dragging uses pointer events, not HTML5 drag and drop.** On Windows Tauri
    replaces the WebView2 drag-drop handler (it is what reports OS file drops),
    and that stops `dragstart`/`drop` from firing inside the page. The window is
    created with `dragDropEnabled: false`, and the rack implements the gesture
    itself with `pointerdown`/`pointermove`/`pointerup` plus a ghost that follows
    the cursor - which also makes the behaviour testable outside the webview.
13. **Plugin settings live next to the app data, per plugin and slot.** A moved
    plugin has to be instantiated again (VST2 hosting has no in-place move), so the
    host writes all parameter values - the VST2 parameter API, one normalized `f32`
    each - to `%LOCALAPPDATA%\kenku\vst-state\<hash of the dll path>-<slot>.params`
    before it destroys the instance and re-applies them right after the new one is
    created. Because the slot is part of the key, the same .dll can live in two
    slots with different settings; a move passes a `SlotStateRef` (path + slot) with
    the `Load` command so the snapshot follows the plugin. The same files restore
    the rack after a host crash, and everything is flushed on exit
    (`RunEvent::Exit` -> `HostManager::shutdown`).
14. **Presets are files, and the app is not the only owner of them.** Saving a
    preset captures the voice settings *and* the rack: the path of every plugin,
    the knobs' current values and the slot it sits in. The values are read back
    from the host on demand (`HostCommand::DumpState` -> `HostEvent::State`, one
    reply per revision), not scraped from the per-slot snapshots, because those
    are only written when a plugin is moved, removed or the app exits. One JSON
    file per preset lands in `%LOCALAPPDATA%\kenku\presets\<name>-<hash>.json`:
    the file name is sanitized plus a hash of the (lowercased) name, so anything
    the user types stays inside the folder and two names can never collide,
    while the real name lives inside the file. Saving an existing name updates
    it, deleting a preset deletes its file. Loading a preset sends each plugin's
    values along with its `Load` command, so the chain comes back exactly as it
    was saved instead of starting from the plugin defaults; slots the preset does
    not use are emptied, and a plugin that moved on disk is reported as a warning
    while the rest of the chain still loads.

## Sending the processed voice to Discord / OBS

1. Install [VB-CABLE](https://vb-audio.com/Cable/) (a virtual audio driver; a
   reboot may be needed). It provides a playback endpoint (`CABLE Input`) and a
   recording endpoint (`CABLE Output`).
2. In Kenku pick your headphones/speakers as **Monitor** and the cable as
   **Virtual output**. Only one of them is required.
3. Turn **Hear myself** off while you are in a call (the switch under the monitor
   device). It mutes only the local monitor - the cable, OBS and Discord keep
   receiving the processed voice. The stream stays open, so switching it back on
   is instant and adds no latency.
4. In the other application choose `CABLE Output` as its microphone:
   * Discord → Settings → Voice & Video → Input Device → `CABLE Output`;
   * turn **off** Noise Suppression (Krisp), Echo Cancellation and Automatic
     Gain Control, otherwise Discord will undo the pitch shift/denoise;
   * OBS → Audio → Mic/Auxiliary → `CABLE Output`.
5. Windows: set `CABLE Input` to 48 kHz (Sound → Properties → Advanced), leave
   its volume at 100 % and do **not** enable "Listen to this device" on
   `CABLE Output` if Kenku already monitors locally.

The **Cable** meter in the Audio panel shows the level arriving on the cable's
recording side - exactly what the other application records. If it moves while
you speak, the routing works.

The VST stage runs out of process (`kenku-vst-host`), so a crashing plugin cannot
take the application down: audio keeps flowing while the host is restarted and
the plugin chain is reloaded from the saved paths.

## Layout

| Path | Contents |
| --- | --- |
| `src-tauri/src/audio/engine.rs` | stream setup, worker thread, jitter buffer, drift correction |
| `src-tauri/src/audio/effects.rs` | the built-in effects (pitch, noise reduction, tone, gate, limiter, ring mod, echo, reverb), all 1:1 per channel |
| `src-tauri/src/audio/dsp.rs` | the built-in effect chain: slots, parameters, presets, the UI status |
| `src-tauri/src/audio/host.rs` | out-of-process VST host manager (spawn, commands, status) |
| `src-tauri/src/audio/pe.rs` | PE export reader used by the plugin scanner |
| `src-tauri/src/audio/preset.rs` | named presets on disk (voice settings + the whole rack with its parameters) |
| `src-tauri/src/audio/rt.rs` | Windows real-time scheduling helpers |
| `src-tauri/src/audio/shared.rs` | shared-memory ring buffers exchanged with the host |
| `src-tauri/src/audio/vst_state.rs` | plugin parameter snapshots on disk (settings survive a move) |
| `src-tauri/src/bin/vst_host.rs` | the VST2 host process (fixed-block processing, plugin editors) |
| `src-tauri/src/tray.rs` | tray icon and menu; hides/restores the window, forwards Start/Stop |
| `src-tauri/src/window_hook.rs` | Win32 window-procedure hook that turns a minimize into a fade-out |
| `src/` | vanilla HTML/CSS/JS UI |

## The window

* The window opens **maximized** (`maximized: true` in `tauri.conf.json`): it
  fills the work area of whatever monitor and resolution it is started on, and
  the size in the config (1040x760, min 720x560) is what it falls back to when
  the user restores it. Hiding it to the tray and bringing it back keeps it
  maximized.
* One sticky bar holds the transport (`Start` / `Stop`), the pipeline status and
  the device refresh, so the controls stay reachable while a card scrolls away.
* **Audio routing** - microphone, monitor with the *Hear myself* switch, the
  virtual output for Discord/OBS, and the buffer size.
* **DSP effects** - a rack of built-in effects with one master switch, which is
  **off by default**. Switching it on reveals the slots; an empty slot opens a
  picker of square tiles (one per compiled-in effect), an occupied one opens the
  window with that effect's knobs, and `Controls`/a click on the row brings it
  back. Slots are numbered `#1`..`#10` like the plugin rack, can be dragged onto
  each other (or moved with `Alt`+`↑`/`↓`), and the whole rack comes back on the
  next start - the switch does not, the card always starts off. The effects are
  pitch shift, two noise reducers (RNNoise and DeepFilterNet3), noise gate,
  limiter, tone/EQ, ring mod, echo and reverb; the row shows the current values
  and the header the number of effects and the latency they add. An effect that
  needs a specific sample rate (DeepFilterNet3 only works at 48 kHz) says so in
  its row and in its window instead of silently doing nothing.
* **VST plugins** - the rack is a **dynamic list**: only the slots that hold a
  plugin (plus the empty rows the user added) are drawn, so a two-plugin chain is
  two rows instead of ten empty ones. Rows are numbered `#1`..`#10` (the wire
  protocol keeps the 0-based indices). `+ Add slot` only appends an **empty**
  row - up to the host's limit of ten, with a `N / 10` counter next to it - and
  the plugin is picked afterwards in whichever row is wanted, with that row's
  `+ Add plugin` button; `×` on the last empty row hides it again. Drag a slot
  onto another one to move or swap the plugin (the row follows the cursor), or
  focus the slot and press `Alt`+`↑`/`↓` - moving down past the last row simply
  grows the rack.
  The picker filters as you type and closes on `Esc`; `Browse…` and a typed path
  load into the first free slot. The plugin keeps its
  settings: its parameters are written to `%LOCALAPPDATA%\kenku\vst-state` before
  the instance is re-created and applied again afterwards. Snapshots are kept per
  plugin **and slot**, so the same .dll in two slots holds two independent sets of
  settings, and a move copies the snapshot from the source slot to the target one
  (the same files bring the rack back after a host crash or an app restart).
* **Presets** - name the current chain and press `Save` (or `Enter`) to keep the
  built-in effect chain (which effects, in which slots, with which values) plus
  every plugin slot with its parameters. A click on a saved
  preset loads it, `×` deletes it - the delete button asks for a second click
  instead of opening a dialog - and the active preset stays highlighted. The
  files are plain JSON in `%LOCALAPPDATA%\kenku\presets`, so a preset can be
  copied to another machine or removed by hand; deleting it in the app removes
  the file. A preset saved by an older version (which knew only the two global
  "pitch" and "noise reduction" switches) still loads: those two become the
  effects they used to be, in the order the old pipeline ran them.
* The right column carries live latency, xrun, rate and sink statistics, the
  cable level and the CPU/RAM of both processes.
* **Tray** - closing or minimizing the window only hides it: the app, and with it
  the audio pipeline, keeps running. The tray icon brings it back a click away:
  its menu holds `Открыть kenku` (a double click on the icon does the same),
  `Start` / `Stop` for the transport (they use the devices picked in the window,
  and only the applicable one is clickable) and `Закрыть приложение`, the one
  entry that really quits - it shuts the VST host down cleanly on the way out.
  Quitting closes the window first and lets the app exit when the last window is
  gone: an immediate `app.exit()` kills the loop before WebView2 has destroyed
  its own windows, which makes Chromium log
  `Failed to unregister class Chrome_WidgetWin_0` (Win32 error 1412,
  `ERROR_CLASS_HAS_WINDOWS`).
  Both ways out are animated, and by the same fade: `tray.rs` asks the page to
  fade itself out (`window-hide`) and hides the window 190 ms later, while
  `window_hook.rs` swallows `WM_SYSCOMMAND`/`SC_MINIMIZE` so minimizing does not
  let Windows yank the window off the screen first (Tao only reports a minimize
  once it has already happened, which is why a native minimize cannot be
  animated). `window-show` fades the content back in when the tray restores it;
  the window background lives on `<html>`, so the fade never flashes white.

## Running it (and picking an optimization level)

`cargo run` - which `tauri dev` uses internally - builds **only the default
binary**, so the `kenku-vst-host` helper has to be built explicitly. The npm
scripts below do that for you:

| Command | Profile | When to use |
| --- | --- | --- |
| `npm run dev` | `dev` (opt-level 2, deps at 3) | day to day work; audio is already fast enough |
| `npm run dev:fast` | `fast` (release codegen, no LTO) | measure real performance, still quick to rebuild |
| `npm run dev:release` | `release` (LTO, 1 codegen unit, stripped) | final check, slowest to link |
| `npm run build` | `release` + bundler | installer / distributable |

Notes:

* Plain `npm run tauri dev` still works but does **not** rebuild
  `kenku-vst-host`. If the helper binary is missing, the VST panel says so and
  the audio runs in bypass mode; `npm run build:host` fixes it once.
* The app and the helper talk over a versioned wire protocol
  (`shared::PROTOCOL_VERSION`). Rebuild **both** binaries after pulling changes
  (`npm run dev`, `npm run build:host`, or `cargo build --bins`) - an outdated
  helper is detected on startup and the VST panel says exactly that instead of
  silently refusing commands.
* `npm run dev:fast` / `npm run dev:release` start the binary directly instead of
  going through `tauri dev`. The frontend is embedded at compile time, so the app
  behaves exactly like the shipped one - restart it to pick up UI changes.
* The `release`/`fast` profiles use `panic = "abort"`: an unexpected panic kills
  the process instead of unwinding.

### Building a distributable

```bash
npm install     # once: pulls the Tauri CLI
npm run build   # release host -> staged as an external binary -> tauri build
```

| Artifact | What it is |
| --- | --- |
| `src-tauri/target/release/kenku.exe` | the app itself |
| `src-tauri/target/release/kenku-vst-host.exe` | helper process that hosts VST2 plugins |
| `src-tauri/target/release/bundle/nsis/*-setup.exe` | installer (NSIS) |
| `src-tauri/target/release/bundle/msi/*.msi` | installer (WiX) |

For a **portable** copy take both executables and keep them in the same folder:
`kenku-vst-host.exe` must sit next to `kenku.exe`, otherwise the app still starts
but the VST stage stays disabled ("host: not found" in the panel). `npm run build`
stages the helper as `src-tauri/binaries/kenku-vst-host-<target-triple>.exe`,
which is what `bundle.externalBin` in `tauri.conf.json` consumes - that is how the
installers get it. `tauri-build` validates the file, so a build without it fails
loudly instead of shipping a broken installer.

The first release build is slow (LTO, one codegen unit). For daily use
`npm run dev` / `npm run dev:fast` are enough.

### Disk usage

`target/` is the only large directory: a full `debug` + `release` pair is ~4-5 GB.
Two settings keep it from exploding (they matter, the default layout reached
34 GB here):

* `crate-type = ["rlib"]` - the `staticlib`/`cdylib` artifacts that `tauri`
  templates add for mobile left a ~800 MB `.lib` plus a ~300 MB `.rlib` in
  `target/<profile>/build/kenku/<hash>/out/` **on every rebuild**, and cargo never
  removes the old hash directories;
* `debug = "line-tables-only"` for our crate and `debug = false` for dependencies.

If it grows again:

```bash
cargo clean --profile dev      # drop the dev build (npm run dev rebuilds it)
cargo clean --profile release  # drop the release build + bundled installers
cargo clean                    # everything
```

`kenku-portable/` always keeps a ready-to-run copy of the last release build
(`kenku.exe` + `kenku-vst-host.exe`), so cleaning the target directory never
leaves you without a working app. The release workflow produces the very same
folder and ships it as `kenku-portable-<version>-win64.zip`.

## Releasing

Releases are driven by a git tag: `.github/workflows/release.yml` builds on
`windows-latest` and publishes a GitHub release.

```bash
npm run version:set 0.2.0          # optional: keep the manifests in sync too
git commit -am "version 0.2.0"
git tag v0.2.0
git push origin main --tags
```

The workflow:

1. takes the version from the tag (`v` is optional),
2. stamps it into `package.json`, `src-tauri/Cargo.toml`, `src-tauri/Cargo.lock`
   and `src-tauri/tauri.conf.json`, so the exe's Windows file version and the
   release always match even if the manifests were not bumped,
3. builds `kenku-vst-host` and `kenku` in release (`--locked`) and stages the
   helper for `bundle.externalBin`,
4. assembles `kenku-portable/` with the two executables and zips it as
   `kenku-portable-<version>-win64.zip`,
5. uploads the zip as a workflow artifact and attaches it to the release, with
   generated release notes.

A version with a suffix (`0.2.0-beta.1`) is published as a pre-release. The
workflow can also be started by hand (*Actions → Release → Run workflow*); it then
creates the tag at the current commit. `npm run version:set` is a convenience
only - the workflow re-stamps the tag either way.

### What the app needs at runtime

| Requirement | Shipped with the app? | Notes |
| --- | --- | --- |
| Windows 10/11 x64 | - | WASAPI plus `avrt.dll` for MMCSS real-time threads |
| WebView2 runtime | installer downloads it when missing | preinstalled on Windows 11 and on any Windows 10 with Edge |
| Visual C++ redistributable | not needed | the exe only imports the OS UCRT (`api-ms-win-crt-runtime-l1-1-0.dll`) |
| `kenku-vst-host.exe` | yes (`externalBin`) | same folder as `kenku.exe` |
| Denoiser models | yes | `nnnoiseless` embeds `weights.rnn` (~85 KB) and `dfn3_rs` embeds the DeepFilterNet3 weights (5.3 MB) at compile time |
| VST2 plugins | no | the user picks a folder to scan; without plugins it is a plain voice changer |
| VB-Cable / VoiceMeeter | no | only for routing the voice into Discord/OBS; everything else works without it |
| Internet | only for the first bundle | the bundler downloads NSIS and WiX once |

### Tests

```bash
cd src-tauri
cargo test                          # DSP, ring buffers, pipeline worker, sinks
cargo test --test vst_plugin_smoke  # opt-in, needs a real plugin, e.g.:
#   $env:KENKU_TEST_VST = 'C:\Program Files\Steinberg\VSTPlugins\FabFilter\FabFilter Micro.dll'
cargo test --test real_sinks        # opt-in, real devices:
#   $env:KENKU_TEST_INPUT   = 'Микрофон (fifine Microphone)'
#   $env:KENKU_TEST_MONITOR = 'Динамики (3- USB Audio CODEC )'
#   $env:KENKU_TEST_CABLE   = 'CABLE Input (VB-Audio Virtual Cable)'
```

`real_sinks` starts the actual pipeline with two real destinations, lets it run
and asserts that the steady state has no glitches, no lost samples and that the
cable's recording side receives the signal. The tests of that file share the
physical endpoints, so they take a process-wide lock and run one at a time. Pick
a **silent** monitor (S/PDIF or an HDMI output without speakers) when running it
unattended - the microphone is routed there at unity gain.

The diagnostics panel in the app shows the estimated latency, the negotiated
sample rate/block size and the number of xruns/dropped samples, which makes
glitches measurable instead of guesswork.

## Notes

* Only **VST2** plugins (`.dll` exporting `VSTPluginMain`) can be hosted; VST3
  plugins are not supported by the `vst` crate.
* The built-in **pitch shift** is a time-domain shifter (two crossfaded delay-line
  heads) and adds roughly half a window of latency (~21 ms) while it is in the
  chain; **noise reduction** adds one 480-sample frame (RNNoise) or 1440 samples
  (DeepFilterNet3, 30 ms). All of them report their share through `dsp_status`,
  and the latency in the side panel includes it. Tone, gate, limiter, ring mod,
  echo and reverb are delay free (the echo's dry path is untouched).
* **DeepFilterNet3** (`dfn3_rs`, see `DFN-DENOISE-REPORT.md`) is pure Rust with the
  model compiled in (+5.3 MB to the binaries) and is a second, stronger denoiser
  next to RNNoise; it needs a 48 kHz pipeline and at any other rate passes the
  voice through untouched, which the UI spells out.
* A new built-in effect is one enum variant, one parameter table and one
  `DspEffect` implementation in `audio/effects.rs` - the chain, the picker, the
  sliders (generated from `ParamSpec`) and the presets pick it up without further
  changes.

