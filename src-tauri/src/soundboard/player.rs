//! A minimal real-time player: one output stream per device, decoded PCM mixed
//! inside the audio callback.
//!
//! This is deliberately **not** `audio/engine.rs`. That engine solves a different
//! problem - a microphone in, a jitter buffer between two device clocks, an
//! out-of-process VST stage. A sound panel only needs "samples in, device samples
//! out". The pieces worth having from the engine are copied rather than
//! abstracted, because the two data paths have nothing else in common: the MMCSS
//! registration (`rt::enter_pro_audio`), the sample-format match in the stream
//! setup, and `T::from_sample` for the conversion.
//!
//! Nothing allocates while the stream runs:
//!
//! * decoded sounds are handed over through a command ring (`Command::Add`) and
//!   parked in a fixed slab of `Option<Arc<[f32]>>` (`LIBRARY_SLOTS`);
//! * `MAX_VOICES` voices are preallocated, `Play` just fills a free slot;
//! * a voice holds its own `Arc` clone, so replacing a slot in the library can
//!   never free memory under a playing voice.
//!
//! The output stream is opened once and fed silence when nothing plays (the same
//! trick `fan_out` uses for the monitor): opening a WASAPI stream per sound would
//! cost tens of milliseconds and a click.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    FromSample, Sample, SampleFormat, SizedSample, SupportedBufferSize, SupportedStreamConfig,
};
use rtrb::{Consumer, Producer, RingBuffer};

use super::channels::{self, InputChannelMode};
use super::gain::Ramp;
use super::rt;

/// Range of the panel's microphone trim ("Mic gain"), in dB.
///
/// The same range the DSP chain's `Gain` effect offers, so the two windows can be
/// set to the same number instead of each having its own idea of "loud enough".
pub const MIC_BOOST_MIN_DB: f32 = -24.0;
pub const MIC_BOOST_MAX_DB: f32 = 24.0;

/// Ids the mixer accepts. The panel assigns one id per file; a folder with more
/// than this is truncated by the scanner.
const LIBRARY_SLOTS: usize = 4096;
const COMMAND_CAPACITY: usize = 256;

/// Latency probe: a short tone, sent a few times; the median is reported.
const PROBE_TRIALS: usize = 7;
const PROBE_TONE_MS: u32 = 6;
const PROBE_TONE_HZ: f32 = 1_000.0;
const PROBE_AMPLITUDE: f32 = 0.5;
/// What counts as "the click came back". The cable is silent by construction
/// (nothing else writes to it during a measurement) and the tone is 0.5, so a
/// fifth of that is a very safe gate.
const PROBE_THRESHOLD: f32 = 0.15;
/// Pause between trials: long enough for the previous click to leave both the
/// cable and the capture buffer.
const PROBE_GAP: Duration = Duration::from_millis(120);
/// Before the first trial: the cable's own buffer holds the last ~100 ms of
/// whatever was playing, so a measurement started immediately would "hear" the
/// previous sound instead of the click. Measured on this machine: 500 ms is
/// comfortably more than one buffer.
const PROBE_FLUSH: Duration = Duration::from_millis(500);

/// Passthrough: the microphone is captured on its own clock and played out on the
/// cable's, so the ring between them is kept near a target fill. Three device
/// periods of slack is the usual compromise: less starts to starve, more is
/// audible delay on top of the cable's own buffer.
const MIC_TARGET_PERIODS: usize = 3;
/// Ring size in stereo samples (8192 frames: ~170 ms at 48 kHz). Generous on
/// purpose - the target above is what matters, the rest is headroom for a stalled
/// callback.
const MIC_RING_SAMPLES: usize = 1 << 14;
/// Length of the splice fades when a surplus is dropped or a block is muted.
const MIC_FADE: usize = 64;

/// Everything the UI can ask the mixer to do. Small and `Send`; pushed into a
/// ring buffer the audio callback drains at the top of every block.
#[derive(Debug, Clone)]
pub enum Command {
    /// Forget every loaded sound (a rescan replaced the library).
    Reset,
    /// Hand decoded, interleaved stereo PCM at the stream rate to the mixer.
    Add { id: u32, pcm: Arc<[f32]> },
    /// Make `id` the current track and start it from the beginning.
    Load { id: u32 },
    /// Play / pause the current track (a finished track restarts).
    Toggle,
    /// Move the playhead, in frames of the stream.
    Seek { frame: u64 },
    /// Pause and rewind.
    Stop,
    SetMaster(f32),
    /// Headphone level of the local monitor (independent of `SetMaster`).
    SetMonitor(f32),
    /// Microphone level for the passthrough feed (0.0 ..= 2.0).
    SetMic(f32),
    /// Microphone trim in dB (the panel's "Mic gain"), clamped to
    /// [`MIC_BOOST_MIN_DB`]..=[`MIC_BOOST_MAX_DB`] and ramped by the mixer.
    SetMicBoost(f32),
    /// Emit the measurement tone; its first sample timestamps itself.
    Probe,
}

/// Live position of the current track, shared between the audio callback and the
/// UI.
///
/// Only the cable mixer publishes it: the monitor plays the same track, but its
/// clock drifts from the cable's by a few samples, which is inaudible and would
/// only make the UI jump between two numbers.
#[derive(Default)]
pub struct TransportState {
    id: AtomicU32,
    pos_frames: AtomicU64,
    duration_frames: AtomicU64,
    playing: AtomicBool,
}

/// What the UI shows in the mini-player.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TrackState {
    pub id: u32,
    /// Playhead, milliseconds.
    pub position_ms: f32,
    /// Length of the track, milliseconds (0 when nothing is loaded).
    pub duration_ms: f32,
    pub playing: bool,
}

/// Monotonic nanoseconds since the first call, so both audio callbacks can stamp
/// events on the same clock without a shared lock.
fn now_ns() -> u64 {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// Latency probe state, shared by the render callback (writes the tone) and the
/// capture callback (hears it come back through the cable).
///
/// The measurement is wall-clock, so its resolution is one callback period on
/// each side (~10 ms in shared mode). That is honest and good enough to tell a
/// 15 ms path from a 60 ms one; a per-sample number would need a loopback driver,
/// not an application.
#[derive(Default)]
pub struct Probe {
    armed: AtomicBool,
    written_ns: AtomicU64,
    heard_ns: AtomicU64,
}

impl Probe {
    fn arm(&self) {
        self.written_ns.store(0, Ordering::Relaxed);
        self.heard_ns.store(0, Ordering::Relaxed);
        self.armed.store(true, Ordering::Relaxed);
    }

    fn disarm(&self) {
        self.armed.store(false, Ordering::Relaxed);
    }

    fn is_armed(&self) -> bool {
        self.armed.load(Ordering::Relaxed)
    }

    /// Called by the render callback with the block that carries the first tone
    /// sample.
    fn mark_written(&self) {
        if self.is_armed() && self.written_ns.load(Ordering::Relaxed) == 0 {
            self.written_ns.store(now_ns(), Ordering::Relaxed);
        }
    }

    /// Called by the capture callback with the peak of the block it just got.
    fn mark_heard(&self, peak: f32) {
        if peak > PROBE_THRESHOLD && self.is_armed() && self.heard_ns.load(Ordering::Relaxed) == 0
        {
            self.heard_ns.store(now_ns(), Ordering::Relaxed);
        }
    }

    /// Milliseconds between writing the tone and hearing it, if both happened.
    fn take(&self) -> Option<f32> {
        let written = self.written_ns.load(Ordering::Relaxed);
        let heard = self.heard_ns.load(Ordering::Relaxed);
        (written != 0 && heard > written).then(|| (heard - written) as f32 / 1_000_000.0)
    }
}

/// The one sound the mini-player owns: pausable, seekable, restartable.
struct Transport {
    id: u32,
    pcm: Option<Arc<[f32]>>,
    /// Frame the next block starts at.
    pos: usize,
    playing: bool,
}

impl Transport {
    fn empty() -> Self {
        Self {
            id: 0,
            pcm: None,
            pos: 0,
            playing: false,
        }
    }

    fn frames(&self) -> usize {
        self.pcm.as_ref().map(|pcm| pcm.len() / 2).unwrap_or(0)
    }
}

/// Microphone audio waiting in front of one output stream.
///
/// The microphone and the cable are clocked by two different crystals, so the ring
/// is regulated around a target fill instead of being read blindly: silence is
/// produced when it starves, and a surplus is dropped with a short fade when the
/// microphone runs ahead. Same idea as `push_to_output` in `audio/engine.rs`, seen
/// from the consumer side - without it the two clocks drift apart within a minute
/// and the result is either clicks or a growing delay (§5.9.1 of the report).
struct MicFeed {
    consumer: Consumer<f32>,
    /// Private copy of one block plus the frames being spliced out.
    scratch: Vec<f32>,
    /// Frames to keep buffered before the feed is trusted.
    target: usize,
    primed: bool,
    /// Frames to ramp up at the head of the next block after a splice.
    ramp_in: usize,
    /// Blocks that had to be muted / frames that had to be dropped, for the UI.
    xruns: Arc<AtomicU32>,
    slips: Arc<AtomicU32>,
}

/// Which side of the panel a mixer feeds.
///
/// The two have **separate** volume knobs: `master` is what the other application
/// (Discord, OBS, the game) hears, `monitor_gain` is only what the user hears in
/// their own headphones. That is the difference between "loud for them, pleasant
/// for me" and having both follow one slider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MixerRole {
    Cable,
    Monitor,
}

