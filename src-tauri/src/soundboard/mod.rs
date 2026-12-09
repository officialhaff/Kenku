//! The sound panel's state: the devices it talks to, the scanned library and the
//! decoded sounds the player is holding.
//!
//! [`Soundboard`] is the only thing the Tauri commands touch. It is a plain Rust
//! struct with no Tauri types, so everything that can be tested without a device
//! is tested: the scan, the mixer, the endpoint pairing, the decoder.
//!
//! Deliberate non-goals in this first step (see `SOUNDBOARD-REPORT.md`, phase 4):
//! no microphone passthrough, no hotkeys, no index on disk. The panel sends files
//! to the virtual cable and nothing else.

pub mod decode;
pub mod hotkeys;
pub mod library;
pub mod player;
pub mod settings;

// The device list, the mono/stereo channel mapping and the MMCSS helpers are the
// *same files* the voice changer uses: included through `#[path]` so the two can
// never drift apart, and so the panel does not have to link the whole `kenku_lib`
// (VST host, denoisers, 5 MB of model weights) just to enumerate endpoints.
#[path = "../audio/channels.rs"]
#[allow(dead_code)] // shared with `audio/mod.rs`; the panel needs the mapping only
pub mod channels;
#[path = "../audio/device.rs"]
#[allow(dead_code)] // shared with `audio/mod.rs`; the panel needs the list only
pub mod device;
#[path = "../audio/rt.rs"]
#[allow(dead_code)] // shared with `audio/engine.rs`; the panel uses MMCSS only
pub mod rt;
// The gain ramp is the same file the DSP chain's `Gain` effect uses: the panel's
// microphone trim and the effect have to sound alike, and one implementation is the
// only way to promise that.
#[path = "../audio/gain.rs"]
pub mod gain;

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;

use channels::InputChannelMode;
use crate::routing::Routing;

/// What the panel shows in its status card.
#[derive(Debug, Clone, Serialize)]
pub struct SoundboardStatus {
    /// Cable the sounds are written to - the device the open stream really uses,
    /// which is the panel's own choice (`soundboard.json`) and not the DSP
    /// window's. Empty only when the machine has no output device at all.
    pub cable: String,
    /// Local monitor, empty when the user does not want to hear the sounds.
    pub monitor: String,
    /// Folder the library came from.
    pub folder: String,
    /// True when the cable stream is open.
    pub running: bool,
    pub device: Option<player::StreamInfo>,
    pub monitor_device: Option<player::StreamInfo>,
    pub master: f32,
    /// Headphone level of the local monitor, independent of `master`.
    pub monitor_gain: f32,
    /// Sounds playing right now.
    pub voices: u32,
    /// Sounds in the library.
    pub count: usize,
    /// Current track and playhead (what the mini-player shows).
    pub track: Option<player::TrackState>,
    /// Median round trip of the last measurement, milliseconds.
    pub latency_ms: Option<f32>,
    /// Microphone passthrough is switched on.
    pub passthrough: bool,
    /// Microphone the passthrough captures (empty = system default).
    pub mic: String,
    pub mic_gain: f32,
    /// Microphone trim in dB - the "Mic gain" slider. Separate from `mic_gain`
    /// (the level fader) and boosted the same way the DSP chain's `Gain` effect
    /// does it: up to +24 dB, ramped so it cannot click.
    pub mic_boost: f32,
    /// Which of the microphone's channels feed the cable: `stereo`, `left`,
    /// `right` or `mix`. A single microphone on an audio interface arrives on one
    /// channel of a stereo endpoint, so `stereo` would put the voice on one side.
    pub mic_channels: String,
    /// The microphone capture, when it is really running.
    pub mic_info: Option<player::StreamInfo>,
    /// Why passthrough is on but not capturing (device busy, not found, ...).
    pub mic_error: Option<String>,
    /// Muted microphone blocks / frames dropped by the drift correction.
    pub mic_xruns: u32,
    pub mic_slips: u32,
    pub error: Option<String>,
}

const NOT_OPEN: &str = "the output stream is not open";

