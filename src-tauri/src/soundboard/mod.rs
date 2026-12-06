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
pub mod library;
pub mod player;
pub mod settings;

// The device list and the MMCSS helpers are the *same files* the voice changer
// uses: included through `#[path]` so the two can never drift apart, and so the
// panel does not have to link the whole `kenku_lib` (VST host, denoisers, 5 MB of
// model weights) just to enumerate endpoints.
#[path = "../audio/device.rs"]
#[allow(dead_code)] // shared with `audio/mod.rs`; the panel needs the list only
pub mod device;
#[path = "../audio/rt.rs"]
#[allow(dead_code)] // shared with `audio/engine.rs`; the panel uses MMCSS only
pub mod rt;

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use parking_lot::Mutex;
use serde::Serialize;

use crate::routing::Routing;

/// What the panel shows in its status card.
#[derive(Debug, Clone, Serialize)]
pub struct SoundboardStatus {
    /// Cable the sounds are written to (empty = the system default output).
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
    /// Median round trip of the last measurement, milliseconds.
    pub latency_ms: Option<f32>,
    /// Microphone passthrough is switched on.
    pub passthrough: bool,
    /// Microphone the passthrough captures (empty = system default).
    pub mic: String,
    pub mic_gain: f32,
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
    /// What the DSP window last wrote to `routing.json`.
    routing: Routing,
    /// Effective devices: start from the routing file, can be overridden here.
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
    error: Option<String>,
}

pub struct Soundboard {
    inner: Mutex<Inner>,
}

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
        Self {
            inner: Mutex::new(Inner {
                cable: routing.cable.clone(),
                monitor: settings.monitor.clone(),
                folder: settings.folder.clone(),
                routing,
                player: None,
                entries: Vec::new(),
                loaded: HashSet::new(),
                master: settings.master,
                monitor_gain: settings.monitor_gain,
                latency: None,
                passthrough: settings.passthrough,
                mic,
                mic_gain: settings.mic_gain,
                error: None,
            }),
        }
    }

    /// Writes the panel's own knobs to `%LOCALAPPDATA%\kenku\soundboard.json`.
    ///
    /// Called from every setter: the file is a few hundred bytes and the UI already
    /// coalesces slider drags into one call per ~120 ms.
    fn persist(&self) {
        let settings = {
            let inner = self.inner.lock();
            settings::Settings {
                monitor: inner.monitor.clone(),
                master: inner.master,
                monitor_gain: inner.monitor_gain,
                mic: inner.mic.clone(),
                mic_gain: inner.mic_gain,
                passthrough: inner.passthrough,
                folder: inner.folder.clone(),
            }
        };
        settings.save();
    }

    /// Opens the cable stream (and the monitor, if one was picked). Idempotent.
    pub fn open(&self) -> Result<(), String> {
        let mut inner = self.inner.lock();
        if inner.player.is_some() {
            return Ok(());
        }
        let cable = inner.cable.clone();
        let monitor = inner.monitor.clone();
        if cable.trim().is_empty() {
            let message =
                "no virtual output selected - pick the cable in the DSP window or here".to_string();
            inner.error = Some(message.clone());
            return Err(message);
        }
        // Passthrough is built with the player: its ring only exists when the
        // microphone does, which keeps the audio callback lock free.
        let mic = inner.passthrough.then(|| player::MicConfig {
            device: inner.mic.clone(),
        });
        let gain = inner.mic_gain;
        let headphone = inner.monitor_gain;
        match player::Player::open(&cable, &monitor, mic.as_ref()) {
            Ok(mut player) => {
                player.set_master(inner.master);
                player.set_monitor_gain(headphone);
                player.set_mic_gain(gain);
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
        }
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

    pub fn routing(&self) -> Routing {
        self.inner.lock().routing.clone()
    }

    pub fn entries(&self) -> Vec<library::SoundEntry> {
        self.inner.lock().entries.clone()
    }

    /// Replaces the library with whatever `folder` holds. Ids change, so anything
    /// the player already decoded is dropped.
    pub fn scan(&self, folder: &str) -> Result<Vec<library::SoundEntry>, String> {
        let entries = library::scan(Path::new(folder))?;
        let mut inner = self.inner.lock();
        if let Some(player) = inner.player.as_ref() {
            player.lock().reset();
        }
        inner.loaded.clear();
        inner.folder = folder.to_string();
        inner.entries = entries.clone();
        drop(inner);
        self.persist();
        Ok(entries)
    }

    /// Decodes (once) and plays one library entry.
    ///
    /// The decode happens **without** holding the lock: a first click costs a few
    /// dozen milliseconds and the status polling must not stall behind it.
    pub fn play(&self, id: u32) -> Result<(), String> {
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
            player.lock().add(id, pcm)?;
            self.inner.lock().loaded.insert(id);
        }
        player.lock().play(id, 1.0)
    }

    pub fn stop_all(&self) {
        let player = self.inner.lock().player.clone();
        if let Some(player) = player {
            player.lock().stop_all();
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
            latency_ms: inner.latency,
            passthrough: inner.passthrough,
            mic: inner.mic.clone(),
            mic_gain: inner.mic_gain,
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