/// The mixer that runs inside the device callback.
struct Mixer {
    role: MixerRole,
    library: Vec<Option<Arc<[f32]>>>,
    /// The selected sound the mini-player owns (there is exactly one).
    transport: Transport,
    /// Position published to the UI; `None` on the monitor stream.
    state: Option<Arc<TransportState>>,
    /// Level of the sounds on the cable (what the others hear).
    master: f32,
    /// Level of the local monitor (only the cable's counterpart uses it).
    monitor_gain: f32,
    /// `None` on the monitor stream: only the cable output measures latency.
    probe: Option<Arc<Probe>>,
    /// Frames of measurement tone still to render, and the oscillator phase.
    tone_left: usize,
    tone_phase: f32,
    tone_step: f32,
    tone_frames: usize,
    /// Set until the first tone frame is written, so the timestamp is taken once.
    tone_pending: bool,
    /// Microphone passthrough, when the panel owns the microphone.
    mic: Option<MicFeed>,
    /// Level applied to the passthrough feed.
    mic_gain: f32,
    /// The trim from the "Mic gain" slider, ramped sample by sample - the same
    /// algorithm (and the same file) the DSP chain's `Gain` effect uses.
    mic_boost: Ramp,
    /// Sample rate of this stream: the ramp step is per sample, the coefficient is
    /// worked out once per block.
    sample_rate: f32,
    active: Arc<AtomicU32>,
}

impl Mixer {
    fn new(
        rate: u32,
        role: MixerRole,
        state: Option<Arc<TransportState>>,
        probe: Option<Arc<Probe>>,
        active: Arc<AtomicU32>,
    ) -> Self {
        let mut library = Vec::with_capacity(LIBRARY_SLOTS);
        library.resize_with(LIBRARY_SLOTS, || None);
        let tone_frames = ((rate as u64 * PROBE_TONE_MS as u64) / 1000) as usize;
        Self {
            role,
            library,
            transport: Transport::empty(),
            state,
            master: 0.5,
            monitor_gain: 0.5,
            probe,
            tone_left: 0,
            tone_phase: 0.0,
            tone_step: std::f32::consts::TAU * PROBE_TONE_HZ / rate as f32,
            tone_frames: tone_frames.max(1),
            tone_pending: false,
            mic: None,
            mic_gain: 1.0,
            mic_boost: Ramp::from_db(0.0),
            sample_rate: (rate as f32).max(1.0),
            active,
        }
    }