struct Inner {
    /// What the DSP window last wrote to `routing.json`. Only a *seed*: the panel
    /// owns its devices once it has been run, so the two windows are independent.
    routing: Routing,
    /// The output the sounds go to - the panel's own choice, resolved against the
    /// hardware by [`Soundboard::open`] (see [`choose_cable`]). Also what the
    /// status card reports, so the picker can never show a device the stream is
    /// not using.
    cable: String,
    monitor: String,
    folder: String,
    /// `Player` is `Send` but not `Sync` (an rtrb producer is single-threaded),
    /// so it lives behind its own lock: the outer lock is never held while a
    /// sound is decoded or a measurement clicks away.
    player: Option<Arc<Mutex<player::Player>>>,
    entries: Vec<library::SoundEntry>,
    /// Ids whose PCM has already been handed to the player.
    loaded: HashSet<u32>,
    /// Bytes those decoded sounds occupy right now (see [`DECODED_BUDGET_BYTES`]).
    loaded_bytes: usize,
    master: f32,
    /// Headphone volume of the local monitor - independent of `master`, so a sound
    /// can be loud in the cable and pleasant in the user's ears.
    monitor_gain: f32,
    latency: Option<f32>,
    /// Passthrough: the panel owns the microphone and mixes it into the cable.
    /// Mutually exclusive with the DSP pipeline in spirit - the UI says so.
    passthrough: bool,
    /// Microphone for the passthrough (empty = system default). Starts at the
    /// microphone the DSP window picked, so it "just works" after one setup.
    mic: String,
    mic_gain: f32,
    /// Microphone trim in dB (the "Mic gain" slider): a boost for a quiet
    /// microphone, applied by the mixer's ramp - live, no re-open.
    mic_boost: f32,
    /// How that microphone's device channels are folded into the cable. The panel
    /// has its own copy of the DSP window's choice: they are separate processes and
    /// may well be pointed at different microphones.
    mic_channels: InputChannelMode,
    error: Option<String>,
}

pub struct Soundboard {
    inner: Mutex<Inner>,
}

/// How much decoded audio the panel keeps in memory.
///
/// Every sound the user has played stays decoded (`player.rs` keeps one slot per
/// id), so without a budget a folder of long files would grow until Windows starts
/// swapping (`SECURITY-AUDIT.md`, S-5). 512 MB is a few minutes of stereo material
/// - far more than a soundboard needs.
const DECODED_BUDGET_BYTES: usize = 512 * 1024 * 1024;

impl Soundboard {
    pub fn new() -> Self {
        let routing = Routing::load();
        let settings = settings::Settings::load();
        // The passthrough starts on the panel's own microphone, or on the one the
        // DSP window picked when the panel has never chosen one.
        let mic = if settings.mic.is_empty() {
            routing.input.clone()
        } else {
            settings.mic.clone()
        };
        // The library is the saved list itself: no scanning at startup. Files that
        // disappeared since the last session are dropped and the cleaned list is
        // written back, so the file does not rot.
        let mut missing = 0usize;
        let entries: Vec<library::SoundEntry> = settings
            .sounds
            .iter()
            .filter(|stored| {
                let exists = Path::new(stored.path()).is_file();
                if !exists {
                    missing += 1;
                }
                exists
            })
            .enumerate()
            .map(|(id, stored)| {
                // The hotkey is normalized here as well, so a hand-edited file
                // cannot leave two spellings of the same combination in the list.
                let hotkey = stored
                    .hotkey()
                    .and_then(|text| hotkeys::parse(text).ok())
                    .map(|hotkey| hotkey.text());
                library::entry(id as u32, Path::new(stored.path()), hotkey)
            })
            .collect();

        // The cable is the panel's own device: the DSP window's routing only seeds a
        // panel that has never chosen one. Otherwise a cable picked here would be
        // overwritten on every start by whatever the DSP window happens to say, and
        // "no DSP configuration" would leave the panel with no output at all.
        let cable = settings
            .cable
            .clone()
            .unwrap_or_else(|| routing.cable.clone());
        let soundboard = Self {
            inner: Mutex::new(Inner {
                cable,
                monitor: settings.monitor.clone(),
                folder: settings.folder.clone(),
                routing,
                player: None,
                entries,
                loaded: HashSet::new(),
                loaded_bytes: 0,
                master: settings.master,
                monitor_gain: settings.monitor_gain,
                latency: None,
                passthrough: settings.passthrough,
                mic,
                mic_gain: settings.mic_gain,
                mic_boost: settings.mic_boost.clamp(
                    player::MIC_BOOST_MIN_DB,
                    player::MIC_BOOST_MAX_DB,
                ),
                mic_channels: InputChannelMode::parse(&settings.mic_channels),
                error: None,
            }),
        };
        if missing > 0 {
            soundboard.persist();
        }
        eprintln!(
            "[soundboard] library: {} sound(s){}",
            soundboard.inner.lock().entries.len(),
            if missing > 0 {
                format!(", {missing} missing file(s) dropped")
            } else {
                String::new()
            },
        );
        soundboard
    }

