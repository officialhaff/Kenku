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
    survives restarts and is stored in the webview's local storage. Its **volume**
    is live in the same way and scales the monitor sink only (`fan_out` in
    `engine.rs`): turning yourself down in the headphones never changes what the
    cable - and therefore Discord - receives.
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
3. Keep **Hear myself** off while you are in a call (the switch under the monitor
   device) - it starts off, and it is worth turning on only while you tune the
   voice. It mutes only the local monitor - the cable, OBS and Discord keep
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

### Screen sharing: viewers hear Kenku (and why)

This is expected Windows behaviour, not a leak in Kenku. When Discord shares a
screen with audio - and when OBS records "Desktop Audio" - the capture is a WASAPI
**loopback of the default playback device**: the whole Windows mix. Everything
Kenku plays *on that device* is part of the stream:

* the **Monitor** of the DSP window - the processed voice, when `Hear myself` is on.
  It starts **off** for exactly this reason, and turning it on while the monitor is
  the *default* playback device makes the window say so (the hint under the switch);
* the panel's **Monitor**, when a device is picked there (it starts on `none`, and
  the same hint appears under its picker);
* and everything on the cable, **if `CABLE Input` is the Windows default device** -
  Kenku writes the voice and the memes there, so the headphones must stay the
  default output and the cable must be a target only.

There is no "do not capture me" flag for a playback stream: loopback capture sees
the endpoint mix, so only the application that captures can exclude something -
Kenku cannot opt itself out. The levers are on the routing side:

1. **`Hear myself` off** while sharing (and the panel's monitor on `none`). The
   voice still reaches Discord through the microphone (`CABLE Output`), so nothing
   is lost from the call - only your own local copy disappears.
2. Want to hear the voice/memes anyway? Point the monitor at a device that is
   **not** the Windows default output (a second headset, a line-out). Discord only
   records the default device, so the default stays clear: Discord's own audio and
   the stream go there, Kenku's copy does not.
3. In Discord, share an **application window** instead of the whole screen (recent
   clients on Windows 11 capture just that app's audio), or turn *Share your
   screen's audio* off in the share dialog - the call's voice never needed it.
4. In OBS, an **Application Audio Capture** source instead of "Desktop Audio".

The same rule explains the reverse symptom: if the **cable** is the default device,
Discord's own sounds run into it and the other side hears the stream's audio as
well - the cable is meant to be a Kenku output and a Discord *input*, nothing else.

## Sound panel (soundboard)

The `Soundboard` tab next to the title starts a **second program**,
`kenku-soundboard.exe`: its own Tauri application (`src-tauri/soundboard/tauri.conf.json`,
its own `identifier`, therefore its own WebView2 profile) with its own audio
streams. Sounds go straight into the virtual cable whether or not the voice
pipeline is running, and a crash there cannot take the voice down - which is the
whole reason it is a separate process.

* **What the panel takes from the app:** only the routing, and only once. The DSP
  window mirrors the microphone / monitor / cable choice into
  `%LOCALAPPDATA%\kenku\routing.json`, and a panel that has never chosen a device
  starts from it. From then on the panel owns its output: the cable it picked lives
  in `soundboard.json`, so pointing the DSP window at another cable does not move
  the sounds, and the panel needs no DSP configuration at all - with nothing saved
  it takes the first virtual cable this PC has (then the system default output) and
  a cable that has been unplugged is replaced instead of going silent. Volume,
  library and device overrides belong to the panel.
* **Its own settings survive a restart.** The cable, the three levels (sounds on the
  cable, headphones, microphone), the monitor device, the passthrough switch, the
  microphone's channel mapping and the last
  folder live in `%LOCALAPPDATA%\kenku\soundboard.json` - written on every change,
  read at startup. `routing.json` stays the DSP window's file; the panel never
  writes it.
* **The user picks the sounds.** *Browse…* adds individual files (multi-select),
  *Add folder* takes everything inside a folder, and files or whole folders can be
  **dragged from Explorer onto the panel** (Tauri's own drop handler, so the page
  gets real paths). Either way that list **is** the
  library, it is saved in `soundboard.json`, and `×` on a tile detaches a sound.
  Nothing is scanned behind the user's back, files that disappeared since the last
  session are dropped at startup, duplicates (same path, any letter case) are
  ignored, and the order is the order they were added in - which is also the order
  the hotkeys are shown and registered in. Tiles show the file name and its folder;
  nothing is decoded until the first click.
* **Global hotkeys.** The gear on a tile (`⚙`, next to `×`; both appear on hover)
  opens a small window that takes the next key press, stores the combination with
  the sound and shows it in grey at the bottom of the tile. Registration goes
  through `RegisterHotKey` on a dedicated thread inside the panel process - not a
  keyboard hook, which anti-virus and anti-cheat read as input interception - so the
  combination works from a game, from Discord, from anywhere, and keeps working
  while the panel is hidden (closing the panel only hides it). A hotkey starts its
  sound from the top and takes over the transport, exactly like a click; holding the
  key down does not repeat it (`MOD_NOREPEAT`). Letters and digits need
  `Ctrl`/`Alt`/`Shift`/`Win` - a global bare `1` or `Q` would stop working in every
  other application - while bare `F1`-`F24` and numpad keys are allowed; `Escape`
  is reserved because it stops playback, and `Win+Z` is reserved because the window
  title bar uses it for the Windows 11 Snap Layouts flyout (`src/titlebar.rs`).
  One combination belongs to one sound:
  binding it to another tile takes it over, and a combination another program
  already owns (Discord and Steam love `Ctrl+Shift+…`) is reported in the status
  line instead of pretending to work. The combinations live in the same
  `soundboard.json`, so they survive a restart; the file from before hotkeys existed
  still loads (a bare array of paths is read as "no hotkeys yet").
* **Formats:** mp3, m4a/aac, flac, ogg/vorbis, wav, aiff, alac - pure Rust through
  `symphonia` with the codec features enabled in `Cargo.toml`. **Opus is not
  supported** (the crate has no Opus decoder), and the panel does not pretend
  otherwise.
* **One stream, one track, a real transport.** The cable stream is opened once and
  fed silence while nothing plays, so switching tracks never reopens a device. A
  tile click makes that sound the *current track*, and the mini-player in the title
  bar owns it from then on: play/pause (`Space`), seek on the timeline,
  previous/next through the visible order (wrapping). The playhead is published by
  the audio callback, so the slider shows what the cable is really playing; a
  finished track parks at the end and the play button becomes "start over".
* **Two independent volumes.** The slider in the title bar is the sounds' level on
  the **cable** - what the other application hears. The monitor has its own
  *Headphone volume*, so a meme can go out at 100 % and still be quiet in your own
  ears; it applies to the microphone in the headphones too, so turning the local
  level down does not leave a loud voice behind. Both are live (one IPC call per
  drag) and the headphone slider greys out while no monitor device is selected.
  All three levels (cable, headphones, mic) print their percentage next to the
  label, so "somewhere in the middle of the track" is never a guess - the readout
  follows the drag and the value the engine restored at startup (both come from
  `sliders.js`, which is also what paints the accent fill).
* **Microphone passthrough** - the Soundpad "mic through the panel" mode. With
  *Mic through the panel* switched on, the panel captures the microphone itself,
  mixes it with the sounds and sends the mix to the cable, so the other
  application hears the voice without the DSP window at all. The microphone runs
  on its own clock and the cable on its own, so a ring between them is regulated
  around three device periods: silence is inserted when it runs dry, a surplus is
  spliced out with a short fade, and the mute/drop counts are shown next to the
  switch (a healthy session shows a handful of mutes while priming and then
  stops counting). Turn the DSP pipeline off while it is on - two voices in the
  cable arrive out of sync. Like the DSP window, the panel offers an **Input
  channels** picker next to its microphone (`stereo` / `left` / `right` / `mix`,
  saved in `soundboard.json` as `mic_channels` and applied in the capture callback
  through the same `audio/channels.rs` the voice changer uses), because a single
  microphone on an audio interface arrives on one channel of a stereo endpoint and
  the raw mapping would put the voice on one side of the cable. Next to it sit two
  level controls that do different jobs: **Mic level** (`0-200 %`, the mix fader,
  saved as `mic_gain`) and **Mic gain** (`-24..+24 dB`, the trim for a microphone
  that is simply too quiet, saved as `mic_boost`). The trim is the *same algorithm*
  as the DSP chain's `Gain` effect - literally the same file, `audio/gain.rs`,
  compiled into both binaries - so a number means the same thing in both windows,
  it ramps over 20 ms instead of clicking, and 0 dB is a bit-exact bypass that
  leaves the voice exactly as it was for anyone who never touches it.
* **Measured latency, not a promise:** "Measure latency" writes a 6 ms tone and
  listens for it on the cable's recording side, then reports the median of 7
  tries. On the machine this was developed on (VB-CABLE, 48 kHz, 10 ms device
  period) the round trip is **~95-115 ms**, and nearly all of it is the cable
  driver's own buffering - the panel's stream adds about one device period.

The two windows call each other over a pair of named events
(`src-tauri/src/ipc.rs`): a tab hides its own window and pokes the other one.
`kenku.exe` starts the panel once and keeps it in the same job object as the VST
host, so quitting never leaves an orphan holding the cable.

**The panel comes up first.** Starting `kenku.exe` brings the panel forward and
leaves the DSP window in the tray - the panel is what most sessions are for. If the
panel binary is missing or refuses to start, the DSP window is shown instead, so the
app is never invisible; the tray's `DSP` entry and the panel's own `DSP` tab both
bring the DSP window back at any time.

The VST stage runs out of process (`kenku-vst-host`), so a crashing plugin cannot
take the application down: audio keeps flowing while the host is restarted and
the plugin chain is reloaded from the saved paths.

## Settings (the gear)

Both windows carry the same gear, in front of the name: it opens one popup, drawn
from a section registry in `src/settings.js` (imported by both pages), and almost
everything it edits lives in one file - `%LOCALAPPDATA%\kenku\settings.json`
(`src-tauri/src/app_settings.rs`). The startup entry is the exception: it lives in
the Windows registry (`src-tauri/src/autostart.rs`) because that is where Windows
starts it from, and the tray's tick and the General tab read the same value, so
they always agree. Appearance is shared by definition (the two
windows are two tabs of one product); a section may be tied to one side, and the
extra hotkeys are the sound panel's, because that process is the one that registers
them.

* **General** - the **language** of the whole application (see
  [Language](#language-i18n) below) and one switch, `Start with Windows`: it adds or
  removes the
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` value that launches
  `kenku.exe` at sign-in. It is the same state as the tray menu's
  autostart entry (README below): both read the registry, and flipping either
  one broadcasts the change so the other window repaints. Task Manager's Startup
  tab also lists the value, and disabling it there is reflected here because the
  registry - not the settings file - is the source of truth.
* **Appearance** - the base palette (theme `True Dark` / `dark` / `midnight` /
  `light`, accent `indigo` / `teal` / `rose` / `amber`, a `compact` density) **plus a
  colour picker per piece**: background, cards, panels, **the header strip**, borders,
  text, accent, logo, sound tiles and the volume sliders. Each theme colours the
  header itself (white on `light`, black on `True Dark`, its own surface on the other
  two, translucent so it still reads as glass over a wallpaper); before that it was a
  fixed dark grey that ignored the theme entirely. **Dark** is the default for a fresh
  install; **True Dark** is the one theme that is not a palette: it spends exactly two
  colours - black surfaces and white text, white accent, white meters - and gets its
  depth from thin translucent white lines instead of a third colour, so the accent
  chips are disabled while it is selected. Each picker writes one CSS custom property as
  an inline style on `<html>`, which is why it wins over the theme and why the `×` next
  to it is a real reset (it removes the override instead of guessing the theme's
  value).
  The token list exists twice on purpose - `COLOR_TOKENS` in `app_settings.rs` and
  `COLORS` in `settings.js` - and the backend drops anything that is not in its own
  copy, so a hand-edited file cannot inject CSS. Picking a colour applies and stores
  it **without rebuilding the popup**: the native picker is anchored to its input and
  would close as soon as that element is replaced (and the pane would jump back to the
  top). Only `×` puts a token back to the theme's colour.
* **Background image** - `Choose image…` opens the native picker (`rfd`), copies the
  file into `%LOCALAPPDATA%\kenku\wallpapers\` (so moving the original is fine),
  and paints it behind both windows on its own layer. **Fit** decides how a photo
  meets a window it was not made for: `Cover` fills the window and crops the rest,
  `Contain` shows all of it, `Stretch` squashes it, `Tile` repeats it at its own
  size; **Zoom** (100-200 %) scales the result on top of that. `Blur` (0-40 px) and
  `Wash` (0-85 %, how much of the window colour covers the picture) are the two knobs
  that keep the text readable. The layer is `position: fixed` with `100vw/100vh`, so
  it follows a window resize instead of staying at some old size. The page gets the
  picture as a `data:` URL from `app_wallpaper` - once per change, cached until the
  name changes - rather than widening the security scope of both webviews for a
  background.
* **Presets** - `Save` keeps the whole look (colours, wallpaper, density) under a
  name in the same `settings.json`; picking it from the list applies it back, `Delete`
  removes it. A preset is a snapshot, not a patch: what it says is what you get.
* **Delete the appearance settings** - the last row of the pane, drawn as a danger
  button (solid red; solid white with black text in True Dark, which has no red). It
  asks first, because nothing about it can be undone: theme, accent, every colour
  override, the wallpaper (the copy in `%LOCALAPPDATA%\kenku\wallpapers` goes too),
  the density and the saved looks are reset, while the language, the extra hotkeys
  and the startup entry - the General tab - are not appearance and stay. The
  confirmation is a second `.modal-overlay` laid over the popup (`confirm-overlay`,
  one z-index up), its `Cancel` button takes the focus, and `Escape` cancels that
  dialog before it closes the popup underneath.

A change repaints **both** windows: the one you clicked in applies it at once and
fires the two named events (`Local\kenku-settings-dsp`, `Local\kenku-settings-panel`),
the other one re-reads the file and repaints (`app_settings::watch`). Two events, not
one: a named event is auto-reset, so a single `SetEvent` wakes exactly one waiting
thread - with one shared name the window that woke first would swallow the change and
the other would keep the old look (which is exactly the bug this started as). The
message carries no values, only "re-read", so the two windows cannot disagree.
* **Soundboard** - the extra hotkeys: actions that are not tied to a sound. Today
  that is *play / pause the current sound* (`toggle_track`). Registrations above
  `ACTION_BASE` are actions, not sounds, so the same table carries "sound #3" and
  "toggle"; adding another action is an entry in `ACTIONS` (`src/settings.js`) plus
  its id in `soundboard/hotkeys.rs` (`action_id`). Only the panel can register, so
  only it reports a combination another program already owns (the DSP window shows
  the same list read-only).
* **About** - name, version (`Cargo.toml`), author, which window you are looking at,
  and where `settings.json` is. The values come from Rust, so the two windows cannot
  claim different versions.

A setting that needs no Rust change at all (a pure-CSS theme, say) still goes through
this file - that is the point: one place to look, one place to decide what each
window shows.

## Language (i18n)

The UI speaks English and Russian, and the language is a setting like any other:
`language` in `settings.json` (`Settings → General`). Both windows start in it, the
other window follows a change without a restart (the same broadcast that carries the
colours), and the tray menu repaints its two sentences from the same value.

Everything user-visible is a **key**, never a sentence in the code:

* `src/locales/en.js` - the reference language. Every key exists here, so this file
  is also the list of everything the application can say.
* `src/locales/ru.js` - the same keys, the same order.
* `src/i18n.js` - the runtime: `t("dsp.title")` for one line, `tn("sound.count", n)`
  for anything countable, `tOptional(key)` where Rust has a fallback of its own (an
  effect's name, for instance - the catalog comes from `audio/effects.rs`, and a
  language that has not translated an effect yet keeps showing its own label).
  Static markup carries `data-i18n="key"` (text), `data-i18n-html` (a hint with `<b>`
  in it), `data-i18n-title` / `data-i18n-placeholder` / `data-i18n-aria-label`
  (attributes), plus `data-i18n-params='{"max":10}'` when the key has
  `{placeholders}`. `translateDom()` walks the document once per change.

Details that are easy to get wrong and are handled here:

* **Plurals** are objects, not `if (n === 1)`: `"sound.count": { "one": "{n} sound",
  "other": "{n} sounds" }` read through `Intl.PluralRules`, which is why Russian can
  add `few` and `many` (`1 звук`, `2 звука`, `5 звуков`) while English keeps two forms.
* **Missing keys fall back to English** rather than to a blank element, and a string
  that is not a key comes back unchanged - that is how an error the backend wrote
  reaches the status line as itself.
* **Dates and numbers** follow the selected language (`locale()` feeds
  `toLocaleDateString`), not the Windows locale, so a Russian window writes Russian
  dates on an English PC.
* **The backend has three kinds of text of its own**: the tray menu, the native file
  dialogs (`rfd`) and error strings. The first two come from `app_settings::tr`
  (a three-line table next to `LANGUAGES`); the error strings are English on purpose,
  because they are diagnostics - translating them would mean a second i18n stack in
  Rust for two dozen lines nobody reads twice.

Adding a language is three steps and no code:

1. copy `src/locales/en.js` to `src/locales/<id>.js` and translate the values;
2. add `{ id, label }` to `LANGUAGES` in `src/i18n.js` (`label` is the language's own
   name - somebody looking for Russian should find "Русский");
3. add the id to `LANGUAGES` in `src-tauri/src/app_settings.rs` (that file validates
   `settings.json`, so the backend has to accept the value too).

`npm run i18n:check` (`scripts/check-i18n.mjs`) then verifies the whole thing without
a browser: every language has every key, the `{placeholders}` match, plural forms are
not missing, the markup and the scripts only name keys that exist, no key is unused -
and no `data-i18n` asks for a key with placeholders without saying what to put there.
It is deliberately dependency-free and scans the sources with regular expressions,
which is enough because a key is always a plain string.

## Layout

| Path | Contents |
| --- | --- |
| `src-tauri/src/audio/engine.rs` | stream setup, worker thread, jitter buffer, drift correction |
| `src-tauri/src/audio/device.rs` | the device list: name, channel count, mix format, adapter, connection - and the virtual-cable heuristic |
| `src-tauri/src/audio/channels.rs` | the mono/stereo mapping of the microphone (`stereo`/`left`/`right`/`mix`), shared with the panel through `#[path]` |
| `src-tauri/src/audio/effects.rs` | the built-in effects (gain, pitch, noise reduction, tone, gate, limiter, ring mod, echo, reverb), all 1:1 per channel |
| `src-tauri/src/audio/dsp.rs` | the built-in effect chain: slots, parameters, presets, the UI status |
| `src-tauri/src/audio/gain.rs` | the dB→factor ramp shared by the `Gain` effect and the panel's **Mic gain** slider (`#[path]` in `soundboard/mod.rs`) |
| `src-tauri/src/audio/host.rs` | out-of-process VST host manager (spawn, commands, status) |
| `src-tauri/src/audio/pe.rs` | PE export reader used by the plugin scanner |
| `src-tauri/src/audio/preset.rs` | named presets on disk (voice settings + the whole rack with its parameters) |
| `src-tauri/src/audio/rt.rs` | Windows real-time scheduling helpers |
| `src-tauri/src/audio/shared.rs` | shared-memory ring buffers exchanged with the host |
| `src-tauri/src/audio/vst_state.rs` | plugin parameter snapshots on disk (settings survive a move) |
| `src-tauri/src/bin/vst_host.rs` | the VST2 host process (fixed-block processing, plugin editors) |
| `src-tauri/src/bin/soundboard.rs` | the sound panel process - a second Tauri application |
| `src-tauri/src/soundboard/` | the panel: folder scan, decoding, the mixer, the latency probe |
| `src-tauri/soundboard/tauri.conf.json` | the panel's config (own `identifier`, so its own WebView2 profile) |
| `src-tauri/src/routing.rs` | the device routing the DSP window hands to the panel |
| `src-tauri/src/ipc.rs` | named events that let the two windows bring each other forward |
| `src-tauri/src/tray.rs` | tray icon and menu; its entries bring the two windows up |
| `src-tauri/src/autostart.rs` | the Windows startup entry (`HKCU\...\Run`) behind the General tab and the tray tick |
| `src-tauri/src/window_fade.rs` | the fade shared by both windows: hide after `window-hide`, restore with `window-show` (close to tray only - minimizing is Windows' own) |
| `src-tauri/src/titlebar.rs` | the window's own title bar: the three buttons, dragging, the Snap Layouts flyout (`src/titlebar.js` builds the bar) |
| `src/` | vanilla HTML/CSS/JS UI (`index.html` = DSP, `soundboard.html` = panel) |
| `src/i18n.js` | the translation runtime both windows import: `t` / `tn` / `tOptional`, `data-i18n*` markup, the live switch |
| `src/locales/en.js`, `src/locales/ru.js` | one file per language: every key, the plural forms, nothing else |
| `scripts/check-i18n.mjs` | `npm run i18n:check`: key parity, placeholders, leftovers, markup that names a key |
| `scripts/third-party-notices.mjs` | `npm run notices`: rebuilds `THIRD-PARTY-LICENSES.md` from the Windows dependency graph; `npm run notices:check` fails when the committed file is stale |
| `scripts/build-release.mjs` | `npm run build`: the Tauri CLI compiles all three executables, their bytes are staged as `bundle.externalBin`, then `tauri bundle` packages the installer - see [Building a distributable](#building-a-distributable) for why that order is the only one that keeps the installer and the portable zip identical |
| `deny.toml` | the license policy `cargo-deny` enforces (`licenses`, `bans`, `sources`) |
| `THIRD-PARTY-LICENSES.md` | the notices that ship next to the executables (generated - do not edit by hand) |
| `scripts/audio-endpoints.ps1` | prints every WASAPI endpoint Windows knows - enabled, disabled, unplugged - with its channel layout |
| `app-icon.svg` | the square source `npm run tauri icon app-icon.svg` turns into the whole `src-tauri/icons` set |

## The window

* The window opens **maximized**, and without a white flash: both windows are created
  **hidden and un-maximized** (`visible: false`, `maximized: false` in both configs),
  because tao shows a window the moment it applies `maximized: true` - and that would
  put it on screen before its page exists. `window_fade::show` maximizes on its first
  call instead, so the window appears already maximized, and `backgroundColor`
  (`#1a1b1e`) makes the WebView2 frames before the page dark instead of white (wry
  sets it through `SetDefaultBackgroundColor`). That value is only the fallback: at
  startup, before the window is shown, `app_settings::paint_window_background`
  repaints it with the saved theme's `--bg` - or with the `--bg` the user picked in the
  Appearance pane - and the same call runs on every settings change, so a light theme
  never appears on a dark frame. The startup sequence is therefore: the panel process
  comes up and shows itself, the DSP window stays hidden until the tray or the panel's
  `DSP` tab asks for it - no window of the app is on screen while it is still white.
  The size in the config (1040x760, min 720x560) is what it falls back to when the
  user restores it.
* The bar **is** the title bar: `decorations: false` in both configs, so the Windows
  caption is gone and `.topbar` carries the `−` / `□` / `✕` buttons at its right
  edge, dragging and a double click to maximize (`src/titlebar.js` draws them,
  `src-tauri/src/titlebar.rs` does the work). The two of them that leave the screen
  do it differently, like a normal Windows app: `−` is the ordinary minimize - the
  window waits in the taskbar and in Alt+Tab until it is picked there - while `✕`
  fades the window into the tray, where the app keeps running (`window_fade.rs`).
  `shadow: true` keeps the DWM shadow and the resize border, so the window still
  resizes and snaps like a decorated one. Hovering `□` opens the Windows 11 Snap
  Layouts flyout; the page has no native button to hang it on, so `titlebar.rs`
  asks for it with `Win+Z`, which is exactly why the panel reserves that
  combination for itself.
* One sticky bar holds the transport (`Start` / `Stop`), the pipeline status and
  the device refresh, so the controls stay reachable while a card scrolls away.
* **Audio routing** - microphone, monitor with the *Hear myself* switch (off until it
  is switched on; while it is on, the monitor volume: 0-150 %, headphones only - the
  cable keeps its own level, and a hint appears when that monitor is the default
  playback device, because a Discord screen share records it), the virtual output for
  Discord/OBS, and the buffer size. Every slider fills
  behind the thumb in the accent colour (`--slider`, itself a picker in the gear
  popup), the same look the effect knobs use - `sliders.js` paints the percentage
  into a custom property, because CSS cannot read a range input's value.
* The device pickers say more than the endpoint name: every entry carries its
  channel count (`· 2 ch`, from the WASAPI mix format) and, on hover, the sample
  rate, the sample format, the adapter (`Audient iD14`, `VB-Audio Virtual Cable`)
  and the connection (`USB`, `Built-In`, `Virtual`). That is what `list_devices`
  returns since `cpal` 0.18 can describe a device, and it is what makes an
  interface distinguishable from a webcam. A microphone that arrives on a single
  channel of a stereo endpoint - input 1 of an interface, which Windows exposes as
  a `FL+FR` pair with the right half silent - would be heard on one side only, so
  a multi-channel input gets an **Input channels** picker (`stereo` / `left` /
  `right` / `mix`); the choice travels to `start` as `inputChannels` and is applied
  in `convert_input` (`audio/engine.rs`). `scripts/audio-endpoints.ps1` prints
  every endpoint Windows has ever seen - disabled and unplugged ones included, with
  their channel layouts - which is the fastest way to see what the driver really
  exposes.
* **DSP effects** - a rack of built-in effects with one master switch, which is
  **off by default**. Switching it on reveals the slots; an empty slot opens a
  picker of square tiles (one per compiled-in effect), an occupied one opens the
  window with that effect's knobs, and `Controls`/a click on the row brings it
  back. Slots are numbered `#1`..`#10` like the plugin rack, can be dragged onto
  each other (or moved with `Alt`+`↑`/`↓`), and the whole rack comes back on the
  next start - the switch does not, the card always starts off. The effects are
  **gain** (a plain level control, the first thing to try when the microphone is
  too quiet: `-24..+24 dB`, `+6 dB` by default), pitch shift, two noise reducers
  (RNNoise and DeepFilterNet3), noise gate, limiter, tone/EQ, ring mod, echo and
  reverb; the row shows the current values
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
* **Tray** - closing the window only hides it: the app, and with it
  the audio pipeline, keeps running. Minimizing is Windows' own minimize instead, so
  the window simply waits in the taskbar (and in Alt+Tab) and comes back untouched.
  The tray icon brings a hidden window back a click away: its
  menu is the two halves of the product plus the way out - `DSP` (this window; a
  double click on the icon does the same), `Soundboard` (the panel: started if it is
  not up, then brought forward, and this window steps aside exactly as the tab
  does), the startup tick (it adds or removes the Windows startup entry -
  the same state as the General tab's switch) and the entry that really quits - it
  shuts the VST
  host down cleanly on the way out. The two sentences among them are translated
  (`Автозагрузка` and `Закрыть приложение` in Russian, `Start with Windows` and
  `Quit Kenku` in English) and follow the language the settings file names, the
  moment it changes. The transport is deliberately *not* in the menu:
  Start/Stop belong next to the device pickers they use.
  Quitting closes the window first and lets the app exit when the last window is
  gone: an immediate `app.exit()` kills the loop before WebView2 has destroyed
  its own windows, which makes Chromium log
  `Failed to unregister class Chrome_WidgetWin_0` (Win32 error 1412,
  `ERROR_CLASS_HAS_WINDOWS`).
  Hiding to the tray is animated: `window_fade.rs` asks the page to
  fade itself out (`window-hide`) and hides the window 190 ms later, and
  `window-show` fades the content back in when the tray restores it; the window
  background lives on `<html>`, so the fade never flashes white. A restored window
  is un-minimized first, so a window that was minimized before being closed still
  comes back the right way.
  The **panel hides the same way**, although its process has no tray icon: it
  includes the same animation file, so its close button runs the same fade (also
  ~190 ms, also no white flash), and the `Soundboard` entry in
  the tray - or the panel's own `DSP` tab coming back - fades it in. Its minimize
  button minimizes into the taskbar like the DSP window's, and neither event fires,
  so nothing has to be un-faded when the user restores it. Hiding the panel
  never stops the audio: the cable stream and the hotkeys keep running.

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
| `npm run portable` | copies `release` | refresh `kenku-portable/` and its zip from the last release build |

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
npm run build   # CLI compile pass -> helpers staged -> bundler
```

`npm run build` is `scripts/build-release.mjs`, and the order inside it is the
whole point of that script: `tauri build` is not only a bundler, it also compiles
- with `tauri/custom-protocol` and `TAURI_CONFIG` set, which is a different cargo
environment from a plain `cargo build --release`. Anything staged out of a plain
cargo build is therefore a *different build* than what the bundler wraps, and the
portable zip (copied from `target/release`) would not match the installer. The
script runs `tauri build --no-bundle` first, stages exactly those bytes as
`bundle.externalBin`, and then runs `tauri bundle` - the CLI's "the app is already
built" command, which starts no cargo at all. (`tauri build` would run cargo again
after the staging, and linking is not reproducible here: the PE timestamp is a real
clock value, so the second link is never byte-identical.) `npm run artifacts:check`
(`scripts/check-artifacts.mjs`) then asserts on the real files that the three
copies are identical, and the release workflow fails without it.

| Artifact | What it is |
| --- | --- |
| `src-tauri/target/release/bundle/nsis/*-setup.exe` | **installer** (NSIS), the one to hand to a user |
| `src-tauri/target/release/kenku.exe` | the app itself |
| `src-tauri/target/release/kenku-vst-host.exe` | helper process that hosts VST2 plugins |
| `src-tauri/target/release/kenku-soundboard.exe` | the sound panel (a second Tauri application) |

`bundle.targets` is `nsis`, so `npm run build` ends with one file:
`Kenku_<version>_x64-setup.exe`. A `.msi` (WiX) is still one flag away -
`npm run tauri -- bundle --bundles msi` after that build - it is just not the
default: it needs the WiX toolset and every install elevates, while the NSIS
bundle is the "double click, next, next, finish" one.

The installer keeps the three executables in **one permanent folder** -
`%ProgramFiles%\Kenku` (`bundle > windows > nsis > installMode: "perMachine"`,
and `productName` is what names that folder). Note that `productName` is the
*display* name only: the executables keep their cargo names (`kenku.exe`,
`kenku-vst-host.exe`, `kenku-soundboard.exe`), so the scripts, the CI and the
helper lookup are untouched by it.
Nothing else is written there except the two license texts and
`THIRD-PARTY-LICENSES.md` (`bundle.resources`), because the binaries are shipped
under MIT OR Apache-2.0. The setup adds a Start Menu shortcut
(`%ProgramData%\Microsoft\Windows\Start Menu\Programs\Kenku.lnk`), offers a
desktop shortcut on its last page, registers `kenku` in *Apps & features* with
`uninstall.exe`, and remembers the folder when a newer setup runs over an old
install - so an upgrade is "run the new setup". An unattended install
(`setup.exe /S`, optionally `/D=<dir>`) creates both shortcuts by itself.
WebView2 is checked and downloaded by the installer if it is missing
(`bundle > windows > webviewInstallMode`), and the wizard speaks English or
Russian, whichever the OS uses.

Nothing the user configured lives next to the executables: settings, presets,
plugin state and wallpapers are in `%LOCALAPPDATA%\kenku`, so both an update and
a reinstall keep them. The uninstaller asks before it throws them away - the
**Delete the application data** check box on its confirmation page removes
`%LOCALAPPDATA%\kenku` (and the WebView2 profile Tauri owns,
`%LOCALAPPDATA%\io.github.officialhaff.kenku`); unticked, both stay. Unattended
uninstalls get
the same switch explicitly: `uninstall.exe /S /DELETEAPPDATA`
(`src-tauri/nsis/installer-hooks.nsh`, wired through
`bundle > windows > nsis > installerHooks`; `npm run nsis:check` compiles that
hook on its own and asserts the three cases - ticked, unticked, running as an
update).

`installMode` is the one knob that decides where the folder is:

| `installMode` | Folder | Notes |
| --- | --- | --- |
| `perMachine` (current) | `%ProgramFiles%\Kenku` | one UAC prompt, all users, folder contains only the program |
| `currentUser` | `%LOCALAPPDATA%\Kenku` | no UAC prompt - but Windows is case-insensitive, so that *is* the settings folder (`%LOCALAPPDATA%\kenku` with `settings.json`, `presets/`, `vst-state/`, `wallpapers/`): program and data would share one directory |

For a **portable** copy take all three executables and keep them in the same
folder: `kenku-vst-host.exe` and `kenku-soundboard.exe` must sit next to
`kenku.exe`, otherwise the app still starts but the VST stage stays disabled
("host: not found" in the panel) and the `Soundboard` tab cannot find the panel.
`npm run portable` produces exactly that folder - it copies the three exes and
the license texts out of `src-tauri/target/release` and zips them as
`kenku-portable-<version>-win64.zip`; add `--no-zip` (`npm run portable --
--no-zip`) to only refresh the folder. It compiles nothing itself, so run
`npm run build` first.

Both ways land in the same place - the app looks for its helpers next to
`current_exe()` (`audio::host::host_path`, `ipc::sibling_binary`), so an installed
copy and an unzipped one behave identically and nothing in the code knows which
one it is. `npm run build` stages the helpers as
`src-tauri/binaries/<name>-<target-triple>.exe`, which is what
`bundle.externalBin` in `tauri.conf.json` consumes - that is how the installer
gets them. `tauri-build` validates every entry, so a build without them fails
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
(`kenku.exe`, `kenku-vst-host.exe`, `kenku-soundboard.exe` and the license
texts), so cleaning the target directory never leaves you without a working app.
`npm run portable` refreshes it (and `kenku-portable-<version>-win64.zip`) from
whatever is in `src-tauri/target/release` - the release workflow runs the same
script (`scripts/make-portable.mjs`), so the folder you test and the zip that is
published list the same files.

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
2. stamps it into `package.json`, `package-lock.json`, `src-tauri/Cargo.toml`,
   `src-tauri/Cargo.lock` and `src-tauri/tauri.conf.json`, so the exe's Windows
   file version and the release always match even if the manifests were not
   bumped,
3. compiles `kenku-vst-host`, `kenku-soundboard` and `kenku` through the Tauri CLI
   (`npm run build` → `scripts/build-release.mjs`), stages exactly those bytes for
   `bundle.externalBin` and packages the installer with `tauri bundle` - no cargo
   in the bundling step, so the installer wraps the staged files,
4. runs `npm run portable` (`scripts/make-portable.mjs`) to assemble
   `kenku-portable/` with the three executables and both license texts and to zip
   it as `kenku-portable-<version>-win64.zip`,
5. runs `npm run artifacts:check`, which fails if the installer and the portable
   zip would be built from *different* helper binaries - one is staged for the
   bundler, the other is copied out of `target/release`, and only the pipeline
   above keeps them byte-identical (`SECURITY-AUDIT.md`, S-18),
6. writes `SHA256SUMS.txt` for the zip and the installer of *this* version (both
   globs are pinned to the tag, so the installer of an earlier release that the
   cached `target/` still holds cannot slip in) - the only integrity check until
   the binaries are Authenticode-signed, S-3,
7. copies the three files into `dist/` and uploads them as one workflow artifact,
   then attaches exactly those three to the release with
   `fail_on_unmatched_files: true`. The flattening is not cosmetic:
   `upload-artifact` keeps a path's directory layout relative to the least common
   ancestor of everything it uploads, so an installer listed as
   `src-tauri/target/release/bundle/nsis/*-setup.exe` arrives inside the artifact
   under that full path, and the publish job's `*-setup.exe` (workspace root)
   matches nothing - `softprops/action-gh-release` skips an unmatched pattern
   silently, and the release would ship without the installer.

Building and publishing are separate jobs: only the publish job gets
`contents: write`, and every action is pinned by commit SHA (`SECURITY-AUDIT.md`,
S-4). A version with a suffix (`0.2.0-beta.1`) is published as a pre-release. The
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
| `kenku-soundboard.exe` | yes (`externalBin`) | the sound panel; same folder as `kenku.exe` |
| Denoiser models | yes | `nnnoiseless` embeds `weights.rnn` (~85 KB) and `dfn3_rs` embeds the DeepFilterNet3 weights (5.3 MB) at compile time |
| VST2 plugins | no | the user picks a folder to scan; without plugins it is a plain voice changer |
| VB-Cable / VoiceMeeter | no | only for routing the voice into Discord/OBS; everything else works without it |
| Internet | only for the first bundle | the bundler downloads NSIS (plus WiX, but only when a `.msi` is asked for) once; the installer itself only needs the network when WebView2 is missing |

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
cargo test --bin kenku-soundboard   # the panel's own tests (no device needed);
#   the end-to-end one is opt-in and uses the same cable variable:
#   cargo test --bin kenku-soundboard plays_a_file -- --nocapture
```

Two checks need no compiler: `npm run i18n:check` compares the locale files, and
`npm run nsis:check` compiles the uninstaller hook
(`src-tauri/nsis/installer-hooks.nsh`) with `makensis` and asserts what it does to
`%LOCALAPPDATA%\kenku` with the *Delete the application data* box ticked,
unticked, and while running as an update.

`real_sinks` starts the actual pipeline with two real destinations, lets it run
and asserts that the steady state has no glitches, no lost samples and that the
cable's recording side receives the signal. The tests of that file share the
physical endpoints, so they take a process-wide lock and run one at a time. Pick
a **silent** monitor (S/PDIF or an HDMI output without speakers) when running it
unattended - the microphone is routed there at unity gain.

The diagnostics panel in the app shows the estimated latency, the negotiated
sample rate/block size and the number of xruns/dropped samples, which makes
glitches measurable instead of guesswork.

## Security

The application handles a live microphone and loads third-party native code
(VST2 plugins), so its security posture is written down instead of assumed:

* **`SECURITY.md`** - how to report a vulnerability, what is in scope (and what
  is not), and which hardening is in place.
* **`SECURITY-AUDIT.md`** - the full audit: threat model, findings
  (`S-1`…`S-20`), the dynamic tests behind them, and what was done about each
  one.

Practically, the app is built so that a page-level bug is not instantly fatal:

* both windows run under a strict CSP (`script-src 'self'`, no `unsafe-eval`, no
  network in `connect-src`), and the capability file grants nothing but
  `core:event`/`core:app`, so the UI cannot ask for files, a shell or a browser;
* a plugin is only loaded from an absolute path on a local disk that really
  exports the VST2 entry point, and a **preset may only restore plugins you have
  picked yourself at least once** (that pick is what fills
  `%LOCALAPPDATA%\kenku\trusted-plugins.json`);
* the VST host runs in its own process, with `asInvoker` in the manifest, Control
  Flow Guard on, `PATH` removed from the DLL search order, per-session shared
  memory names and a validated shared-memory header;
* the release pipeline pins its actions by commit SHA, fails on a new RUSTSEC
  advisory, and publishes `SHA256SUMS.txt`.

### Verifying a download

```powershell
Get-FileHash .\kenku-portable-<version>-win64.zip -Algorithm SHA256
Select-String -Path .\SHA256SUMS.txt -Pattern 'portable'
```

The binaries are not Authenticode-signed yet, so the checksum on the release page
is the only integrity check - compare it with a second source when you can.

## Notes

* Only **VST2** plugins (`.dll` exporting `VSTPluginMain`) can be hosted; VST3
  plugins are not supported by the `vst` crate.
* The built-in **pitch shift** is a time-domain shifter (two crossfaded delay-line
  heads) and adds roughly half a window of latency (~21 ms) while it is in the
  chain; **noise reduction** adds one 480-sample frame (RNNoise) or 1440 samples
  (DeepFilterNet3, 30 ms). All of them report their share through `dsp_status`,
  and the latency in the side panel includes it. Gain, tone, gate, limiter, ring
  mod, echo and reverb are delay free (the echo's dry path is untouched).
* **Gain** is a multiply, not a compressor: it lifts the voice that reaches the
  monitor *and* the virtual cable, which is what a microphone that is simply too
  quiet needs (`+6 dB` is "twice as loud"; a `+24 dB` boost into a loud voice
  still wants a Limiter after it). The factor is ramped over 20 ms
  (`SMOOTHING_SECONDS` in `audio/gain.rs`), so dragging the slider does not zipper,
  0 dB is a bit-exact bypass, and a slot restored from a preset starts *at* its
  stored value instead of gliding to it (`DspChain::install` resets a freshly built
  effect). No crate is involved: `dB -> linear` is `10^(dB/20)`. The ramp is a
  straight line rather than an exponential approach because `f32` never quite
  arrives with the latter (the step drops below one ULP and the value stalls a hair
  short of the target, which would leave "0 dB" multiplying by 0.9999 forever).
  The panel's **Mic gain** slider uses the very same `Ramp` - the file is compiled
  into both binaries (`#[path]` in `soundboard/mod.rs`), so the two windows cannot
  drift apart.
* **DeepFilterNet3** (`dfn3_rs`, pinned to an exact version in `Cargo.toml`) is pure Rust with the
  model compiled in (+5.3 MB to the binaries) and is a second, stronger denoiser
  next to RNNoise; it needs a 48 kHz pipeline and at any other rate passes the
  voice through untouched, which the UI spells out.
* A new built-in effect is one enum variant, one parameter table and one
  `DspEffect` implementation in `audio/effects.rs` - the chain, the picker, the
  sliders (generated from `ParamSpec`) and the presets pick it up without further
  changes.

## License

Kenku is licensed under either of

* the Apache License, Version 2.0 ([`LICENSE-APACHE`](LICENSE-APACHE))
* the MIT license ([`LICENSE-MIT`](LICENSE-MIT))

at your option - the same pair the Tauri crates and most of this dependency tree use. Unless you state
otherwise, any contribution intentionally submitted for inclusion in this project is dual licensed the
same way, without additional terms (`CONTRIBUTING.md` spells that out).

The dependencies keep their own licenses: `symphonia` is MPL-2.0, `nnnoiseless` is BSD-3-Clause,
`cpal` is Apache-2.0, `tauri` is Apache-2.0 OR MIT, and the rest is MIT or Apache-2.0. Nothing in the tree
is GPL or AGPL, which is why either half of the dual license works for the binaries this project ships.
Those notices travel with the binaries: [`THIRD-PARTY-LICENSES.md`](THIRD-PARTY-LICENSES.md) is generated
from the Windows dependency graph (`npm run notices`), verified in CI (`npm run notices:check`), copied
into `kenku-portable/` by the release workflow and installed next to the executables by the setup
(`bundle.resources` in `tauri.conf.json`).

`deny.toml` and `.github/workflows/ci.yml` keep both facts true: `cargo-deny` fails on a crate whose
license is not on the allowlist, on an unknown registry or git source, and a separate job reports RUSTSEC
advisories for the same graph.

Kenku hosts VST2 plugins but is not affiliated with, endorsed by or licensed by Steinberg Media
Technologies GmbH; VST is a trademark of Steinberg Media Technologies GmbH.