    /// Hands the mixer the microphone ring that belongs to this stream.
    ///
    /// `target` is in frames and should be a few device periods; `xruns`/`slips`
    /// are the counters the UI shows so "the microphone keeps dropping out" is
    /// measurable instead of guesswork.
    fn attach_mic(
        &mut self,
        consumer: Consumer<f32>,
        target: usize,
        xruns: Arc<AtomicU32>,
        slips: Arc<AtomicU32>,
    ) {
        self.mic = Some(MicFeed {
            consumer,
            scratch: Vec::with_capacity((target * 2 + MIC_FADE) * 2),
            target: target.max(1),
            primed: false,
            ramp_in: 0,
            xruns,
            slips,
        });
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Reset => {
                for slot in self.library.iter_mut() {
                    *slot = None;
                }
                self.transport = Transport::empty();
            }
            Command::Add { id, pcm } => {
                if let Some(slot) = self.library.get_mut(id as usize) {
                    *slot = Some(pcm);
                }
            }
            Command::Load { id } => {
                let Some(pcm) = self.library.get(id as usize).and_then(|slot| slot.clone()) else {
                    return;
                };
                self.transport = Transport {
                    id,
                    pcm: Some(pcm),
                    pos: 0,
                    playing: true,
                };
            }
            Command::Toggle => {
                if self.transport.pcm.is_none() {
                    return;
                }
                // A finished track plays again from the top, the way every player
                // in the world behaves.
                if self.transport.pos >= self.transport.frames() {
                    self.transport.pos = 0;
                }
                self.transport.playing = !self.transport.playing;
            }
            Command::Seek { frame } => {
                if self.transport.pcm.is_some() {
                    let last = self.transport.frames().saturating_sub(1);
                    self.transport.pos = (frame as usize).min(last);
                }
            }
            Command::Stop => {
                self.transport.playing = false;
                self.transport.pos = 0;
            }
            Command::SetMaster(value) => self.master = value.clamp(0.0, 2.0),
            Command::SetMonitor(value) => self.monitor_gain = value.clamp(0.0, 2.0),
            Command::SetMic(value) => self.mic_gain = value.clamp(0.0, 2.0),
            Command::SetMicBoost(db) => {
                self.mic_boost
                    .set_db(db.clamp(MIC_BOOST_MIN_DB, MIC_BOOST_MAX_DB), self.sample_rate);
            }
            Command::Probe => {
                if let Some(probe) = self.probe.as_ref() {
                    probe.arm();
                    self.tone_left = self.tone_frames;
                    self.tone_phase = 0.0;
                    self.tone_pending = true;
                }
            }
        }
    }
    /// Fills one device block: every voice is summed, then the measurement tone,
    /// then the sum is clamped (there is no limiter in the panel - the DSP chain
    /// owns that, and it cannot see these samples anyway).
    fn render(&mut self, data: &mut [f32], channels: usize) {
        data.fill(0.0);
        let channels = channels.max(1);
        let frames = data.len() / channels;
        if frames == 0 {
            return;
        }

        let master = self.bus_gain();
        let mut active = 0u32;
        if self.transport.playing {
            if let Some(pcm) = self.transport.pcm.clone() {
                let total = pcm.len() / 2;
                let take = total.saturating_sub(self.transport.pos).min(frames);
                if take > 0 {
                    let start = self.transport.pos * 2;
                    if channels == 1 {
                        for f in 0..take {
                            let left = pcm[start + f * 2];
                            let right = pcm[start + f * 2 + 1];
                            data[f] += (left + right) * 0.5 * master;
                        }
                    } else {
                        for f in 0..take {
                            let base = f * channels;
                            data[base] += pcm[start + f * 2] * master;
                            data[base + 1] += pcm[start + f * 2 + 1] * master;
                        }
                    }
                    self.transport.pos += take;
                }
                if self.transport.pos >= total {
                    // Finished: park at the end, so the UI shows a full timeline and
                    // the play button becomes "play from the top" again.
                    self.transport.playing = false;
                } else {
                    active = 1;
                }
            }
        }

        if self.tone_left > 0 {
            let take = self.tone_left.min(frames);
            for f in 0..take {
                let sample = self.tone_phase.sin() * PROBE_AMPLITUDE;
                self.tone_phase += self.tone_step;
                if self.tone_phase > std::f32::consts::TAU {
                    self.tone_phase -= std::f32::consts::TAU;
                }
                if channels == 1 {
                    data[f] += sample;
                } else {
                    let base = f * channels;
                    data[base] += sample;
                    data[base + 1] += sample;
                }
            }
            if self.tone_pending {
                self.tone_pending = false;
                if let Some(probe) = self.probe.as_ref() {
                    probe.mark_written();
                }
            }
            self.tone_left -= take;
        }

        self.mix_mic(data, channels, frames);

        for sample in data.iter_mut() {
            *sample = sample.clamp(-1.0, 1.0);
        }
        self.active.store(active, Ordering::Relaxed);
        self.publish();
    }

    /// Hands the UI the current position - three relaxed stores per block.
    fn publish(&self) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        state.id.store(self.transport.id, Ordering::Relaxed);
        state
            .pos_frames
            .store(self.transport.pos as u64, Ordering::Relaxed);
        state
            .duration_frames
            .store(self.transport.frames() as u64, Ordering::Relaxed);
        state.playing.store(self.transport.playing, Ordering::Relaxed);
    }

    /// The level the sounds are played at on this side of the panel: the cable
    /// follows `master` (what the others hear), the monitor follows its own
    /// `monitor_gain` (what the user hears in their headphones).
    fn bus_gain(&self) -> f32 {
        match self.role {
            MixerRole::Cable => self.master,
            MixerRole::Monitor => self.monitor_gain,
        }
    }

    /// Adds the microphone feed to the block, keeping its ring near `target`.
    ///
    /// Silence is better than a click: when the microphone is behind (the first
    /// blocks, a stalled callback, a device that just came back) the block is muted
    /// and the feed re-primes; when it is ahead of the cable, the surplus is spliced
    /// out - the tail of this block fades out, the head of the next one ramps in.
    fn mix_mic(&mut self, data: &mut [f32], channels: usize, frames: usize) {
        // The cable gets the microphone at its own level (the others should hear
        // the voice as it is); the monitor follows the headphone knob, so turning
        // the sounds down locally does not leave a loud voice behind.
        let monitor_trim = match self.role {
            MixerRole::Cable => 1.0,
            MixerRole::Monitor => self.monitor_gain,
        };
        let gain = self.mic_gain * monitor_trim;
        // The trim from the "Mic gain" slider, advanced from a local copy: the loop
        // below already borrows `self.mic` mutably, and the result is written back
        // once the block is done.
        let mut boost = self.mic_boost;
        let Some(feed) = self.mic.as_mut() else {
            return;
        };
        if gain <= 0.0 {
            return;
        }

        let fill = feed.consumer.slots() / 2;
        if !feed.primed {
            if fill < feed.target {
                feed.xruns.fetch_add(1, Ordering::Relaxed);
                return;
            }
            feed.primed = true;
        }
        if fill < frames {
            // The microphone fell behind: re-prime instead of clicking.
            feed.primed = false;
            feed.xruns.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // Trim a surplus back to the target, but never more than one block: one
        // splice per callback is enough to keep the level where it belongs.
        let drop = fill.saturating_sub(feed.target).min(frames);
        let want = (frames + drop).min(fill);
        if feed.scratch.len() < want * 2 {
            feed.scratch.resize(want * 2, 0.0);
        }
        let (chunk, _) = feed.consumer.pop_partial_slice(&mut feed.scratch[..want * 2]);
        let got = chunk.len() / 2;
        if got < frames {
            feed.primed = false;
            feed.xruns.fetch_add(1, Ordering::Relaxed);
            return;
        }

        // Ramp in from the splice of the *previous* block first, so the fade pair
        // always straddles the removed frames.
        if feed.ramp_in > 0 {
            let fade = feed.ramp_in.min(frames);
            ramp_head(&mut feed.scratch[..got * 2], fade);
            feed.ramp_in -= fade;
        }
        if drop > 0 {
            fade_tail(&mut feed.scratch[..got * 2], got, MIC_FADE);
            feed.ramp_in = MIC_FADE;
            feed.slips.fetch_add(drop as u32, Ordering::Relaxed);
        }

        // A slider nobody is touching - by far the common case - is one exact factor
        // for the whole block; a moving one is a per-sample ramp (`audio/gain.rs`,
        // the same ramp the DSP chain's `Gain` effect uses). At 0 dB the constant is
        // exactly `1.0`, so the voice goes through untouched.
        let constant = if boost.settled() {
            boost.settle();
            Some(gain * boost.current())
        } else {
            None
        };
        for frame in 0..frames {
            let frame_gain = match constant {
                Some(constant) => constant,
                None => gain * boost.advance(),
            };
            Self::add_mic_frame(data, channels, frame, &feed.scratch, frame_gain);
        }
        self.mic_boost = boost;
    }

    /// Adds one frame of the microphone feed to the block, scaled by `gain`.
    ///
    /// A separate function because the two branches of the trim - constant and
    /// ramping - must write the block in exactly the same way; the mono fold is what
    /// goes wrong when two copies of this drift apart.
    #[inline]
    fn add_mic_frame(data: &mut [f32], channels: usize, frame: usize, scratch: &[f32], gain: f32) {
        let left = scratch[frame * 2] * gain;
        let right = scratch[frame * 2 + 1] * gain;
        if channels == 1 {
            data[frame] += (left + right) * 0.5;
        } else {
            let base = frame * channels;
            data[base] += left;
            data[base + 1] += right;
        }
    }
}

/// Linear fade-out over the last `fade` frames of interleaved stereo data.
fn fade_tail(data: &mut [f32], frames: usize, fade: usize) {
    let fade = fade.min(frames);
    if fade == 0 {
        return;
    }
    for index in 0..fade {
        let frame = frames - fade + index;
        let factor = 1.0 - index as f32 / fade as f32;
        data[frame * 2] *= factor;
        data[frame * 2 + 1] *= factor;
    }
}

/// Linear fade-in over the first `fade` frames of interleaved stereo data.
fn ramp_head(data: &mut [f32], fade: usize) {
    let fade = fade.min(data.len() / 2);
    if fade == 0 {
        return;
    }
    for frame in 0..fade {
        let factor = frame as f32 / fade as f32;
        data[frame * 2] *= factor;
        data[frame * 2 + 1] *= factor;
    }
}

/// One device we write to, plus what the UI needs to explain the stream.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StreamInfo {
    pub device: String,
    pub sample_rate: u32,
    pub channels: u16,
    /// Frames the device asks for in one callback; `0` when the backend cannot
    /// tell (then `period_ms` is `0` too and the UI says "unknown").
    pub period_frames: u32,
    pub period_ms: f32,
}

struct Endpoint {
    info: StreamInfo,
    tx: Producer<Command>,
    _stream: cpal::Stream,
}

/// Microphone passthrough configuration - Soundpad's "microphone through the
/// panel". The panel captures this device and mixes it into the cable next to the
/// sounds, so the other application hears the voice without the DSP window.
///
/// Turning it on is a *re-open*, not a live switch: the ring between the capture
/// and the render callback only exists when the feed does, which keeps the audio
/// callback free of locks and of half-armed state.
#[derive(Debug, Clone)]
pub struct MicConfig {
    /// Capture device name; empty means the system default microphone.
    pub device: String,
    /// Which of that device's channels feed the cable. A mono microphone behind a
    /// stereo endpoint (input 1 of an interface) is only on the left channel, so
    /// `Stereo` would put the voice on one side of the cable.
    pub channels: InputChannelMode,
}

/// The whole player: the cable stream, an optional local monitor stream, the
/// latency probe that listens on the cable's recording side, and - when passthrough
/// is on - the microphone capture feeding both of them.
pub struct Player {
    cable: Endpoint,
    monitor: Option<Endpoint>,
    probe: Arc<Probe>,
    _capture: Option<cpal::Stream>,
    active: Arc<AtomicU32>,
    /// Set when the microphone capture is running.
    mic_info: Option<StreamInfo>,
    /// Why passthrough is not running, when it was asked for but refused.
    mic_error: Option<String>,
    _mic: Option<cpal::Stream>,
    mic_xruns: Arc<AtomicU32>,
    mic_slips: Arc<AtomicU32>,
    /// Position of the current track, published by the cable mixer.
    transport: Arc<TransportState>,
}