    /// Writes the panel's own knobs to `%LOCALAPPDATA%\kenku\soundboard.json`.
    ///
    /// Called from every setter: the file is a few hundred bytes and the UI already
    /// coalesces slider drags into one call per ~120 ms.
    fn persist(&self) {
        let settings = {
            let inner = self.inner.lock();
            settings::Settings {
                cable: Some(inner.cable.clone()),
                monitor: inner.monitor.clone(),
                master: inner.master,
                monitor_gain: inner.monitor_gain,
                mic: inner.mic.clone(),
                mic_gain: inner.mic_gain,
                mic_boost: inner.mic_boost,
                mic_channels: inner.mic_channels.as_str().to_string(),
                passthrough: inner.passthrough,
                folder: inner.folder.clone(),
                sounds: inner
                    .entries
                    .iter()
                    .map(|entry| {
                        settings::StoredSound::new(entry.path.clone(), entry.hotkey.clone())
                    })
                    .collect(),
            }
        };
        settings.save();
    }

    /// Opens the cable stream (and the monitor, if one was picked). Idempotent.
    ///
    /// The output is resolved against the hardware first (see [`choose_cable`]) and
    /// the result is remembered: a panel that has never been configured starts on
    /// this machine's first virtual cable (then the system default output) without
    /// the DSP window having to pick anything, and a cable that has been unplugged
    /// or renamed since the last run is replaced instead of leaving the panel mute.
    pub fn open(&self) -> Result<(), String> {
        let (result, remembered) = {
            let mut inner = self.inner.lock();
            if inner.player.is_some() {
                return Ok(());
            }
            let cable = choose_cable(&inner.cable, &device::list_devices().outputs);
            let remembered = cable != inner.cable;
            inner.cable = cable.clone();
            let monitor = inner.monitor.clone();
            // Passthrough is built with the player: its ring only exists when the
            // microphone does, which keeps the audio callback lock free.
            let mic = inner.passthrough.then(|| player::MicConfig {
                device: inner.mic.clone(),
                channels: inner.mic_channels,
            });
            let gain = inner.mic_gain;
            let boost = inner.mic_boost;
            let headphone = inner.monitor_gain;
            let result = match player::Player::open(&cable, &monitor, mic.as_ref()) {
                Ok(mut player) => {
                    player.set_master(inner.master);
                    player.set_monitor_gain(headphone);
                    player.set_mic_gain(gain);
                    player.set_mic_boost(boost);
                    // One line with what actually opened - the panel has no way to log
                    // to a console in release, and "which device did it pick?" is the
                    // first question of every bug report.
                    eprintln!(
                        "[soundboard] cable {:?}, monitor {:?}, mic {:?}",
                        player.cable_info(),
                        player.monitor_info(),
                        player.mic_info(),
                    );
                    inner.player = Some(Arc::new(Mutex::new(player)));
                    inner.error = None;
                    Ok(())
                }
                Err(err) => {
                    inner.error = Some(err.clone());
                    Err(err)
                }
            };
            (result, remembered)
        };
        // Outside the lock: `persist` takes it again (and `parking_lot::Mutex` is
        // not re-entrant).
        if remembered {
            self.persist();
        }
        result
    }

    /// Closes and re-opens the streams. Used by every control that changes the
    /// shape of the audio graph (devices, passthrough): the rings belong to the
    /// streams, so they cannot be rewired underneath a running callback.
    fn reopen(&self) -> Result<(), String> {
        {
            let mut inner = self.inner.lock();
            inner.player = None;
            // The decoded PCM belongs to the old stream's sample rate.
            inner.loaded.clear();
            inner.loaded_bytes = 0;
        }
        self.open()
    }

    /// Re-opens the streams on other devices. The library and the master survive,
    /// the decoded PCM does not (it belongs to the old stream's sample rate).
    pub fn set_devices(&self, cable: String, monitor: String) -> Result<(), String> {
        {
            let mut inner = self.inner.lock();
            inner.cable = cable;
            inner.monitor = monitor;
        }
        self.persist();
        self.reopen()
    }

    /// Turns "microphone through the panel" on or off.
    ///
    /// The streams are re-opened, so this is not free - but it is the only way to
    /// add or remove the microphone ring without locking the audio callback, and
    /// the microphone stream itself should be opened and closed with it (a capture
    /// stream that stays open keeps the recording LED on).
    pub fn set_passthrough(&self, enabled: bool) -> Result<(), String> {
        {
            let mut inner = self.inner.lock();
            inner.passthrough = enabled;
        }
        let result = match self.reopen() {
            Ok(()) => Ok(()),
            Err(err) => {
                // The streams could not be re-opened at all: put the switch back so
                // the UI never claims a mode the audio graph is not in.
                self.inner.lock().passthrough = !enabled;
                Err(err)
            }
        };
        self.persist();
        result
    }

    /// Changes the passthrough microphone; re-opens when it is already playing.
    pub fn set_mic(&self, device: String) -> Result<(), String> {
        let passthrough = {
            let mut inner = self.inner.lock();
            inner.mic = device;
            inner.passthrough
        };
        let result = if passthrough {
            self.reopen()
        } else {
            Ok(())
        };
        self.persist();
        result
    }

    /// Which of the microphone's channels feed the cable (`stereo`, `left`, `right`
    /// or `mix`).
    ///
    /// Re-opens like `set_mic`: the mapping lives inside the capture callback, and a
    /// capture stream cannot be rewired while it runs. An unknown value is not an
    /// error (it means `stereo`): the picker is rebuilt from `status()`, and a stale
    /// string in `soundboard.json` must never leave the panel mute.
    pub fn set_mic_channels(&self, value: &str) -> Result<(), String> {
        let passthrough = {
            let mut inner = self.inner.lock();
            inner.mic_channels = InputChannelMode::parse(value);
            inner.passthrough
        };
        let result = if passthrough {
            self.reopen()
        } else {
            Ok(())
        };
        self.persist();
        result
    }

    /// Microphone level - live, no re-open (the gain lives in the mixer).
    pub fn set_mic_gain(&self, value: f32) {
        {
            let mut inner = self.inner.lock();
            inner.mic_gain = value.clamp(0.0, 2.0);
            let gain = inner.mic_gain;
            let player = inner.player.clone();
            if let Some(player) = player {
                player.lock().set_mic_gain(gain);
            }
        }
        self.persist();
    }

    /// Microphone trim in dB - the "Mic gain" slider, the panel's answer to a
    /// microphone that is simply too quiet.
    ///
    /// Live like the level (the ramp lives in the mixer, so no stream is re-opened),
    /// and clamped to the range the DSP chain's `Gain` effect offers. A `NaN` from a
    /// broken page falls back to 0 dB instead of silencing the voice.
    pub fn set_mic_boost(&self, value: f32) {
        {
            let mut inner = self.inner.lock();
            inner.mic_boost = if value.is_finite() {
                value.clamp(player::MIC_BOOST_MIN_DB, player::MIC_BOOST_MAX_DB)
            } else {
                0.0
            };
            let boost = inner.mic_boost;
            let player = inner.player.clone();
            if let Some(player) = player {
                player.lock().set_mic_boost(boost);
            }
        }
        self.persist();
    }

    pub fn routing(&self) -> Routing {
        self.inner.lock().routing.clone()
    }

    pub fn entries(&self) -> Vec<library::SoundEntry> {
        self.inner.lock().entries.clone()
    }