impl Player {
    /// Opens the cable stream (and, when `monitor` is a real device, a second
    /// stream for local listening). A monitor that refuses to open is logged and
    /// dropped - it must never keep the panel from sending sounds to the cable.
    ///
    /// When `mic` is given, the microphone is captured and mixed into both output
    /// streams. A microphone that cannot be opened is **not** fatal: the panel
    /// keeps playing sounds and reports why passthrough is off.
    pub fn open(cable: &str, monitor: &str, mic: Option<&MicConfig>) -> Result<Player, String> {
        let host = cpal::default_host();
        let probe = Arc::new(Probe::default());
        let active = Arc::new(AtomicU32::new(0));
        let transport = Arc::new(TransportState::default());
        let mic_xruns = Arc::new(AtomicU32::new(0));
        let mic_slips = Arc::new(AtomicU32::new(0));
        let monitor_wanted = !monitor.is_empty() && monitor != cable;

        // Passthrough is set up first: the capture callback needs the producers and
        // the mixers need the consumers, so both ends exist before either stream
        // does. One ring per destination - every device has its own clock, so each
        // needs its own drift correction (the engine gives every sink a jitter
        // buffer for the same reason).
        let mut mic_producers: Vec<Producer<f32>> = Vec::new();
        let mut cable_feed: Option<Consumer<f32>> = None;
        let mut monitor_feed: Option<Consumer<f32>> = None;
        let mut mic_stream: Option<cpal::Stream> = None;
        let mut mic_info: Option<StreamInfo> = None;
        let mut mic_error: Option<String> = None;

        if let Some(config) = mic {
            // Feeding the cable's own recording side back into the cable is a
            // feedback loop, not a voice.
            let runs_into_itself = !config.device.is_empty()
                && capture_name(&host, cable).as_deref() == Some(config.device.as_str());
            if runs_into_itself {
                mic_error = Some(
                    "that is the cable's own recording side - pick a real microphone"
                        .to_string(),
                );
            } else {
                let (cable_tx, cable_rx) = RingBuffer::<f32>::new(MIC_RING_SAMPLES);
                mic_producers.push(cable_tx);
                cable_feed = Some(cable_rx);
                if monitor_wanted {
                    let (monitor_tx, monitor_rx) = RingBuffer::<f32>::new(MIC_RING_SAMPLES);
                    mic_producers.push(monitor_tx);
                    monitor_feed = Some(monitor_rx);
                }
                match build_mic(&host, &config.device, mic_producers, config.channels) {
                    Ok((stream, info)) => {
                        mic_stream = Some(stream);
                        mic_info = Some(info);
                    }
                    Err(err) => {
                        // The streams were already given consumers; dropping them
                        // here means the mixers run without a microphone instead of
                        // counting a starvation every block.
                        eprintln!("[soundboard] passthrough unavailable: {err}");
                        mic_error = Some(err);
                        cable_feed = None;
                        monitor_feed = None;
                    }
                }
            }
        }

        let cable_endpoint = build_endpoint(
            &host,
            cable,
            MixerRole::Cable,
            // Only the cable publishes the playhead: one clock, no jumping.
            Some(Arc::clone(&transport)),
            Some(Arc::clone(&probe)),
            Arc::clone(&active),
            cable_feed,
            Arc::clone(&mic_xruns),
            Arc::clone(&mic_slips),
        )?;

        let monitor_endpoint = if monitor_wanted {
            match build_endpoint(
                &host,
                monitor,
                MixerRole::Monitor,
                None,
                None,
                Arc::clone(&active),
                monitor_feed,
                Arc::clone(&mic_xruns),
                Arc::clone(&mic_slips),
            ) {
                Ok(endpoint) => Some(endpoint),
                Err(err) => {
                    eprintln!("[soundboard] monitor '{monitor}' unavailable: {err}");
                    None
                }
            }
        } else {
            None
        };

        // The measurement listens on the cable's *recording* side - the device the
        // other application is going to read.
        let capture = capture_name(&host, cable).and_then(|name| {
            match build_capture(&host, &name, Arc::clone(&probe)) {
                Ok(stream) => {
                    eprintln!("[soundboard] latency probe listening on '{name}'");
                    Some(stream)
                }
                Err(err) => {
                    eprintln!("[soundboard] latency probe unavailable: {err}");
                    None
                }
            }
        });

        Ok(Player {
            cable: cable_endpoint,
            monitor: monitor_endpoint,
            probe,
            _capture: capture,
            active,
            mic_info,
            mic_error,
            _mic: mic_stream,
            mic_xruns,
            mic_slips,
            transport,
        })
    }

    /// Microphone capture that is running (only when passthrough is on).
    pub fn mic_info(&self) -> Option<&StreamInfo> {
        self.mic_info.as_ref()
    }

    /// Why passthrough is not running, when it was asked for but could not start.
    pub fn mic_error(&self) -> Option<&str> {
        self.mic_error.as_deref()
    }

    /// Blocks the microphone feed had to mute because it had run dry.
    pub fn mic_xruns(&self) -> u32 {
        self.mic_xruns.load(Ordering::Relaxed)
    }

    /// Frames the drift correction had to drop because the microphone ran ahead.
    pub fn mic_slips(&self) -> u32 {
        self.mic_slips.load(Ordering::Relaxed)
    }

    /// Live level of the passthrough feed (no re-open needed).
    pub fn set_mic_gain(&mut self, value: f32) {
        let _ = self.send(Command::SetMic(value));
    }

    /// Live trim of the passthrough feed, in dB - the same knob the DSP chain's
    /// `Gain` effect offers, for a microphone that is too quiet.
    pub fn set_mic_boost(&mut self, db: f32) {
        let _ = self.send(Command::SetMicBoost(db));
    }

    pub fn cable_info(&self) -> &StreamInfo {
        &self.cable.info
    }

    pub fn monitor_info(&self) -> Option<&StreamInfo> {
        self.monitor.as_ref().map(|endpoint| &endpoint.info)
    }

    pub fn sample_rate(&self) -> u32 {
        self.cable.info.sample_rate
    }

    pub fn active_voices(&self) -> u32 {
        self.active.load(Ordering::Relaxed)
    }

    /// Hands one command to the cable mixer and to the monitor, if there is one.
    /// One place, so the two streams can never drift apart in what they know.
    fn send(&mut self, command: Command) -> Result<(), String> {
        self.cable
            .tx
            .push(command.clone())
            .map_err(|_| "the audio thread stopped accepting commands".to_string())?;
        if let Some(monitor) = self.monitor.as_mut() {
            let _ = monitor.tx.push(command);
        }
        Ok(())
    }

    pub fn reset(&mut self) {
        let _ = self.send(Command::Reset);
    }

    pub fn add(&mut self, id: u32, pcm: Arc<[f32]>) -> Result<(), String> {
        self.send(Command::Add { id, pcm })
    }

    /// Makes `id` the current track and starts it from the beginning.
    pub fn load(&mut self, id: u32) -> Result<(), String> {
        self.send(Command::Load { id })
    }

    /// Play / pause. A finished track restarts from the top.
    pub fn toggle(&mut self) -> Result<(), String> {
        self.send(Command::Toggle)
    }

    /// Moves the playhead; the mixer clamps it to the track length.
    pub fn seek(&mut self, position_ms: f32) {
        let rate = self.cable.info.sample_rate.max(1) as f64;
        let frame = (position_ms.max(0.0) as f64 * rate / 1000.0) as u64;
        let _ = self.send(Command::Seek { frame });
    }

    /// Pause and rewind.
    pub fn stop(&mut self) {
        let _ = self.send(Command::Stop);
    }

    /// The playhead the mini-player shows - published by the cable mixer only.
    pub fn track_state(&self) -> Option<TrackState> {
        let duration = self.transport.duration_frames.load(Ordering::Relaxed);
        if duration == 0 {
            return None;
        }
        let rate = self.cable.info.sample_rate.max(1) as f64;
        let position = self
            .transport
            .pos_frames
            .load(Ordering::Relaxed)
            .min(duration);
        Some(TrackState {
            id: self.transport.id.load(Ordering::Relaxed),
            position_ms: (position as f64 * 1000.0 / rate) as f32,
            duration_ms: (duration as f64 * 1000.0 / rate) as f32,
            playing: self.transport.playing.load(Ordering::Relaxed),
        })
    }