    /// Adds every sound in `folder` to the library - the "I have a folder full of
    /// memes" path. Existing entries are kept and duplicates are ignored, so
    /// scanning the same folder twice changes nothing.
    pub fn scan(&self, folder: &str) -> Result<Vec<library::SoundEntry>, String> {
        let paths = library::scan(Path::new(folder))?;
        self.inner.lock().folder = folder.to_string();
        Ok(self.add_sounds(
            paths
                .iter()
                .map(|path| path.to_string_lossy().into_owned())
                .collect(),
        ))
    }

    /// Adds the files the user picked (deduplicated by path) and keeps the list in
    /// `%LOCALAPPDATA%\kenku\soundboard.json`.
    ///
    /// Ids are positions and appending never shifts an existing one, so adding a
    /// sound does not interrupt whatever is playing.
    pub fn add_sounds(&self, paths: Vec<String>) -> Vec<library::SoundEntry> {
        {
            let mut inner = self.inner.lock();
            let incoming = paths.into_iter().filter(|path| {
                let candidate = Path::new(path);
                // A UNC path would make Windows authenticate against a server just
                // because a sound is in the list (SECURITY-AUDIT.md, S-5).
                library::is_audio(candidate) && library::is_local(candidate) && candidate.is_file()
            });
            // Merge into the path list first, then append only the tail: the
            // entries before it keep their ids.
            let mut merged: Vec<String> = inner
                .entries
                .iter()
                .map(|entry| entry.path.clone())
                .collect();
            library::merge(&mut merged, incoming);
            let added = merged.split_off(inner.entries.len());
            for path in added {
                let id = inner.entries.len() as u32;
                inner.entries.push(library::entry(id, Path::new(&path), None));
            }
        }
        self.persist();
        self.entries()
    }

    /// Removes one sound. Ids are positions, so everything after it shifts: the
    /// player's copy is reset and whatever was loaded stops.
    pub fn remove_sound(&self, id: u32) -> Result<(), String> {
        {
            let mut inner = self.inner.lock();
            if id as usize >= inner.entries.len() {
                return Err(format!("unknown sound #{id}"));
            }
            inner.entries.remove(id as usize);
            for (index, entry) in inner.entries.iter_mut().enumerate() {
                entry.id = index as u32;
            }
            let player = inner.player.clone();
            inner.loaded.clear();
            inner.loaded_bytes = 0;
            if let Some(player) = player {
                player.lock().reset();
            }
        }
        self.persist();
        Ok(())
    }