    pub fn set_master(&mut self, value: f32) {
        let _ = self.send(Command::SetMaster(value));
    }

    /// Headphone level of the local monitor, independent of the cable's - that is
    /// how "loud for them, pleasant for me" is possible at all.
    pub fn set_monitor_gain(&mut self, value: f32) {
        let _ = self.send(Command::SetMonitor(value));
    }

    /// Measures the round trip "we wrote the first tone sample -> the cable's
    /// recording side reported it". Median of `PROBE_TRIALS` clicks.
    ///
    /// Returns `Ok(None)` when nothing came back (the other end of the cable is
    /// muted or a different application holds it), and `Err` when there is no
    /// capture endpoint to listen on at all.
    pub fn measure(&mut self) -> Result<Option<f32>, String> {
        if self._capture.is_none() {
            return Err(
                "no recording endpoint to measure on - install VB-CABLE (or pick the virtual output)"
                    .to_string(),
            );
        }
        // The click must be the only thing on the cable while we measure.
        self.stop();
        std::thread::sleep(PROBE_FLUSH);

        let mut results: Vec<f32> = Vec::with_capacity(PROBE_TRIALS);
        for _ in 0..PROBE_TRIALS {
            std::thread::sleep(PROBE_GAP);
            self.send(Command::Probe)?;
            let deadline = Instant::now() + Duration::from_secs(1);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
                if let Some(ms) = self.probe.take() {
                    results.push(ms);
                    break;
                }
            }
        }
        self.probe.disarm();

        if results.is_empty() {
            return Ok(None);
        }
        results.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        Ok(Some(results[results.len() / 2]))
    }
}

/// What a device negotiated: the stream config plus the numbers the UI shows.
struct OutputPlan {
    device: String,
    config: cpal::StreamConfig,
    format: SampleFormat,
    rate: u32,
    channels: u16,
    period_frames: u32,
}

/// 48 kHz is what VB-CABLE is normally configured for and what the DSP pipeline
/// asks for, so both processes end up in the same rate domain.
const PREFERRED_RATE: u32 = 48_000;

fn build_endpoint(
    host: &cpal::Host,
    device_name: &str,
    role: MixerRole,
    state: Option<Arc<TransportState>>,
    probe: Option<Arc<Probe>>,
    active: Arc<AtomicU32>,
    mic: Option<Consumer<f32>>,
    mic_xruns: Arc<AtomicU32>,
    mic_slips: Arc<AtomicU32>,
) -> Result<Endpoint, String> {
    let device = pick_output(host, device_name)?;
    let plan = plan_for(&device)?;
    let (tx, rx) = RingBuffer::<Command>::new(COMMAND_CAPACITY);
    let mut mixer = Mixer::new(plan.rate, role, state, probe, active);
    if let Some(feed) = mic {
        // Three device periods of slack. `period_frames` is 0 only when the
        // backend cannot tell, in which case 10 ms is the shared-mode default and
        // a good enough guess for the target.
        let period = if plan.period_frames > 0 {
            plan.period_frames as usize
        } else {
            480
        };
        mixer.attach_mic(feed, period * MIC_TARGET_PERIODS, mic_xruns, mic_slips);
    }
    let stream = open_output(&device, &plan, mixer, rx)?;
    stream
        .play()
        .map_err(|err| format!("failed to start '{}': {err}", plan.device))?;
    let period_ms = if plan.period_frames > 0 {
        plan.period_frames as f32 * 1000.0 / plan.rate as f32
    } else {
        0.0
    };
    Ok(Endpoint {
        info: StreamInfo {
            device: plan.device,
            sample_rate: plan.rate,
            channels: plan.channels,
            period_frames: plan.period_frames,
            period_ms,
        },
        tx,
        _stream: stream,
    })
}

fn pick_output(host: &cpal::Host, name: &str) -> Result<cpal::Device, String> {
    if name.trim().is_empty() {
        return host
            .default_output_device()
            .ok_or_else(|| "no default output device available".to_string());
    }
    host.output_devices()
        .map_err(|err| format!("failed to enumerate output devices: {err}"))?
        .find(|device| device.to_string() == name)
        .ok_or_else(|| format!("output device '{name}' not found"))
}

fn pick_input(host: &cpal::Host, name: &str) -> Result<cpal::Device, String> {
    if name.trim().is_empty() {
        return host
            .default_input_device()
            .ok_or_else(|| "no default microphone available".to_string());
    }
    host.input_devices()
        .map_err(|err| format!("failed to enumerate input devices: {err}"))?
        .find(|device| device.to_string() == name)
        .ok_or_else(|| format!("microphone '{name}' not found"))
}

/// Opens the passthrough capture: interleaved stereo f32 pushed into every output
/// stream's ring.
///
/// `mode` folds the device's channels into those two (`audio/channels.rs` owns the
/// decision - the DSP window uses the same function).
///
/// The capture is opened at the microphone's own rate; the rate conversion is the
/// cable device's problem (WASAPI shared mode resamples on the render side), which
/// is fine because the voice is a narrowband signal and the resampler is the
/// system's.
fn build_mic(
    host: &cpal::Host,
    name: &str,
    producers: Vec<Producer<f32>>,
    mode: InputChannelMode,
) -> Result<(cpal::Stream, StreamInfo), String> {
    let device = pick_input(host, name)?;
    let supported = device
        .default_input_config()
        .map_err(|err| format!("no usable capture configuration: {err}"))?;
    let config = supported.config();
    let channels = supported.channels() as usize;
    let period_frames = match supported.buffer_size() {
        SupportedBufferSize::Range { min, .. } => *min,
        SupportedBufferSize::Unknown => 0,
    };
    let stream = mic_stream_for(
        &device,
        &config,
        supported.sample_format(),
        channels,
        producers,
        mode,
    )?;
    stream
        .play()
        .map_err(|err| format!("failed to start capture: {err}"))?;

    let rate = supported.sample_rate();
    let info = StreamInfo {
        device: device.to_string(),
        sample_rate: rate,
        channels: supported.channels(),
        period_frames,
        period_ms: if period_frames > 0 {
            period_frames as f32 * 1000.0 / rate as f32
        } else {
            0.0
        },
    };
    Ok((stream, info))
}

fn mic_stream_for(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    device_channels: usize,
    producers: Vec<Producer<f32>>,
    mode: InputChannelMode,
) -> Result<cpal::Stream, String> {
    macro_rules! arm {
        ($sample:ty) => {
            mic_stream::<$sample>(device, config, device_channels, producers, mode)
        };
    }
    let opened = match format {
        SampleFormat::F32 => arm!(f32),
        SampleFormat::F64 => arm!(f64),
        SampleFormat::I8 => arm!(i8),
        SampleFormat::I16 => arm!(i16),
        SampleFormat::I32 => arm!(i32),
        SampleFormat::I64 => arm!(i64),
        SampleFormat::U8 => arm!(u8),
        SampleFormat::U16 => arm!(u16),
        SampleFormat::U32 => arm!(u32),
        SampleFormat::U64 => arm!(u64),
        other => return Err(format!("unsupported capture sample format {other:?}")),
    };
    opened.map_err(|err| err.to_string())
}