    /// Decodes (once) and plays one library entry.
    ///
    /// The decode happens **without** holding the lock: a first click costs a few
    /// dozen milliseconds and the status polling must not stall behind it.
    /// Binds (or clears, with `None`) a combination for one sound.
    ///
    /// The text is normalized through [`hotkeys::parse`]/[`hotkeys::format`], so
    /// `"shift+ctrl+1"` and `"Ctrl+Shift+1"` are the same binding. A combination
    /// already used by another sound is taken over from it - the popup shows which
    /// one lost it, and the tiles are redrawn from the returned list.
    pub fn set_hotkey(
        &self,
        id: u32,
        combination: Option<String>,
    ) -> Result<Vec<library::SoundEntry>, String> {
        let text = match combination
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            Some(text) => Some(hotkeys::parse(text)?.text()),
            None => None,
        };
        {
            let mut inner = self.inner.lock();
            if id as usize >= inner.entries.len() {
                return Err(format!("unknown sound #{id}"));
            }
            // One combination, one sound: whoever had it loses it.
            if let Some(text) = text.as_deref() {
                for entry in inner.entries.iter_mut() {
                    if entry.id != id && entry.hotkey.as_deref() == Some(text) {
                        entry.hotkey = None;
                    }
                }
            }
            if let Some(entry) = inner.entries.get_mut(id as usize) {
                entry.hotkey = text;
            }
        }
        self.persist();
        Ok(self.entries())
    }

    /// What the hotkey thread should have registered right now.
    ///
    /// A stored combination that no longer parses (hand-edited file, an older rule)
    /// is skipped instead of poisoning the batch.
    pub fn bindings(&self) -> Vec<(u32, hotkeys::Hotkey)> {
        self.inner
            .lock()
            .entries
            .iter()
            .filter_map(|entry| {
                let text = entry.hotkey.as_deref()?;
                let hotkey = hotkeys::parse(text).ok()?;
                Some((entry.id, hotkey))
            })
            .collect()
    }

    ///
    /// The decode happens **without** holding the lock: a first click costs a few
    /// dozen milliseconds and the status polling must not stall behind it.
    pub fn play_track(&self, id: u32) -> Result<(), String> {
        let (path, rate, player, need_load) = {
            let inner = self.inner.lock();
            let entry = inner
                .entries
                .get(id as usize)
                .ok_or_else(|| format!("unknown sound #{id}"))?
                .clone();
            let player = inner.player.clone().ok_or_else(|| NOT_OPEN.to_string())?;
            let rate = player.lock().sample_rate();
            (entry.path, rate, player, !inner.loaded.contains(&id))
        };

        if need_load {
            let pcm = decode::decode_stereo(Path::new(&path), rate)?;
            let bytes = pcm.len() * std::mem::size_of::<f32>();
            // Everything the user has played stays decoded, so a folder of long
            // files would grow until Windows starts swapping. Crossing the budget
            // drops the whole cache - one command, nothing to do on the audio
            // thread - and the sound is decoded again on the next click
            // (SECURITY-AUDIT.md, S-5).
            if self.inner.lock().loaded_bytes + bytes > DECODED_BUDGET_BYTES {
                eprintln!("[soundboard] decoded cache over its budget, dropping it");
                player.lock().reset();
                let mut inner = self.inner.lock();
                inner.loaded.clear();
                inner.loaded_bytes = 0;
            }
            player.lock().add(id, pcm)?;
            let mut inner = self.inner.lock();
            inner.loaded.insert(id);
            inner.loaded_bytes += bytes;
        }
        player.lock().load(id)
    }

    /// Play / pause the current track; a finished track starts over.
    pub fn toggle_track(&self) -> Result<(), String> {
        let player = self
            .inner
            .lock()
            .player
            .clone()
            .ok_or_else(|| NOT_OPEN.to_string())?;
        player.lock().toggle()
    }

    /// Jumps to `position_ms` of the current track.
    pub fn seek_track(&self, position_ms: f32) {
        let player = self.inner.lock().player.clone();
        if let Some(player) = player {
            player.lock().seek(position_ms);
        }
    }

    /// Pause and rewind.
    pub fn stop_track(&self) {
        let player = self.inner.lock().player.clone();
        if let Some(player) = player {
            player.lock().stop();
        }
    }

    pub fn set_master(&self, value: f32) {
        {
            let mut inner = self.inner.lock();
            inner.master = value.clamp(0.0, 2.0);
            if let Some(player) = inner.player.clone() {
                player.lock().set_master(inner.master);
            }
        }
        self.persist();
    }

    /// Headphone volume of the local monitor - live and independent of the cable's
    /// level (`set_master`).
    pub fn set_monitor_gain(&self, value: f32) {
        {
            let mut inner = self.inner.lock();
            inner.monitor_gain = value.clamp(0.0, 2.0);
            let gain = inner.monitor_gain;
            let player = inner.player.clone();
            if let Some(player) = player {
                player.lock().set_monitor_gain(gain);
            }
        }
        self.persist();
    }

    /// Runs the round-trip measurement (a couple of seconds of clicking) and
    /// remembers the result. Runs without the lock held, for the same reason
    /// `play` does.
    pub fn measure(&self) -> Result<Option<f32>, String> {
        let player = self
            .inner
            .lock()
            .player
            .clone()
            .ok_or_else(|| NOT_OPEN.to_string())?;
        let measured = player.lock().measure()?;
        self.inner.lock().latency = measured;
        Ok(measured)
    }

    pub fn status(&self) -> SoundboardStatus {
        let inner = self.inner.lock();
        SoundboardStatus {
            cable: inner.cable.clone(),
            monitor: inner.monitor.clone(),
            folder: inner.folder.clone(),
            running: inner.player.is_some(),
            device: inner
                .player
                .as_ref()
                .map(|player| player.lock().cable_info().clone()),
            monitor_device: inner
                .player
                .as_ref()
                .and_then(|player| player.lock().monitor_info().cloned()),
            master: inner.master,
            monitor_gain: inner.monitor_gain,
            voices: inner
                .player
                .as_ref()
                .map(|player| player.lock().active_voices())
                .unwrap_or(0),
            count: inner.entries.len(),
            track: inner
                .player
                .as_ref()
                .and_then(|player| player.lock().track_state()),
            latency_ms: inner.latency,
            passthrough: inner.passthrough,
            mic: inner.mic.clone(),
            mic_gain: inner.mic_gain,
            mic_boost: inner.mic_boost,
            mic_channels: inner.mic_channels.as_str().to_string(),
            mic_info: inner
                .player
                .as_ref()
                .and_then(|player| player.lock().mic_info().cloned()),
            mic_error: inner
                .player
                .as_ref()
                .and_then(|player| player.lock().mic_error().map(str::to_string)),
            mic_xruns: inner
                .player
                .as_ref()
                .map(|player| player.lock().mic_xruns())
                .unwrap_or(0),
            mic_slips: inner
                .player
                .as_ref()
                .map(|player| player.lock().mic_slips())
                .unwrap_or(0),
            error: inner.error.clone(),
        }
    }
}

impl Default for Soundboard {
    fn default() -> Self {
        Self::new()
    }
}

/// The output the streams really open, given what the user picked.
///
/// A saved cable that is still plugged in wins - that is the panel's own choice and
/// the reason it no longer depends on the DSP window being configured. Everything
/// else falls back, in this order:
///
/// 1. "automatic" (`requested` empty),
/// 2. a saved cable that is gone (unplugged, renamed in the Windows sound settings,
///    the file copied from another machine),
///
/// to the first virtual output the machine has, and finally to an empty name - which
/// [`player::Player::open`] reads as "the system default output", so the panel still
/// plays through the speakers instead of going silent. `""` is also what the UI shows
/// as "automatic".
fn choose_cable(requested: &str, outputs: &[device::DeviceInfo]) -> String {
    if !requested.trim().is_empty() && outputs.iter().any(|entry| entry.name == requested) {
        return requested.to_string();
    }
    outputs
        .iter()
        .find(|entry| entry.is_virtual)
        .map(|entry| entry.name.clone())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One entry of a fabricated device list: only the fields `choose_cable` reads
    /// are filled, because enumerating real endpoints is not something a test may
    /// depend on.
    fn output(name: &str, is_virtual: bool) -> device::DeviceInfo {
        device::DeviceInfo {
            name: name.to_string(),
            is_default: false,
            is_virtual,
            id: String::new(),
            channels: 2,
            sample_rate: 48_000,
            sample_format: "f32".to_string(),
            driver: None,
            interface: String::new(),
            device_type: String::new(),
        }
    }

    /// The panel is independent of the DSP window: with nothing configured it picks a
    /// cable itself, and a cable that is gone is replaced rather than left silent.
    #[test]
    fn choose_cable_is_independent_of_the_dsp_window() {
        let outputs = vec![
            output("Динамики (Realtek(R) Audio)", false),
            output("CABLE Input (VB-Audio Virtual Cable)", true),
        ];

        // Nothing saved ("automatic"): the machine's cable, not the speakers.
        assert_eq!(
            choose_cable("", &outputs),
            "CABLE Input (VB-Audio Virtual Cable)"
        );
        // A saved cable that is still there is kept, even a non-virtual one.
        assert_eq!(
            choose_cable("Динамики (Realtek(R) Audio)", &outputs),
            "Динамики (Realtek(R) Audio)"
        );
        // Unplugged since the last run: fall back instead of failing to open.
        assert_eq!(
            choose_cable("CABLE Input (VB-Audio Cable A)", &outputs),
            "CABLE Input (VB-Audio Virtual Cable)"
        );

        // No cable at all: an empty name, which the player reads as "system default".
        let speakers_only = vec![output("Динамики (Realtek(R) Audio)", false)];
        assert_eq!(choose_cable("", &speakers_only), "");
        assert_eq!(choose_cable("CABLE Input (gone)", &speakers_only), "");
    }
}