/// The capture callback: fold the device's channels into stereo f32 and push the
/// result into every ring.
///
/// The folding is `audio/channels.rs`'s `fold_frame`, the very function the DSP
/// window's capture uses - one definition of "mono microphone on a stereo endpoint",
/// so the two windows can never disagree.
///
/// A full ring means the render side stalled; dropping the block is the only thing
/// a callback may do, and the mixers' drift correction catches up on its own.
fn mic_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    device_channels: usize,
    mut producers: Vec<Producer<f32>>,
    mode: InputChannelMode,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + 'static,
    f32: FromSample<T>,
{
    let mut scratch: Vec<f32> = Vec::with_capacity(16_384);
    let mut boosted = false;
    let device_ch = device_channels.max(1);
    device.build_input_stream::<T, _, _>(
        config.clone(),
        move |data: &[T], _info: &cpal::InputCallbackInfo| {
            if !boosted {
                boosted = true;
                rt::enter_pro_audio();
            }
            let frames = data.len() / device_ch;
            if frames == 0 {
                return;
            }
            let needed = frames * 2;
            if scratch.len() < needed {
                scratch.resize(needed, 0.0);
            }
            for frame in 0..frames {
                let base = frame * device_ch;
                channels::fold_frame(
                    &data[base..base + device_ch],
                    mode,
                    &mut scratch[frame * 2..frame * 2 + 2],
                );
            }
            for producer in producers.iter_mut() {
                let _ = producer.push_partial_slice(&scratch[..needed]);
            }
        },
        move |err: cpal::Error| eprintln!("[soundboard] microphone stream error: {err}"),
        None,
    )
}

/// Preferences: 48 kHz, then f32 (no conversion), then stereo, then the fewest
/// channels - the same order `audio/engine.rs` uses, minus the microphone side.
fn plan_for(device: &cpal::Device) -> Result<OutputPlan, String> {
    let ranges: Vec<cpal::SupportedStreamConfigRange> = device
        .supported_output_configs()
        .map_err(|err| format!("failed to query playback configs: {err}"))?
        .collect();

    let mut best: Option<(u32, cpal::SupportedStreamConfigRange)> = None;
    for range in ranges {
        if PREFERRED_RATE < range.min_sample_rate() || PREFERRED_RATE > range.max_sample_rate() {
            continue;
        }
        let mut score = 0u32;
        score += match range.sample_format() {
            SampleFormat::F32 => 0,
            SampleFormat::I16 => 10,
            _ => 20,
        };
        score += match range.channels() {
            2 => 0,
            1 => 1,
            _ => 5,
        };
        if best.as_ref().map(|(best, _)| score < *best).unwrap_or(true) {
            best = Some((score, range));
        }
    }

    if let Some((_, range)) = best {
        return Ok(plan_from(device, range.with_sample_rate(PREFERRED_RATE)));
    }

    // Fall back to whatever the device wants (a cable pinned to 44.1 kHz).
    let default: SupportedStreamConfig = device
        .default_output_config()
        .map_err(|err| format!("device has no usable output configuration: {err}"))?;
    Ok(plan_from(device, default))
}

fn plan_from(device: &cpal::Device, chosen: SupportedStreamConfig) -> OutputPlan {
    let period_frames = match chosen.buffer_size() {
        SupportedBufferSize::Range { min, .. } => *min,
        SupportedBufferSize::Unknown => 0,
    };
    OutputPlan {
        device: device.to_string(),
        config: chosen.config(),
        format: chosen.sample_format(),
        rate: chosen.sample_rate(),
        channels: chosen.channels(),
        period_frames,
    }
}

fn open_output(
    device: &cpal::Device,
    plan: &OutputPlan,
    mixer: Mixer,
    commands: Consumer<Command>,
) -> Result<cpal::Stream, String> {
    macro_rules! arm {
        ($sample:ty) => {
            output_stream::<$sample>(device, &plan.config, plan.channels as usize, mixer, commands)
        };
    }
    let opened = match plan.format {
        SampleFormat::F32 => arm!(f32),
        SampleFormat::F64 => arm!(f64),
        SampleFormat::I8 => arm!(i8),
        SampleFormat::I16 => arm!(i16),
        SampleFormat::I32 => arm!(i32),
        SampleFormat::I64 => arm!(i64),
        SampleFormat::U8 => arm!(u8),
        SampleFormat::U16 => arm!(u16),
        SampleFormat::U32 => arm!(u32),
        SampleFormat::U64 => arm!(u64),
        other => return Err(format!("unsupported playback sample format {other:?}")),
    };
    opened.map_err(|err| format!("failed to open '{}': {err}", plan.device))
}

fn output_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    channels: usize,
    mut mixer: Mixer,
    mut commands: Consumer<Command>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + 'static,
    T: FromSample<f32>,
{
    let mut scratch: Vec<f32> = Vec::with_capacity(16_384);
    let mut boosted = false;
    device.build_output_stream::<T, _, _>(
        config.clone(),
        move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
            // The callback is the thread that has to meet the deadline, so it is
            // the one that asks for MMCSS (once - registering is permanent).
            if !boosted {
                boosted = true;
                rt::enter_pro_audio();
            }
            while let Ok(command) = commands.pop() {
                mixer.apply(command);
            }
            if scratch.len() < data.len() {
                scratch.resize(data.len(), 0.0);
            }
            let out = &mut scratch[..data.len()];
            mixer.render(out, channels);
            for (dst, src) in data.iter_mut().zip(out.iter()) {
                *dst = T::from_sample(*src);
            }
        },
        move |err: cpal::Error| eprintln!("[soundboard] playback stream error: {err}"),
        None,
    )
}

/// Text between the parentheses of an endpoint name, e.g.
/// `"CABLE Input (VB-Audio Virtual Cable)" -> "VB-Audio Virtual Cable"`.
///
/// Same rule as `device_core` in `audio/engine.rs` - copied because the panel is
/// a separate binary and must not link the whole engine for one string helper.
fn device_core(name: &str) -> Option<&str> {
    let open = name.find('(')?;
    let close = name[open..].find(')')? + open;
    let core = name[open + 1..close].trim();
    (!core.is_empty()).then_some(core)
}

/// The recording endpoint that belongs to a virtual playback endpoint.
///
/// The two halves of a cable are named `<CABLE Input|Динамики> (<driver>)` and
/// `<CABLE Output|Микрофон> (<driver>)`, so the driver description in
/// parentheses is the only part that survives localization.
fn paired_capture(cable: &str, inputs: &[String]) -> Option<String> {
    let core = device_core(cable)?;
    inputs
        .iter()
        .find(|name| name.as_str() != cable && device_core(name) == Some(core))
        .cloned()
}

fn capture_name(host: &cpal::Host, cable: &str) -> Option<String> {
    let inputs: Vec<String> = host
        .input_devices()
        .ok()?
        .map(|device| device.to_string())
        .collect();
    paired_capture(cable, &inputs)
}

fn build_capture(host: &cpal::Host, name: &str, probe: Arc<Probe>) -> Result<cpal::Stream, String> {
    let device = host
        .input_devices()
        .map_err(|err| format!("failed to enumerate input devices: {err}"))?
        .find(|device| device.to_string() == name)
        .ok_or_else(|| format!("capture device '{name}' not found"))?;
    let config = device
        .default_input_config()
        .map_err(|err| format!("'{name}': {err}"))?;
    let stream = input_stream_for(&device, &config.config(), config.sample_format(), probe)?;
    stream
        .play()
        .map_err(|err| format!("'{name}': failed to start capture: {err}"))?;
    Ok(stream)
}

fn input_stream_for(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    format: SampleFormat,
    probe: Arc<Probe>,
) -> Result<cpal::Stream, String> {
    macro_rules! arm {
        ($sample:ty) => {
            input_stream::<$sample>(device, config, probe)
        };
    }
    let opened = match format {
        SampleFormat::F32 => arm!(f32),
        SampleFormat::F64 => arm!(f64),
        SampleFormat::I8 => arm!(i8),
        SampleFormat::I16 => arm!(i16),
        SampleFormat::I32 => arm!(i32),
        SampleFormat::I64 => arm!(i64),
        SampleFormat::U8 => arm!(u8),
        SampleFormat::U16 => arm!(u16),
        SampleFormat::U32 => arm!(u32),
        SampleFormat::U64 => arm!(u64),
        other => return Err(format!("unsupported capture sample format {other:?}")),
    };
    opened.map_err(|err| err.to_string())
}

/// The only thing the capture stream does: report the peak of a block while a
/// measurement is armed. Nothing is stored, so a leftover stream can never leak
/// into anything.
fn input_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    probe: Arc<Probe>,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + 'static,
    f32: FromSample<T>,
{
    device.build_input_stream::<T, _, _>(
        config.clone(),
        move |data: &[T], _info: &cpal::InputCallbackInfo| {
            if !probe.is_armed() {
                return;
            }
            let mut peak = 0.0f32;
            for sample in data {
                let value = f32::from_sample(*sample).abs();
                if value > peak {
                    peak = value;
                }
            }
            probe.mark_heard(peak);
        },
        move |err: cpal::Error| eprintln!("[soundboard] capture stream error: {err}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_core_extracts_the_driver_description() {
        assert_eq!(
            device_core("CABLE Input (VB-Audio Virtual Cable)"),
            Some("VB-Audio Virtual Cable")
        );
        assert_eq!(device_core("Динамики"), None);
    }

    #[test]
    fn paired_capture_ignores_real_hardware() {
        let inputs = vec![
            "Микрофон (fifine Microphone)".to_string(),
            "CABLE Output (VB-Audio Virtual Cable)".to_string(),
        ];
        // Names are localized, so only the driver description can match.
        assert_eq!(
            paired_capture("Динамики (VB-Audio Virtual Cable)", &inputs).as_deref(),
            Some("CABLE Output (VB-Audio Virtual Cable)")
        );
        assert_eq!(paired_capture("Микрофон (fifine Microphone)", &inputs), None);
    }

    /// The transport is what the mini-player drives: it plays, pauses, seeks and
    /// parks at the end - all through the same command ring the UI uses.
    #[test]
    fn transport_plays_pauses_seeks_and_finishes() {
        let active = Arc::new(AtomicU32::new(0));
        let state = Arc::new(TransportState::default());
        let mut mixer = Mixer::new(
            48_000,
            MixerRole::Cable,
            Some(Arc::clone(&state)),
            None,
            active,
        );

        // 8 frames of 0.5, so a 4-frame block is exactly half the track.
        let pcm: Arc<[f32]> = Arc::from(vec![0.5f32; 8 * 2]);
        mixer.apply(Command::Add { id: 3, pcm });
        mixer.apply(Command::SetMaster(1.0));
        mixer.apply(Command::Load { id: 3 });

        let mut block = vec![0.0f32; 4 * 2];
        mixer.render(&mut block, 2);
        assert!(block.iter().all(|sample| (*sample - 0.5).abs() < 1e-6));
        assert_eq!(state.pos_frames.load(Ordering::Relaxed), 4);

        // Pause: the next block is silent and the playhead stays put.
        mixer.apply(Command::Toggle);
        let mut silent = vec![0.0f32; 4 * 2];
        mixer.render(&mut silent, 2);
        assert!(silent.iter().all(|sample| *sample == 0.0));
        assert_eq!(state.pos_frames.load(Ordering::Relaxed), 4);
        assert!(!state.playing.load(Ordering::Relaxed));

        // Seek back to the start and resume: the first block is audible again.
        mixer.apply(Command::Seek { frame: 0 });
        mixer.apply(Command::Toggle);
        mixer.render(&mut block, 2);
        assert!(block.iter().all(|sample| (*sample - 0.5).abs() < 1e-6));

        // Play past the end: the transport parks there and stops.
        let mut rest = vec![0.0f32; 8 * 2];
        mixer.render(&mut rest, 2);
        assert!(!state.playing.load(Ordering::Relaxed), "the track finished");
        assert_eq!(state.pos_frames.load(Ordering::Relaxed), 8);
        assert_eq!(state.duration_frames.load(Ordering::Relaxed), 8);
    }

    /// End to end on real hardware: decode a generated WAV, play it into the
    /// virtual cable and measure the round trip through the cable's recording
    /// side. Opt-in because it opens real endpoints - it shares the same rule as
    /// `tests/real_sinks.rs`:
    ///
    /// ```text
    /// $env:KENKU_TEST_CABLE = 'CABLE Input (VB-Audio Virtual Cable)'
    /// cargo test --bin kenku-soundboard -- --nocapture
    /// ```
    ///
    /// Nothing may be writing to the cable while it runs (start Kenku stopped) and
    /// the cable's recording side must not be muted, otherwise there is no click to
    /// hear and the assertion says so.
    #[test]
    fn plays_a_file_into_the_cable() {
        let Ok(cable) = std::env::var("KENKU_TEST_CABLE") else {
            eprintln!("skipping: set KENKU_TEST_CABLE to a virtual output endpoint name");
            return;
        };

        let wav = std::env::temp_dir().join(format!("kenku-panel-{}.wav", std::process::id()));
        write_test_wav(&wav);

        let mut player = Player::open(&cable, "", None).unwrap_or_else(|err| {
            panic!("could not open '{cable}': {err}");
        });
        let rate = player.sample_rate();
        eprintln!("[test] negotiated stream: {:?}", player.cable_info());
        let pcm = crate::soundboard::decode::decode_stereo(&wav, rate).expect("decode the test wav");
        assert!(!pcm.is_empty(), "the decoder produced no samples");
        std::fs::remove_file(&wav).ok();

        player.add(7, pcm).expect("hand the sound to the mixer");
        player.load(7).expect("start the track");
        std::thread::sleep(Duration::from_millis(150));
        let track = player.track_state().expect("the transport knows the track");
        assert_eq!(track.id, 7);
        assert!(track.playing, "the sound is playing");
        assert!(track.position_ms > 0.0, "the playhead moved");

        let measured = player.measure().expect("measurement");
        eprintln!("[{cable}] measured round trip: {measured:?} ms");
        let measured = measured.expect("the click never came back - is the cable's capture side muted?");
        assert!(
            (1.0..250.0).contains(&measured),
            "implausible round trip: {measured} ms"
        );
    }

    /// The two volume knobs are independent: the monitor ignores the cable's level
    /// and the cable ignores the headphone level. That is the whole point - "loud
    /// for the others, quiet in my ears" would be impossible with one slider.
    #[test]
    fn monitor_gain_is_independent_of_the_cable() {
        let pcm: Arc<[f32]> = Arc::from(vec![0.5f32; 4 * 2]);
        let render = |role: MixerRole, master: f32, monitor: f32| {
            let active = Arc::new(AtomicU32::new(0));
            let mut mixer = Mixer::new(48_000, role, None, None, active);
            mixer.apply(Command::Add {
                id: 1,
                pcm: Arc::clone(&pcm),
            });
            mixer.apply(Command::SetMaster(master));
            mixer.apply(Command::SetMonitor(monitor));
            mixer.apply(Command::Load { id: 1 });
            let mut block = vec![0.0f32; 4 * 2];
            mixer.render(&mut block, 2);
            block[0]
        };

        // Same sound, same commands: only the role decides which knob applies.
        assert!((render(MixerRole::Cable, 1.5, 0.2) - 0.75).abs() < 1e-6);
        assert!((render(MixerRole::Monitor, 1.5, 0.2) - 0.10).abs() < 1e-6);
    }

    /// The passthrough feed: silent until it is primed, the microphone signal
    /// afterwards, and a counted re-prime when it runs dry.
    #[test]
    fn mic_feed_primes_starves_and_recovers() {
        let active = Arc::new(AtomicU32::new(0));
        let xruns = Arc::new(AtomicU32::new(0));
        let slips = Arc::new(AtomicU32::new(0));
        let (mut tx, rx) = RingBuffer::<f32>::new(4096);

        let mut mixer = Mixer::new(48_000, MixerRole::Cable, None, None, active);
        mixer.attach_mic(rx, 480, Arc::clone(&xruns), Arc::clone(&slips));

        let mut block = vec![0.0f32; 240 * 2];

        // Nothing buffered: the block stays silent and the starve is counted.
        mixer.render(&mut block, 2);
        assert!(block.iter().all(|sample| *sample == 0.0));
        assert_eq!(xruns.load(Ordering::Relaxed), 1);

        // One target worth of audio (10 ms) primes the feed and passes through.
        let prime = vec![0.25f32; 480 * 2];
        let _ = tx.push_partial_slice(&prime);
        mixer.render(&mut block, 2);
        assert!(block.iter().all(|sample| (*sample - 0.25).abs() < 1e-6));

        // The next block still had exactly one block left in the ring.
        mixer.render(&mut block, 2);
        assert!(block.iter().all(|sample| (*sample - 0.25).abs() < 1e-6));

        // Run dry: muted again, and the counter says so.
        mixer.render(&mut block, 2);
        assert!(block.iter().all(|sample| *sample == 0.0));
        assert_eq!(xruns.load(Ordering::Relaxed), 2);
    }

    /// The "Mic gain" trim: +12 dB is a factor of ~4 on the voice that reaches the
    /// cable, applied as a ramp, and 0 dB (the default) is bit-exact.
    #[test]
    fn mic_boost_scales_the_passthrough() {
        let quiet = 0.05f32;
        let active = Arc::new(AtomicU32::new(0));
        let xruns = Arc::new(AtomicU32::new(0));
        let slips = Arc::new(AtomicU32::new(0));
        let (mut tx, rx) = RingBuffer::<f32>::new(8192);
        let mut mixer = Mixer::new(48_000, MixerRole::Cable, None, None, active);
        mixer.attach_mic(rx, 480, Arc::clone(&xruns), Arc::clone(&slips));

        // Prime the feed: the target is one period, so this is enough to pass audio.
        let _ = tx.push_partial_slice(&vec![quiet; 480 * 4]);

        // 0 dB - a fresh install, and every file written before the trim existed -
        // must be bit-exact, not "very close".
        let mut block = vec![0.0f32; 240 * 2];
        mixer.render(&mut block, 2);
        assert!(
            block.iter().all(|sample| (*sample - quiet).abs() < 1e-6),
            "0 dB coloured the voice"
        );

        // +12 dB: the first block is still near the old level (the ramp), and after
        // ~100 ms it is four times as loud. The middle of the block is the sample
        // under test: the first frames may carry the drift correction's fade-in.
        mixer.apply(Command::SetMicBoost(12.0));
        let mut last = vec![0.0f32; 240 * 2];
        let top_up = vec![quiet; 240 * 2];
        let middle = 120 * 2;
        let _ = tx.push_partial_slice(&top_up);
        mixer.render(&mut last, 2);
        assert!(
            last[middle] > quiet * 1.1 && last[middle] < quiet * 2.0,
            "the boost did not ramp ({} of the way to 4x)",
            last[middle] / quiet
        );
        for _ in 0..20 {
            let _ = tx.push_partial_slice(&top_up);
            mixer.render(&mut last, 2);
        }
        let expected = quiet * 3.9810; // 10^(12/20)
        assert!(
            (last[middle] - expected).abs() < expected * 0.03,
            "+12 dB gave {} instead of {expected}",
            last[middle]
        );

        // The range is the DSP chain's, so a silly number cannot blow the cable up:
        // +100 dB lands on +24 dB (15.85x), not on 100000x.
        mixer.apply(Command::SetMicBoost(100.0));
        for _ in 0..20 {
            let _ = tx.push_partial_slice(&top_up);
            mixer.render(&mut last, 2);
        }
        let ceiling = quiet * 15.8489; // 10^(24/20)
        assert!(
            (last[middle] - ceiling).abs() < ceiling * 0.03,
            "+100 dB was not clamped to +24 dB: {}",
            last[middle]
        );
    }

    /// The mono fold has to see the trim too: a mono cable endpoint gets the same
    /// voice, not the un-boosted average.
    #[test]
    fn mic_boost_reaches_a_mono_endpoint() {
        let active = Arc::new(AtomicU32::new(0));
        let xruns = Arc::new(AtomicU32::new(0));
        let slips = Arc::new(AtomicU32::new(0));
        let (mut tx, rx) = RingBuffer::<f32>::new(8192);
        let mut mixer = Mixer::new(48_000, MixerRole::Cable, None, None, active);
        mixer.attach_mic(rx, 480, Arc::clone(&xruns), Arc::clone(&slips));
        mixer.apply(Command::SetMicBoost(6.0));

        // Both channels at 0.1: the mono fold averages them, the trim doubles that.
        let mut block = vec![0.0f32; 240];
        let top_up = vec![0.1f32; 240 * 2];
        let _ = tx.push_partial_slice(&vec![0.1f32; 480 * 4]);
        // The ramp takes 20 ms; run until it has arrived.
        for _ in 0..20 {
            let _ = tx.push_partial_slice(&top_up);
            mixer.render(&mut block, 1);
        }
        assert!(
            (block[120] - 0.1 * 1.9953).abs() < 0.01,
            "the mono fold missed the trim: {}",
            block[120]
        );
    }

    /// A microphone that runs ahead of the cable is trimmed back to the target -
    /// otherwise the delay would grow by a few samples every second.
    #[test]
    fn mic_feed_sheds_a_surplus() {
        let active = Arc::new(AtomicU32::new(0));
        let xruns = Arc::new(AtomicU32::new(0));
        let slips = Arc::new(AtomicU32::new(0));
        let (mut tx, rx) = RingBuffer::<f32>::new(8192);

        let mut mixer = Mixer::new(48_000, MixerRole::Cable, None, None, active);
        mixer.attach_mic(rx, 480, Arc::clone(&xruns), Arc::clone(&slips));

        // Twice the target: one block is played, the surplus is dropped.
        let bulk = vec![0.5f32; 960 * 2];
        let _ = tx.push_partial_slice(&bulk);

        let mut block = vec![0.0f32; 240 * 2];
        mixer.render(&mut block, 2);

        assert!(slips.load(Ordering::Relaxed) > 0, "the surplus is dropped");
        assert!(
            block.iter().any(|sample| sample.abs() > 0.0),
            "the microphone still reaches the output"
        );
        assert_eq!(xruns.load(Ordering::Relaxed), 0, "nothing starved");
    }

    /// Passthrough on real hardware: the microphone opens, its feed is wired into
    /// the cable, and it does not starve every block.
    ///
    /// ```text
    /// $env:KENKU_TEST_CABLE = 'CABLE Input (VB-Audio Virtual Cable)'
    /// $env:KENKU_TEST_INPUT = 'Микрофон (fifine Microphone)'
    /// cargo test --bin kenku-soundboard passthrough -- --nocapture
    /// ```
    #[test]
    fn passthrough_opens_the_microphone() {
        let (Ok(cable), Ok(mic)) = (
            std::env::var("KENKU_TEST_CABLE"),
            std::env::var("KENKU_TEST_INPUT"),
        ) else {
            eprintln!("skipping: set KENKU_TEST_CABLE and KENKU_TEST_INPUT");
            return;
        };

        let config = MicConfig {
            device: mic.clone(),
            // The mapping itself is covered by the unit tests in `audio/channels.rs`;
            // this test is about the stream actually opening and staying fed.
            channels: InputChannelMode::Stereo,
        };
        let player = Player::open(&cable, "", Some(&config)).unwrap_or_else(|err| {
            panic!("could not open '{cable}': {err}");
        });
        let info = player
            .mic_info()
            .unwrap_or_else(|| panic!("passthrough did not start: {:?}", player.mic_error()));
        eprintln!("[{mic}] passthrough stream: {info:?}");

        std::thread::sleep(Duration::from_millis(600));
        eprintln!(
            "xruns {}, slips {}",
            player.mic_xruns(),
            player.mic_slips()
        );
        // A few muted blocks while the ring primes are normal; starving on every
        // block (~60 in 600 ms) would mean the feed never fills at all.
        assert!(
            player.mic_xruns() < 40,
            "the microphone feed starves constantly ({})",
            player.mic_xruns()
        );
    }

    /// A 0.5 s mono 44.0 Hz... 440 Hz tone as a 16-bit PCM WAV. Hand-written on
    /// purpose: the decoder test then covers the container parsing as well.
    fn write_test_wav(path: &std::path::Path) {
        let rate: u32 = 48_000;
        let frames = rate / 2;
        let mut bytes = Vec::with_capacity(44 + frames as usize * 2);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + frames * 2).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes()); // byte rate
        bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
        bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames * 2).to_le_bytes());
        for index in 0..frames {
            let phase = index as f32 / rate as f32 * 440.0 * std::f32::consts::TAU;
            let value = (phase.sin() * 0.5 * i16::MAX as f32) as i16;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        std::fs::write(path, bytes).expect("write the test wav");
    }
}
