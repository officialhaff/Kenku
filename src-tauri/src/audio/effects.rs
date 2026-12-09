//! Built-in DSP effects: the building blocks of the slot chain (`audio/dsp.rs`).
//!
//! Every effect implements [`DspEffect`]: it is handed the **de-interleaved**
//! channels of one block and must leave them in place, at exactly the same
//! length. That 1:1 invariant is what keeps the pipeline free of drift and of
//! channel swaps - feeding an interleaved L/R stream to a mono algorithm (as an
//! earlier version did) or letting an effect eat a few samples per call produces
//! the harsh, garbled audio this module is meant to avoid.
//!
//! An algorithm with a fixed internal frame (the neural denoiser works on 480
//! samples) wraps its own FIFOs so the 1:1 invariant still holds, and effects
//! that need lookahead report it through [`EffectKind::latency_samples`] so the
//! engine can add it to the latency the UI shows.
//!
//! Adding an effect is meant to be mechanical:
//!
//! 1. add a variant to [`EffectKind`],
//! 2. describe its parameters in one of the `*_PARAMS` tables,
//! 3. implement [`DspEffect`] for a small struct,
//! 4. wire it in [`EffectKind::create`] and, if it needs one, its latency.
//!
//! The chain, the UI (sliders are generated from [`ParamSpec`]), presets and the
//! status command then pick the effect up without further changes.
//!
//! Everything here runs on the worker thread, never inside a device callback,
//! so an effect may allocate when its parameters change - but not per block.

use serde::{Deserialize, Serialize};

use biquad::{Biquad, Coefficients, DirectForm2Transposed, ToHertz, Type, Q_BUTTERWORTH_F32};
use freeverb::Freeverb;

use crate::audio::gain::Ramp;

// --- Catalog ---------------------------------------------------------------

/// One knob of an effect: everything the UI needs to draw a slider for it.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ParamSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub default: f32,
    /// Display unit. An empty unit prints a bare number, `"%"` means the value
    /// is a `0..=1` fraction that the UI shows as a percentage.
    pub unit: &'static str,
}

/// A built-in effect that can be placed into a chain slot.
///
/// The serialized form (`snake_case`) is part of the preset files and of the
/// wire protocol, so a variant must keep its name once released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    Gain,
    PitchShift,
    NoiseReduction,
    NoiseReductionDfn,
    Tone,
    Gate,
    Limiter,
    RingMod,
    Echo,
    Reverb,
}

/// Every effect the picker offers, in the order the UI shows them.
pub const ALL_KINDS: &[EffectKind] = &[
    // First: the plain level control is what a quiet microphone needs before
    // anything else, and it is the only effect whose defaults already do
    // something audible on its own.
    EffectKind::Gain,
    EffectKind::PitchShift,
    EffectKind::NoiseReduction,
    EffectKind::NoiseReductionDfn,
    EffectKind::Gate,
    EffectKind::Limiter,
    EffectKind::Tone,
    EffectKind::RingMod,
    EffectKind::Echo,
    EffectKind::Reverb,
];

const GAIN_PARAMS: &[ParamSpec] = &[ParamSpec {
    id: "gain",
    label: "Gain",
    min: -24.0,
    max: 24.0,
    step: 0.5,
    // The reason the effect exists: a microphone that is too quiet. +6 dB is the
    // "twice as loud" a user reaches for first, and it is still safe for a voice
    // that peaks around -12 dBFS.
    default: 6.0,
    unit: "dB",
}];

const PITCH_PARAMS: &[ParamSpec] = &[ParamSpec {
    id: "semitones",
    label: "Pitch",
    min: -12.0,
    max: 12.0,
    step: 1.0,
    // A slot the user picked on purpose should do something: -4 st is the
    // classic "deeper voice" setting and is audible right away.
    default: -4.0,
    unit: "st",
}];

const DENOISE_PARAMS: &[ParamSpec] = &[ParamSpec {
    id: "amount",
    label: "Reduction",
    min: 0.0,
    max: 1.0,
    step: 0.01,
    default: 0.6,
    unit: "%",
}];

/// DeepFilterNet3 takes the same single knob as RNNoise: how much of the
/// enhanced signal is mixed in. (A "attenuation limit in dB" would be nicer,
/// but `dfn3_rs` does not expose one; the dry/wet mix is what we have.)
const DFN_PARAMS: &[ParamSpec] = DENOISE_PARAMS;

const GATE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        id: "threshold",
        label: "Threshold",
        min: -80.0,
        max: -10.0,
        step: 1.0,
        default: -45.0,
        unit: "dB",
    },
    ParamSpec {
        id: "attack",
        label: "Attack",
        min: 0.5,
        max: 50.0,
        step: 0.5,
        default: 2.0,
        unit: "ms",
    },
    ParamSpec {
        id: "release",
        label: "Release",
        min: 10.0,
        max: 500.0,
        step: 5.0,
        default: 120.0,
        unit: "ms",
    },
];

const LIMITER_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        id: "ceiling",
        label: "Ceiling",
        min: -12.0,
        max: 0.0,
        step: 0.5,
        default: -1.0,
        unit: "dB",
    },
    ParamSpec {
        id: "release",
        label: "Release",
        min: 10.0,
        max: 500.0,
        step: 5.0,
        default: 60.0,
        unit: "ms",
    },
];

const TONE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        id: "low",
        label: "Low · 220 Hz",
        min: -12.0,
        max: 12.0,
        step: 0.5,
        default: 0.0,
        unit: "dB",
    },
    ParamSpec {
        id: "mid",
        label: "Mid · 1.4 kHz",
        min: -12.0,
        max: 12.0,
        step: 0.5,
        default: 0.0,
        unit: "dB",
    },
    ParamSpec {
        id: "high",
        label: "High · 4 kHz",
        min: -12.0,
        max: 12.0,
        step: 0.5,
        default: 0.0,
        unit: "dB",
    },
];

const RING_MOD_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        id: "frequency",
        label: "Frequency",
        min: 20.0,
        max: 1_000.0,
        step: 1.0,
        default: 90.0,
        unit: "Hz",
    },
    ParamSpec {
        id: "mix",
        label: "Mix",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        default: 1.0,
        unit: "%",
    },
];

const ECHO_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        id: "time",
        label: "Time",
        min: 20.0,
        max: 1_000.0,
        step: 5.0,
        default: 250.0,
        unit: "ms",
    },
    ParamSpec {
        id: "feedback",
        label: "Feedback",
        min: 0.0,
        max: 0.9,
        step: 0.01,
        default: 0.35,
        unit: "%",
    },
    ParamSpec {
        id: "mix",
        label: "Mix",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        default: 0.35,
        unit: "%",
    },
];

const REVERB_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        id: "room",
        label: "Room size",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        default: 0.7,
        unit: "%",
    },
    ParamSpec {
        id: "damping",
        label: "Damping",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        default: 0.5,
        unit: "%",
    },
    ParamSpec {
        id: "width",
        label: "Width",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        default: 1.0,
        unit: "%",
    },
    ParamSpec {
        id: "mix",
        label: "Mix",
        min: 0.0,
        max: 1.0,
        step: 0.01,
        default: 0.3,
        unit: "%",
    },
];

impl EffectKind {
    /// Stable identifier: the same string the presets and the UI use.
    pub fn id(self) -> &'static str {
        match self {
            Self::Gain => "gain",
            Self::PitchShift => "pitch_shift",
            Self::NoiseReduction => "noise_reduction",
            Self::NoiseReductionDfn => "noise_reduction_dfn",
            Self::Tone => "tone",
            Self::Gate => "gate",
            Self::Limiter => "limiter",
            Self::RingMod => "ring_mod",
            Self::Echo => "echo",
            Self::Reverb => "reverb",
        }
    }

    /// Parses the identifier the UI sends back.
    pub fn parse(id: &str) -> Option<Self> {
        ALL_KINDS.iter().copied().find(|kind| kind.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Gain => "Gain",
            Self::PitchShift => "Pitch shift",
            Self::NoiseReduction => "Noise reduction",
            Self::NoiseReductionDfn => "Noise reduction · DFN",
            Self::Tone => "Tone · EQ",
            Self::Gate => "Noise gate",
            Self::Limiter => "Limiter",
            Self::RingMod => "Ring mod",
            Self::Echo => "Echo",
            Self::Reverb => "Reverb",
        }
    }

    /// One line the picker shows under the name of the effect.
    pub fn description(self) -> &'static str {
        match self {
            Self::Gain => "Make the microphone louder or quieter",
            Self::PitchShift => "Shift the voice up or down by semitones",
            Self::NoiseReduction => "Neural noise suppression (RNNoise)",
            Self::NoiseReductionDfn => {
                "Strongest suppression (DeepFilterNet3, needs a 48 kHz pipeline)"
            }
            Self::Tone => "Low / mid / high tone control",
            Self::Gate => "Close the silence between phrases",
            Self::Limiter => "Catch peaks so nothing clips",
            Self::RingMod => "Robot / Dalek modulation",
            Self::Echo => "Delay with feedback",
            Self::Reverb => "Room reverb",
        }
    }

    pub fn params(self) -> &'static [ParamSpec] {
        match self {
            Self::Gain => GAIN_PARAMS,
            Self::PitchShift => PITCH_PARAMS,
            Self::NoiseReduction => DENOISE_PARAMS,
            Self::NoiseReductionDfn => DFN_PARAMS,
            Self::Tone => TONE_PARAMS,
            Self::Gate => GATE_PARAMS,
            Self::Limiter => LIMITER_PARAMS,
            Self::RingMod => RING_MOD_PARAMS,
            Self::Echo => ECHO_PARAMS,
            Self::Reverb => REVERB_PARAMS,
        }
    }

    /// Values a fresh slot starts with, indexed like [`Self::params`].
    pub fn defaults(self) -> Vec<f32> {
        self.params().iter().map(|spec| spec.default).collect()
    }

    /// Latency the effect adds, in samples. The engine adds this to the number
    /// the UI shows as "latency".
    pub fn latency_samples(self, sample_rate: u32) -> usize {
        match self {
            // Two crossfaded heads a half window apart, and one frame of
            // lookahead in the neural denoiser.
            Self::PitchShift => PITCH_WINDOW / 2,
            Self::NoiseReduction => Denoiser::FRAME,
            // DeepFilterNet3 only runs at 48 kHz; everywhere else it passes the
            // signal through, so it costs no latency there either.
            Self::NoiseReductionDfn => {
                if sample_rate == DFN_SAMPLE_RATE {
                    DfnDenoiser::DELAY
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    /// The only sample rate this effect works at, when there is one.
    ///
    /// The chain runs at whatever rate the microphone negotiated; an effect that
    /// needs a specific one stays inactive at any other rate and says so in the
    /// UI (`EffectInfo::sample_rate` in `audio/dsp.rs`).
    pub fn required_sample_rate(self) -> Option<u32> {
        match self {
            Self::NoiseReductionDfn => Some(DFN_SAMPLE_RATE),
            _ => None,
        }
    }

    /// Builds the effect with its default parameters.
    pub fn create(self, sample_rate: u32, channels: usize) -> Box<dyn DspEffect> {
        let channels = channels.max(1);
        match self {
            Self::Gain => Box::new(Gain::new(sample_rate)),
            Self::PitchShift => Box::new(PitchShift {
                shifters: (0..channels).map(|_| PitchShifter::new()).collect(),
                semitones: self.defaults()[0],
            }),
            Self::NoiseReduction => Box::new(NoiseReduction {
                denoisers: (0..channels).map(|_| Denoiser::new()).collect(),
                amount: self.defaults()[0],
            }),
            Self::NoiseReductionDfn => Box::new(NoiseReductionDfn::new(
                sample_rate,
                channels,
                self.defaults()[0],
            )),
            Self::Tone => Box::new(Tone::new(sample_rate, channels)),
            Self::Gate => Box::new(Gate::new(sample_rate, channels)),
            Self::Limiter => Box::new(Limiter::new(sample_rate)),
            Self::RingMod => Box::new(RingMod::new(sample_rate)),
            Self::Echo => Box::new(Echo::new(sample_rate, channels)),
            Self::Reverb => Box::new(Reverb::new(sample_rate)),
        }
    }
}

/// One effect instance inside a chain slot.
///
/// `channels` holds one buffer per channel, each **at least** `frames` long; an
/// effect must only touch `[..frames]` and must never change the channel count
/// or the length. Both the number of samples and the channel order are load
/// bearing for the rest of the pipeline.
pub trait DspEffect: Send {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize);

    /// Drops the internal history (the slot was emptied or replaced, or the
    /// chain was switched off and on again).
    fn reset(&mut self);

    /// Applies one parameter by index. The chain clamps the value against
    /// [`ParamSpec`] first, so an effect can trust `min..=max`.
    fn set_param(&mut self, index: usize, value: f32);

    /// Current values, indexed like [`EffectKind::params`].
    fn params(&self) -> Vec<f32>;
}

// --- Gain ------------------------------------------------------------------

/// [`EffectKind::Gain`]: the plain level control the rest of the rack leaves out -
/// for a microphone that is too quiet, or a line-in that is too hot.
///
/// One factor for **all** channels, so the stereo image cannot drift, and a ramp
/// between the old and the new value so dragging the slider does not click - the
/// ramp itself is the one the panel's microphone trim uses
/// ([`crate::audio::gain::Ramp`], so the two windows sound alike). It multiplies, it
/// does not limit: a large boost into a loud voice still wants
/// [`EffectKind::Limiter`] after it, which the picker's description says in one line.
pub struct Gain {
    sample_rate: f32,
    /// What the UI set, in dB. Kept separately so `params()` reports the number it
    /// was given instead of a `log10` of the factor.
    target_db: f32,
    /// The factor the block is multiplied by, and where it is heading.
    factor: Ramp,
}

impl Gain {
    fn new(sample_rate: u32) -> Self {
        let target_db = EffectKind::Gain.defaults()[0];
        Self {
            sample_rate: (sample_rate as f32).max(1.0),
            target_db,
            factor: Ramp::from_db(target_db),
        }
    }
}

impl DspEffect for Gain {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        if frames == 0 || channels.is_empty() {
            return;
        }
        // A knob nobody is touching - by far the common case - is one multiply per
        // block, and at exactly 0 dB not even that: the samples stay bit-exact.
        if self.factor.settled() {
            self.factor.settle();
            let gain = self.factor.current();
            if gain == 1.0 {
                return;
            }
            for buf in channels.iter_mut() {
                for sample in &mut buf[..frames] {
                    *sample *= gain;
                }
            }
            return;
        }

        for frame in 0..frames {
            let gain = self.factor.advance();
            for buf in channels.iter_mut() {
                buf[frame] *= gain;
            }
        }
    }

    /// Nothing to forget: a gain has no tail, so a reset simply jumps to the value
    /// the slot is set to.
    fn reset(&mut self) {
        self.factor.settle();
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index == 0 {
            self.target_db = value;
            self.factor.set_db(value, self.sample_rate);
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.target_db]
    }
}

// --- Pitch shift -----------------------------------------------------------

/// Delay line length in samples. The two read heads need a window long enough
/// to cover a couple of glottal periods; 2048 samples is ~43 ms at 48 kHz and
/// adds ~21 ms of average delay while shifting.
const PITCH_WINDOW: usize = 2048;
/// Resolution of the precomputed crossfade table.
const PITCH_TABLE: usize = 1024;

/// Time-domain pitch shifter (two crossfaded delay-line heads).
///
/// `read(t) = t - phase * WINDOW`, and `phase` advances by `(1 - ratio) / WINDOW`
/// per sample, so the read pointer moves at exactly `ratio` samples per output
/// sample: the pitch changes while the duration stays 1:1. Each head is weighted
/// by `sin^2(pi * phase)` (and `cos^2` for the other), which is 0 exactly where
/// the head wraps around the delay line - the only moment its read position
/// jumps - so the splice is inaudible.
struct PitchShifter {
    /// Mirrored delay line (`2 * PITCH_WINDOW + 4`), so reads never wrap.
    buffer: Vec<f32>,
    /// Write cursor, in `0..PITCH_WINDOW`.
    write: usize,
    /// Crossfade position, in `0.0..1.0`.
    phase: f32,
    /// `sin^2(pi * x)` lookup table.
    window: Vec<f32>,
}

impl PitchShifter {
    fn new() -> Self {
        let window = (0..=PITCH_TABLE)
            .map(|i| {
                let x = i as f32 / PITCH_TABLE as f32;
                let s = (std::f32::consts::PI * x).sin();
                s * s
            })
            .collect();
        Self {
            buffer: vec![0.0; PITCH_WINDOW * 2 + 4],
            write: 0,
            phase: 0.0,
            window,
        }
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.write = 0;
        self.phase = 0.0;
    }

    /// Shifts `buf` in place by `ratio` (2.0 = one octave up).
    fn process(&mut self, buf: &mut [f32], ratio: f32) {
        if buf.is_empty() {
            return;
        }
        let len = PITCH_WINDOW;
        let step = (1.0 - ratio) / len as f32;

        for sample in buf.iter_mut() {
            // Write the new sample to both halves of the mirrored buffer.
            self.buffer[self.write + 1] = *sample;
            self.buffer[self.write + 1 + len] = *sample;

            let phase = self.phase;
            let gain_a = self.window_gain(phase);
            let gain_b = 1.0 - gain_a;

            let delay_a = phase * len as f32;
            let mut phase_b = phase + 0.5;
            if phase_b >= 1.0 {
                phase_b -= 1.0;
            }
            let delay_b = phase_b * len as f32;

            let a = self.read(delay_a);
            let b = self.read(delay_b);
            *sample = a * gain_a + b * gain_b;

            self.write += 1;
            if self.write == len {
                self.write = 0;
            }

            let mut next = phase + step;
            if next >= 1.0 {
                next -= 1.0;
            } else if next < 0.0 {
                next += 1.0;
            }
            self.phase = next;
        }
    }

    /// Crossfade weight for the first head, from the lookup table.
    #[inline]
    fn window_gain(&self, phase: f32) -> f32 {
        let pos = phase * PITCH_TABLE as f32;
        let index = (pos as usize).min(PITCH_TABLE - 1);
        let frac = pos - index as f32;
        let a = self.window[index];
        let b = self.window[index + 1];
        a + (b - a) * frac
    }

    /// Catmull-Rom interpolation `delay` samples behind the write cursor.
    #[inline]
    fn read(&self, delay: f32) -> f32 {
        // `write + 1` is the newest sample; going back `delay` samples stays
        // inside the mirrored buffer, and `-1..=+2` is always in range because
        // of the two guard samples on each side.
        let pos = self.write as f32 + 1.0 + PITCH_WINDOW as f32 - delay;
        let index = pos as usize;
        let frac = pos - index as f32;
        let y0 = self.buffer[index - 1];
        let y1 = self.buffer[index];
        let y2 = self.buffer[index + 1];
        let y3 = self.buffer[index + 2];
        let c0 = y1;
        let c1 = 0.5 * (y2 - y0);
        let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
        let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
        ((c3 * frac + c2) * frac + c1) * frac + c0
    }
}

/// [`EffectKind::PitchShift`]: one time-domain shifter per channel.
pub struct PitchShift {
    shifters: Vec<PitchShifter>,
    semitones: f32,
}

impl DspEffect for PitchShift {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        let ratio = 2f32.powf(self.semitones / 12.0);
        // 0 st is the neutral value: no copies, no comb filtering, bit exact.
        if (ratio - 1.0).abs() < 1e-4 || frames == 0 {
            return;
        }
        for (c, shifter) in self.shifters.iter_mut().take(channels.len()).enumerate() {
            shifter.process(&mut channels[c][..frames], ratio);
        }
    }

    fn reset(&mut self) {
        for shifter in &mut self.shifters {
            shifter.reset();
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index == 0 {
            self.semitones = value;
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.semitones]
    }
}

// --- Noise reduction -------------------------------------------------------

/// `nnnoiseless` works on fixed 480-sample frames and keeps internal history.
///
/// The wrapper keeps the "one input frame in, one output frame out" invariant by
/// buffering both directions in FIFOs and priming the output FIFO with one frame
/// of silence - the same amount of latency the algorithm's lookahead introduces.
struct Denoiser {
    state: Box<nnnoiseless::DenoiseState<'static>>,
    /// Input samples (scaled to the i16 range nnnoiseless expects).
    pending: Vec<f32>,
    pending_pos: usize,
    /// Processed output samples, in [-1, 1].
    ready: Vec<f32>,
    ready_pos: usize,
    frame_in: Vec<f32>,
    frame_out: Vec<f32>,
    /// First produced frame gets a fade-in to hide the model's startup transient.
    fade_in: bool,
}

impl Denoiser {
    const FRAME: usize = nnnoiseless::FRAME_SIZE;

    fn new() -> Self {
        let mut d = Self {
            state: nnnoiseless::DenoiseState::new(),
            pending: Vec::with_capacity(Self::FRAME * 4),
            pending_pos: 0,
            ready: Vec::with_capacity(Self::FRAME * 4),
            ready_pos: 0,
            frame_in: vec![0.0; Self::FRAME],
            frame_out: vec![0.0; Self::FRAME],
            fade_in: true,
        };
        d.reset();
        d
    }

    /// Restarts the neural state and re-primes the output FIFO.
    fn reset(&mut self) {
        self.state = nnnoiseless::DenoiseState::new();
        self.pending.clear();
        self.pending_pos = 0;
        self.ready.clear();
        self.ready_pos = 0;
        // Prime with exactly one frame of silence so the output FIFO can always
        // satisfy a request of any size (see `process`).
        self.ready.resize(Self::FRAME, 0.0);
        self.fade_in = true;
    }

    /// Processes `buf.len()` samples in place. `intensity` is in [0.0, 1.0].
    fn process(&mut self, buf: &mut [f32], intensity: f32) {
        let frames = buf.len();
        if frames == 0 || intensity <= 0.0 {
            return;
        }
        let inv = 1.0 - intensity;
        let scale = 1.0 / 32768.0;

        // 1. Feed the input FIFO (compacting it once per call, not per frame).
        if self.pending_pos > 0 {
            self.pending.drain(..self.pending_pos);
            self.pending_pos = 0;
        }
        self.pending.reserve(frames + Self::FRAME);
        for &s in buf.iter() {
            self.pending.push(s * 32768.0);
        }

        // 2. Process every complete frame, mixing dry and wet with the *same*
        //    temporal alignment (dry and wet of one frame are mixed together,
        //    not dry-of-now with wet-of-480-samples-ago).
        self.ready.reserve(frames + Self::FRAME);
        let mut pos = 0;
        while self.pending.len() - pos >= Self::FRAME {
            self.frame_in
                .copy_from_slice(&self.pending[pos..pos + Self::FRAME]);
            self.state
                .process_frame(&mut self.frame_out, &self.frame_in);

            let fade = self.fade_in;
            for i in 0..Self::FRAME {
                let dry = self.frame_in[i] * scale;
                let wet = self.frame_out[i] * scale;
                let mixed = dry * inv + wet * intensity;
                if fade {
                    // Ramp the very first frame in to avoid a click.
                    self.ready.push(mixed * (i as f32 / Self::FRAME as f32));
                } else {
                    self.ready.push(mixed);
                }
            }
            self.fade_in = false;
            pos += Self::FRAME;
        }
        if pos > 0 {
            self.pending.drain(..pos);
        }

        // 3. Hand out exactly `frames` samples. Because `ready` is primed with a
        //    full frame, it can never run dry here.
        let available = self.ready.len() - self.ready_pos;
        let take = frames.min(available);
        buf[..take].copy_from_slice(&self.ready[self.ready_pos..self.ready_pos + take]);
        for sample in buf[take..].iter_mut() {
            *sample = 0.0;
        }
        self.ready_pos += take;

        // 4. Compact the output FIFO so it cannot grow without bound.
        if self.ready_pos * 2 >= self.ready.len() {
            self.ready.drain(..self.ready_pos);
            self.ready_pos = 0;
        }
    }
}

/// [`EffectKind::NoiseReduction`]: one neural denoiser per channel.
pub struct NoiseReduction {
    denoisers: Vec<Denoiser>,
    amount: f32,
}

impl DspEffect for NoiseReduction {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        if self.amount <= 0.0 || frames == 0 {
            return;
        }
        for (c, denoiser) in self.denoisers.iter_mut().take(channels.len()).enumerate() {
            denoiser.process(&mut channels[c][..frames], self.amount);
        }
    }

    fn reset(&mut self) {
        for denoiser in &mut self.denoisers {
            denoiser.reset();
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index == 0 {
            self.amount = value;
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.amount]
    }
}

// --- Noise reduction: DeepFilterNet3 ---------------------------------------

/// DeepFilterNet3 was trained for, and only works at, 48 kHz: the model has no
/// sample-rate parameter at all, so at any other rate the effect passes the
/// signal through untouched (and `latency_samples` reports 0).
const DFN_SAMPLE_RATE: u32 = 48_000;

/// DeepFilterNet3 behind a FIFO: the model consumes exactly 480-sample frames,
/// while the chain hands it blocks of any size.
///
/// The model's output lags the input by `ALGORITHM_DELAY` (1440 samples, 30 ms),
/// so the dry signal used by the mix has to be delayed by the same amount -
/// otherwise dry and wet would be combined a third of a frame apart and comb
/// filter each other.
struct DfnDenoiser {
    state: dfn3_rs::Denoiser,
    /// Input samples waiting for a full model frame.
    pending: Vec<f32>,
    pending_pos: usize,
    /// Enhanced samples, in [-1, 1], and the dry samples they line up with.
    ready: Vec<f32>,
    ready_pos: usize,
    dry: Vec<f32>,
    dry_pos: usize,
    frame_in: [f32; dfn3_rs::FRAME_SIZE],
    frame_out: [f32; dfn3_rs::FRAME_SIZE],
    /// The very first produced frame is faded in to hide the model's startup.
    fade_in: bool,
}

impl DfnDenoiser {
    const FRAME: usize = dfn3_rs::FRAME_SIZE; // 480 samples = 10 ms at 48 kHz
    const DELAY: usize = dfn3_rs::ALGORITHM_DELAY; // 1440 samples = 30 ms

    fn new() -> Self {
        let mut denoiser = Self {
            state: dfn3_rs::Denoiser::new(),
            pending: Vec::with_capacity(Self::FRAME * 4),
            pending_pos: 0,
            ready: Vec::with_capacity(Self::FRAME * 4),
            ready_pos: 0,
            dry: Vec::with_capacity(Self::DELAY + Self::FRAME * 4),
            dry_pos: 0,
            frame_in: [0.0; Self::FRAME],
            frame_out: [0.0; Self::FRAME],
            fade_in: true,
        };
        denoiser.reset();
        denoiser
    }

    fn reset(&mut self) {
        self.state.reset();
        self.pending.clear();
        self.pending_pos = 0;
        // Prime the output FIFO with one frame of silence and the dry line with
        // the model's latency, so a request of any size can always be satisfied
        // and dry/wet stay aligned from the very first sample.
        self.ready.clear();
        self.ready.resize(Self::FRAME, 0.0);
        self.ready_pos = 0;
        self.dry.clear();
        self.dry.resize(Self::DELAY, 0.0);
        self.dry_pos = 0;
        self.fade_in = true;
    }

    /// Processes `buf.len()` samples in place, mixing dry and wet by `amount`.
    fn process(&mut self, buf: &mut [f32], amount: f32) {
        let frames = buf.len();
        if frames == 0 || amount <= 0.0 {
            return;
        }
        let inv = 1.0 - amount;

        // 1. Feed the input FIFO (compacted once per call, not per frame).
        if self.pending_pos > 0 {
            self.pending.drain(..self.pending_pos);
            self.pending_pos = 0;
        }
        self.pending.reserve(frames + Self::FRAME);
        self.pending.extend_from_slice(buf);

        // 2. Run every complete frame through the model.
        self.ready.reserve(frames + Self::FRAME);
        self.dry.reserve(frames + Self::FRAME);
        let mut pos = 0;
        while self.pending.len() - pos >= Self::FRAME {
            self.frame_in
                .copy_from_slice(&self.pending[pos..pos + Self::FRAME]);
            // A non-finite sample would poison the model's state *and* leak
            // through the dry path of the mix, so it is sanitized in place.
            for sample in self.frame_in.iter_mut() {
                if !sample.is_finite() {
                    *sample = 0.0;
                }
            }
            // `process_frame` works in place: copy in, denoise, copy out.
            self.frame_out.copy_from_slice(&self.frame_in);
            let _lsnr = self.state.process_frame(&mut self.frame_out);

            let fade = self.fade_in;
            for i in 0..Self::FRAME {
                let wet = self.frame_out[i];
                self.ready.push(if fade {
                    // Ramp the very first frame in to avoid a click.
                    wet * (i as f32 / Self::FRAME as f32)
                } else {
                    wet
                });
                self.dry.push(self.frame_in[i]);
            }
            self.fade_in = false;
            pos += Self::FRAME;
        }
        if pos > 0 {
            self.pending.drain(..pos);
        }

        // 3. Hand out exactly `frames` samples, mixing the delayed dry signal in.
        let available = self.ready.len() - self.ready_pos;
        let take = frames.min(available);
        for i in 0..take {
            let wet = self.ready[self.ready_pos + i];
            let dry = self.dry[self.dry_pos + i];
            buf[i] = dry * inv + wet * amount;
        }
        for sample in buf[take..].iter_mut() {
            *sample = 0.0;
        }
        self.ready_pos += take;
        self.dry_pos += take;

        // 4. Compact both FIFOs so they cannot grow without bound.
        if self.ready_pos * 2 >= self.ready.len() {
            self.ready.drain(..self.ready_pos);
            self.ready_pos = 0;
        }
        if self.dry_pos * 2 >= self.dry.len() {
            self.dry.drain(..self.dry_pos);
            self.dry_pos = 0;
        }
    }
}

/// [`EffectKind::NoiseReductionDfn`]: one DeepFilterNet3 instance per channel.
///
/// DeepFilterNet3 only works at 48 kHz, so at any other rate the effect is built
/// inactive and passes the signal through bit-exactly; `dsp_status` carries the
/// running rate so the window can explain why nothing happens.
pub struct NoiseReductionDfn {
    denoisers: Vec<DfnDenoiser>,
    amount: f32,
}

impl NoiseReductionDfn {
    fn new(sample_rate: u32, channels: usize, amount: f32) -> Self {
        Self {
            denoisers: if sample_rate == DFN_SAMPLE_RATE {
                (0..channels).map(|_| DfnDenoiser::new()).collect()
            } else {
                Vec::new()
            },
            amount,
        }
    }
}

impl DspEffect for NoiseReductionDfn {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        // No denoisers means "wrong sample rate": nothing to do, no copies.
        if self.denoisers.is_empty() || self.amount <= 0.0 || frames == 0 {
            return;
        }
        for (c, denoiser) in self.denoisers.iter_mut().take(channels.len()).enumerate() {
            denoiser.process(&mut channels[c][..frames], self.amount);
        }
    }

    fn reset(&mut self) {
        for denoiser in &mut self.denoisers {
            denoiser.reset();
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if index == 0 {
            self.amount = value;
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.amount]
    }
}

// --- Tone control ----------------------------------------------------------

/// One channel of the tone stack: a low shelf, a mid bell and a high shelf.
struct ToneBands {
    low: DirectForm2Transposed<f32>,
    mid: DirectForm2Transposed<f32>,
    high: DirectForm2Transposed<f32>,
}

impl ToneBands {
    fn new(sample_rate: u32, low_db: f32, mid_db: f32, high_db: f32) -> Self {
        let sr = (sample_rate as f32).hz();
        // `from_params` rejects frequencies above Nyquist and a negative Q; the
        // three corners below are far from Nyquist at every rate the pipeline
        // can negotiate, so the fallback is theoretical.
        let build = |kind: Type<f32>, cutoff: f32, q: f32| {
            Coefficients::from_params(kind, sr, cutoff.hz(), q).unwrap_or_else(|_| {
                Coefficients::from_params(Type::LowPass, sr, cutoff.hz(), q).unwrap()
            })
        };
        Self {
            low: DirectForm2Transposed::new(build(
                Type::LowShelf(low_db),
                220.0,
                Q_BUTTERWORTH_F32,
            )),
            mid: DirectForm2Transposed::new(build(Type::PeakingEQ(mid_db), 1_400.0, 0.9)),
            high: DirectForm2Transposed::new(build(
                Type::HighShelf(high_db),
                4_000.0,
                Q_BUTTERWORTH_F32,
            )),
        }
    }

    /// Recomputes the coefficients for new gains, keeping the filter state.
    fn set_gains(&mut self, sample_rate: u32, low_db: f32, mid_db: f32, high_db: f32) {
        let sr = (sample_rate as f32).hz();
        if let Ok(c) = Coefficients::from_params(
            Type::LowShelf(low_db),
            sr,
            220.0f32.hz(),
            Q_BUTTERWORTH_F32,
        ) {
            self.low.update_coefficients(c);
        }
        if let Ok(c) = Coefficients::from_params(Type::PeakingEQ(mid_db), sr, 1_400.0f32.hz(), 0.9) {
            self.mid.update_coefficients(c);
        }
        if let Ok(c) = Coefficients::from_params(
            Type::HighShelf(high_db),
            sr,
            4_000.0f32.hz(),
            Q_BUTTERWORTH_F32,
        ) {
            self.high.update_coefficients(c);
        }
    }

    #[inline]
    fn run(&mut self, sample: f32) -> f32 {
        // Direct form 2 transposed: one state pair per section, best for f32.
        self.low.run(self.mid.run(self.high.run(sample)))
    }
}

/// [`EffectKind::Tone`]: three shelving/bell bands per channel.
pub struct Tone {
    sample_rate: u32,
    bands: Vec<ToneBands>,
    low_db: f32,
    mid_db: f32,
    high_db: f32,
}

impl Tone {
    fn new(sample_rate: u32, channels: usize) -> Self {
        let defaults = EffectKind::Tone.defaults();
        let (low_db, mid_db, high_db) = (defaults[0], defaults[1], defaults[2]);
        Self {
            sample_rate,
            bands: (0..channels)
                .map(|_| ToneBands::new(sample_rate, low_db, mid_db, high_db))
                .collect(),
            low_db,
            mid_db,
            high_db,
        }
    }

    fn is_flat(&self) -> bool {
        self.low_db.abs() < 1e-3 && self.mid_db.abs() < 1e-3 && self.high_db.abs() < 1e-3
    }
}

impl DspEffect for Tone {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        // Flat EQ is a no-op: do not even touch the samples.
        if self.is_flat() || frames == 0 {
            return;
        }
        for (c, bands) in self.bands.iter_mut().take(channels.len()).enumerate() {
            for sample in channels[c][..frames].iter_mut() {
                *sample = bands.run(*sample);
            }
        }
    }

    fn reset(&mut self) {
        for bands in &mut self.bands {
            bands.low.reset_state();
            bands.mid.reset_state();
            bands.high.reset_state();
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.low_db = value,
            1 => self.mid_db = value,
            2 => self.high_db = value,
            _ => return,
        }
        let (low, mid, high) = (self.low_db, self.mid_db, self.high_db);
        for bands in &mut self.bands {
            bands.set_gains(self.sample_rate, low, mid, high);
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.low_db, self.mid_db, self.high_db]
    }
}

// --- Noise gate ------------------------------------------------------------

/// Per-channel envelope and gain of the gate.
struct GateChannel {
    env: f32,
    gain: f32,
}

/// [`EffectKind::Gate`]: a downward expander that closes the silence between
/// phrases. The detector smooths the rectified signal over ~5 ms, which is what
/// keeps the gate from chattering on a voice.
pub struct Gate {
    sample_rate: f32,
    state: Vec<GateChannel>,
    threshold_db: f32,
    attack_ms: f32,
    release_ms: f32,
}

impl Gate {
    fn new(sample_rate: u32, channels: usize) -> Self {
        let defaults = EffectKind::Gate.defaults();
        Self {
            sample_rate: sample_rate as f32,
            state: (0..channels)
                .map(|_| GateChannel {
                    env: 0.0,
                    gain: 0.0,
                })
                .collect(),
            threshold_db: defaults[0],
            attack_ms: defaults[1],
            release_ms: defaults[2],
        }
    }
}

impl DspEffect for Gate {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        if frames == 0 {
            return;
        }
        let det = (-1.0 / (self.sample_rate * 0.005)).exp();
        let attack = (-1.0 / (self.sample_rate * self.attack_ms * 0.001)).exp();
        let release = (-1.0 / (self.sample_rate * self.release_ms * 0.001)).exp();
        let threshold = 10f32.powf(self.threshold_db / 20.0);

        for (c, state) in self.state.iter_mut().take(channels.len()).enumerate() {
            let buf = &mut channels[c][..frames];
            for sample in buf.iter_mut() {
                state.env = state.env * det + (1.0 - det) * sample.abs();
                let target = if state.env > threshold { 1.0 } else { 0.0 };
                let coef = if target > state.gain { attack } else { release };
                state.gain = target + (state.gain - target) * coef;
                *sample *= state.gain;
            }
        }
    }

    fn reset(&mut self) {
        for state in &mut self.state {
            state.env = 0.0;
            state.gain = 0.0;
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.threshold_db = value,
            1 => self.attack_ms = value,
            2 => self.release_ms = value,
            _ => {}
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.threshold_db, self.attack_ms, self.release_ms]
    }
}

// --- Limiter ---------------------------------------------------------------

/// [`EffectKind::Limiter`]: feedback peak limiter with no lookahead, therefore
/// no added latency. Both channels share one gain, so the stereo image does not
/// wander when only one side peaks.
pub struct Limiter {
    sample_rate: f32,
    ceiling_db: f32,
    release_ms: f32,
    gain: f32,
}

impl Limiter {
    fn new(sample_rate: u32) -> Self {
        let defaults = EffectKind::Limiter.defaults();
        Self {
            sample_rate: sample_rate as f32,
            ceiling_db: defaults[0],
            release_ms: defaults[1],
            gain: 1.0,
        }
    }
}

impl DspEffect for Limiter {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        if frames == 0 || channels.is_empty() {
            return;
        }
        let ceiling = 10f32.powf(self.ceiling_db / 20.0);
        let release = (-1.0 / (self.sample_rate * self.release_ms * 0.001)).exp();

        for frame in 0..frames {
            let peak = channels
                .iter()
                .map(|buf| buf[frame].abs())
                .fold(0.0f32, f32::max);
            let target = if peak > ceiling { ceiling / peak } else { 1.0 };
            if target < self.gain {
                self.gain = target; // instant attack
            } else {
                self.gain = target + (self.gain - target) * release;
            }
            for buf in channels.iter_mut() {
                buf[frame] *= self.gain;
            }
        }
    }

    fn reset(&mut self) {
        self.gain = 1.0;
    }

    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.ceiling_db = value,
            1 => self.release_ms = value,
            _ => {}
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.ceiling_db, self.release_ms]
    }
}

// --- Ring modulator --------------------------------------------------------

const TAU: f32 = std::f32::consts::TAU;

/// [`EffectKind::RingMod`]: multiplies the voice by a sine. One phase shared by
/// all channels, so the effect stays mono-compatible (a per-channel phase
/// offset would smear the image).
pub struct RingMod {
    sample_rate: f32,
    frequency: f32,
    mix: f32,
    /// Carrier phase in radians, wrapped by hand (an ever growing `t` loses
    /// precision in `f32` after a few minutes).
    phase: f32,
}

impl RingMod {
    fn new(sample_rate: u32) -> Self {
        let defaults = EffectKind::RingMod.defaults();
        Self {
            sample_rate: sample_rate as f32,
            frequency: defaults[0],
            mix: defaults[1],
            phase: 0.0,
        }
    }
}

impl DspEffect for RingMod {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        if frames == 0 || channels.is_empty() {
            return;
        }
        let step = TAU * self.frequency / self.sample_rate;
        let mix = self.mix;
        let dry = 1.0 - mix;

        for frame in 0..frames {
            let carrier = self.phase.sin();
            self.phase += step;
            if self.phase >= TAU {
                self.phase -= TAU;
            }
            for buf in channels.iter_mut() {
                let x = buf[frame];
                buf[frame] = x * dry + x * carrier * mix;
            }
        }
    }

    fn reset(&mut self) {
        self.phase = 0.0;
    }

    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => self.frequency = value,
            1 => self.mix = value,
            _ => {}
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.frequency, self.mix]
    }
}

// --- Echo ------------------------------------------------------------------

/// One second of delay line plus a couple of guard samples, per channel.
const ECHO_MAX_SECONDS: f32 = 1.05;

/// [`EffectKind::Echo`]: a delay line with feedback and a dry/wet mix. The dry
/// path is untouched, so the effect adds no latency of its own.
pub struct Echo {
    sample_rate: f32,
    time_ms: f32,
    feedback: f32,
    mix: f32,
    lines: Vec<Vec<f32>>,
    write: usize,
    delay: usize,
}

impl Echo {
    fn new(sample_rate: u32, channels: usize) -> Self {
        let defaults = EffectKind::Echo.defaults();
        let length = (sample_rate as f32 * ECHO_MAX_SECONDS).ceil() as usize + 2;
        let mut echo = Self {
            sample_rate: sample_rate as f32,
            time_ms: defaults[0],
            feedback: defaults[1],
            mix: defaults[2],
            lines: (0..channels).map(|_| vec![0.0; length]).collect(),
            write: 0,
            delay: 1,
        };
        echo.update_delay();
        echo
    }

    /// Converts the time parameter into a whole number of samples.
    fn update_delay(&mut self) {
        let length = self.lines.first().map_or(2, |line| line.len());
        let samples = (self.time_ms * 0.001 * self.sample_rate).round() as usize;
        self.delay = samples.clamp(1, length.saturating_sub(1));
    }
}

impl DspEffect for Echo {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        if frames == 0 || self.lines.is_empty() {
            return;
        }
        let length = self.lines[0].len();
        let feedback = self.feedback;
        let mix = self.mix;
        let dry = 1.0 - mix;

        for frame in 0..frames {
            let read_at = (self.write + length - self.delay) % length;
            for (c, line) in self.lines.iter_mut().enumerate() {
                if c >= channels.len() {
                    break;
                }
                let x = channels[c][frame];
                let delayed = line[read_at];
                line[self.write] = x + delayed * feedback;
                channels[c][frame] = x * dry + delayed * mix;
            }
            self.write += 1;
            if self.write >= length {
                self.write = 0;
            }
        }
    }

    fn reset(&mut self) {
        for line in &mut self.lines {
            line.fill(0.0);
        }
        self.write = 0;
    }

    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => {
                self.time_ms = value;
                self.update_delay();
            }
            1 => self.feedback = value,
            2 => self.mix = value,
            _ => {}
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.time_ms, self.feedback, self.mix]
    }
}

// --- Reverb ----------------------------------------------------------------

/// [`EffectKind::Reverb`]: Freeverb (8 combs + 4 allpasses per side).
///
/// The crate's own dry/wet is fixed at 0/1 and the mix is applied here, so the
/// same code path works for a mono bus (the two reverb sides are averaged) and
/// for a stereo one.
pub struct Reverb {
    verb: Freeverb<f32>,
    sample_rate: u32,
    room: f32,
    damping: f32,
    width: f32,
    mix: f32,
}

impl Reverb {
    fn new(sample_rate: u32) -> Self {
        let defaults = EffectKind::Reverb.defaults();
        let mut verb = Freeverb::<f32>::new(sample_rate as usize);
        verb.set_room_size(defaults[0]);
        verb.set_dampening(defaults[1]);
        verb.set_width(defaults[2]);
        verb.set_dry(0.0);
        verb.set_wet(1.0);
        Self {
            verb,
            sample_rate,
            room: defaults[0],
            damping: defaults[1],
            width: defaults[2],
            mix: defaults[3],
        }
    }
}

impl DspEffect for Reverb {
    fn process(&mut self, channels: &mut [Vec<f32>], frames: usize) {
        if frames == 0 || channels.is_empty() {
            return;
        }
        let mix = self.mix;
        let dry = 1.0 - mix;

        if channels.len() == 1 {
            let buf = &mut channels[0][..frames];
            for sample in buf.iter_mut() {
                let x = *sample;
                let (l, r) = self.verb.tick((x, x));
                let wet = (l + r) * 0.5;
                *sample = x * dry + wet * mix;
            }
            return;
        }

        let (head, tail) = channels.split_at_mut(1);
        let left = &mut head[0][..frames];
        let right = &mut tail[0][..frames];
        for i in 0..frames {
            let (dl, dr) = (left[i], right[i]);
            let (wl, wr) = self.verb.tick((dl, dr));
            left[i] = dl * dry + wl * mix;
            right[i] = dr * dry + wr * mix;
        }
    }

    fn reset(&mut self) {
        // Freeverb has no reset of its own; the delay lines are cleared through
        // a fresh instance, which is the only supported way in 0.2.
        self.verb = Freeverb::<f32>::new(self.sample_rate as usize);
        self.verb.set_room_size(self.room);
        self.verb.set_dampening(self.damping);
        self.verb.set_width(self.width);
        self.verb.set_dry(0.0);
        self.verb.set_wet(1.0);
    }

    fn set_param(&mut self, index: usize, value: f32) {
        match index {
            0 => {
                self.room = value;
                self.verb.set_room_size(value);
            }
            1 => {
                self.damping = value;
                self.verb.set_dampening(value);
            }
            2 => {
                self.width = value;
                self.verb.set_width(value);
            }
            3 => self.mix = value,
            _ => {}
        }
    }

    fn params(&self) -> Vec<f32> {
        vec![self.room, self.damping, self.width, self.mix]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(freq: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (TAU * freq * i as f32 / SR as f32).sin() * 0.5)
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|&s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    fn zero_crossing_freq(x: &[f32]) -> f32 {
        let mut crossings = 0usize;
        for w in x.windows(2) {
            if (w[0] < 0.0) != (w[1] < 0.0) {
                crossings += 1;
            }
        }
        crossings as f32 * SR as f32 / (2.0 * x.len() as f32)
    }

    /// Runs an effect over one channel in `block`-sized pieces, exactly like the
    /// worker does, and returns the result.
    fn run_mono(
        kind: EffectKind,
        buf: Vec<f32>,
        params: &[(usize, f32)],
        block: usize,
    ) -> Vec<f32> {
        let mut effect = kind.create(SR, 1);
        for (index, value) in params {
            effect.set_param(*index, *value);
        }
        // What the worker does when it installs a slot: a fresh instance starts at
        // the values it was given, not at its defaults (`DspChain::install`).
        effect.reset();
        let mut out = buf;
        for chunk in out.chunks_mut(block) {
            let frames = chunk.len();
            let mut channels = [chunk.to_vec()];
            effect.process(&mut channels, frames);
            chunk.copy_from_slice(&channels[0][..frames]);
        }
        out
    }

    #[test]
    fn every_kind_has_params_and_a_stable_id() {
        for kind in ALL_KINDS {
            assert_eq!(EffectKind::parse(kind.id()), Some(*kind), "id {}", kind.id());
            // The preset files and the UI both use the serialized name, so it has
            // to be exactly `id()`.
            let json = serde_json::to_value(kind).expect("serializes");
            assert_eq!(
                json,
                serde_json::Value::String(kind.id().to_string()),
                "{} serializes differently than its id",
                kind.id()
            );
            assert!(!kind.params().is_empty(), "{} has no parameters", kind.id());
            assert_eq!(kind.defaults().len(), kind.params().len());
            assert!(!kind.label().is_empty() && !kind.description().is_empty());
            // Every default must sit inside its own range.
            for spec in kind.params() {
                assert!(
                    spec.min <= spec.default && spec.default <= spec.max,
                    "{}: {} default {} is outside {}..={}",
                    kind.id(),
                    spec.id,
                    spec.default,
                    spec.min,
                    spec.max
                );
            }
        }
        assert_eq!(EffectKind::parse("nope"), None);
    }

    /// The point of the effect: the number on the slider is the level change that
    /// comes out, +6 dB being the "twice as loud" people ask for.
    #[test]
    fn gain_in_db_scales_the_signal() {
        let buf = sine(440.0, 4_096);
        let base = rms(&buf);

        let louder = run_mono(EffectKind::Gain, buf.clone(), &[(0, 6.0)], 512);
        let ratio = rms(&louder) / base;
        assert!((ratio - 1.9953).abs() < 0.01, "+6 dB gave a factor of {ratio}");

        let quieter = run_mono(EffectKind::Gain, buf.clone(), &[(0, -6.0)], 512);
        let ratio = rms(&quieter) / base;
        assert!((ratio - 0.5012).abs() < 0.01, "-6 dB gave a factor of {ratio}");
    }

    /// A slot somebody added "just to look" must not colour the voice: 0 dB is a
    /// true bypass, not a multiply by 0.9999.
    #[test]
    fn unity_gain_is_bit_exact() {
        let buf = sine(440.0, 4_096);
        let out = run_mono(EffectKind::Gain, buf.clone(), &[(0, 0.0)], 1);
        assert_eq!(out, buf, "0 dB must leave every sample alone");
    }

    /// A fresh slot is audible right away: +6 dB, like the other effects whose
    /// defaults do something on their own.
    #[test]
    fn a_fresh_gain_slot_lifts_the_voice() {
        assert_eq!(EffectKind::Gain.defaults()[0], 6.0);
        let buf = sine(220.0, 2_048);
        // No parameter set at all - the instance is built with its defaults.
        let mut effect = EffectKind::Gain.create(SR, 1);
        let mut channels = vec![buf.clone()];
        effect.process(&mut channels, buf.len());
        let ratio = rms(&channels[0]) / rms(&buf);
        assert!((ratio - 1.9953).abs() < 0.01, "the default gave {ratio}");
    }

    /// One factor for both channels, whatever their levels are: a per-channel gain
    /// would move the stereo image.
    #[test]
    fn gain_scales_every_channel_alike() {
        let frames = 2_048;
        let left = sine(300.0, frames);
        let right: Vec<f32> = sine(300.0, frames).iter().map(|s| s * 0.4).collect();

        let mut effect = EffectKind::Gain.create(SR, 2);
        effect.set_param(0, 6.0);
        effect.reset();
        let mut channels = vec![left.clone(), right.clone()];
        effect.process(&mut channels, frames);

        let left_ratio = rms(&channels[0]) / rms(&left);
        let right_ratio = rms(&channels[1]) / rms(&right);
        assert!((left_ratio - 1.9953).abs() < 0.01, "left: {left_ratio}");
        assert!((right_ratio - left_ratio).abs() < 1e-3, "left {left_ratio}, right {right_ratio}");
    }

    /// Dragging the slider must not click: a jump from 0 dB to +24 dB arrives over
    /// a few tens of milliseconds, so no single sample steps by the whole jump.
    #[test]
    fn a_gain_jump_is_smoothed() {
        let mut effect = EffectKind::Gain.create(SR, 1);
        effect.set_param(0, 0.0);
        effect.reset();

        effect.set_param(0, 24.0); // 15.85x
        // DC at 0.1, so any step in the factor shows up as a step in the output.
        let frames = 4_800; // 100 ms
        let mut channels = vec![vec![0.1f32; frames]];
        effect.process(&mut channels, frames);
        let out = &channels[0];

        let biggest = out.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0f32, f32::max);
        assert!(
            biggest < 0.05,
            "the jump landed in one sample (step {biggest}), not as a ramp"
        );
        assert!(out[0] < 0.1 * 1.5, "the first block started at the new level");
        assert!(
            *out.last().unwrap() > 0.1 * 15.0,
            "the ramp did not arrive: {} vs {}",
            out.last().unwrap(),
            0.1 * 15.85
        );
    }

    #[test]
    fn pitch_shift_doubles_frequency() {
        let buf = sine(440.0, 48_000);
        // +12 semitones = one octave up.
        let out = run_mono(EffectKind::PitchShift, buf, &[(0, 12.0)], 512);
        // Skip the delay-line fill.
        let freq = zero_crossing_freq(&out[24_000..]);
        assert!(
            (700.0..1_060.0).contains(&freq),
            "expected ~880 Hz, got {freq}"
        );
    }

    #[test]
    fn pitch_shift_halves_frequency() {
        let buf = sine(440.0, 48_000);
        let out = run_mono(EffectKind::PitchShift, buf, &[(0, -12.0)], 512);
        let freq = zero_crossing_freq(&out[24_000..]);
        assert!(
            (170.0..280.0).contains(&freq),
            "expected ~220 Hz, got {freq}"
        );
    }

    #[test]
    fn zero_semitones_is_bit_exact() {
        let buf = sine(440.0, 4_096);
        let out = run_mono(EffectKind::PitchShift, buf.clone(), &[(0, 0.0)], 512);
        assert_eq!(out, buf);
    }

    #[test]
    fn denoiser_is_sample_exact_and_never_gaps() {
        let mut denoiser = Denoiser::new();
        let mut out = Vec::new();
        let chunk = 512;
        for _ in 0..40 {
            let mut block = sine(1_000.0, chunk);
            denoiser.process(&mut block, 1.0);
            out.extend_from_slice(&block);
        }
        assert_eq!(out.len(), 40 * chunk, "denoiser must be sample exact");

        // After the priming frame the output must be continuous: the previous
        // implementation inserted a silent frame every time its FIFO ran dry.
        let tail = &out[4 * chunk..];
        let mut run = 0usize;
        let mut worst = 0usize;
        for &s in tail {
            if s == 0.0 {
                run += 1;
                worst = worst.max(run);
            } else {
                run = 0;
            }
        }
        assert!(
            worst < Denoiser::FRAME,
            "found a {worst} sample silent gap in the denoised stream"
        );
    }

    #[test]
    fn tone_low_shelf_lifts_100_hz() {
        let buf = sine(100.0, 9_600);
        let out = run_mono(EffectKind::Tone, buf.clone(), &[(0, 6.0)], 512);
        let before = rms(&buf[2_000..]);
        let after = rms(&out[2_000..]);
        let gain_db = 20.0 * (after / before).log10();
        assert!(
            (5.0..7.0).contains(&gain_db),
            "expected ~+6 dB, got {gain_db:+.1} dB"
        );
    }

    #[test]
    fn flat_tone_is_bit_exact() {
        let buf = sine(440.0, 4_096);
        let out = run_mono(EffectKind::Tone, buf.clone(), &[], 512);
        assert_eq!(out, buf);
    }

    #[test]
    fn gate_silences_the_noise_floor() {
        let mut buf = vec![0.0f32; 4_800];
        buf.extend(sine(300.0, 9_600));
        let out = run_mono(EffectKind::Gate, buf, &[(0, -40.0)], 512);
        assert!(rms(&out[..4_000]) < 1e-4, "silence must stay silent");
        assert!(rms(&out[9_600..]) > 0.1, "the voice must get through");
    }

    #[test]
    fn limiter_never_exceeds_the_ceiling() {
        let buf = vec![0.98f32; 4_800];
        let out = run_mono(EffectKind::Limiter, buf, &[(0, -1.0)], 512);
        let ceiling = 10f32.powf(-1.0 / 20.0);
        let peak = out.iter().fold(0.0f32, |a, s| a.max(s.abs()));
        assert!(peak <= ceiling + 1e-6, "peak {peak} above {ceiling}");
        assert!(peak > ceiling * 0.99, "peak {peak} far below the ceiling");
    }

    #[test]
    fn ring_mod_with_zero_mix_is_bit_exact() {
        let buf = sine(440.0, 4_096);
        let out = run_mono(EffectKind::RingMod, buf.clone(), &[(1, 0.0), (0, 300.0)], 512);
        assert_eq!(out, buf);
    }

    #[test]
    fn echo_puts_the_tail_at_the_delay_time() {
        let mut buf = vec![0.0f32; SR as usize / 2];
        buf[0] = 0.5;
        let out = run_mono(EffectKind::Echo, buf.clone(), &[(0, 100.0), (2, 1.0)], 512);
        assert_eq!(out.len(), buf.len());
        // 100 ms into the buffer the delayed impulse must show up.
        let at = (SR as f32 * 0.1) as usize;
        assert!(out[at].abs() > 0.1, "no echo at {at}: {}", out[at]);
        assert!(out[at - 100..at - 50].iter().all(|s| s.abs() < 1e-6));
    }

    #[test]
    fn reverb_adds_a_tail_without_changing_length() {
        let mut buf = vec![0.0f32; 9_600];
        buf[0] = 0.5;
        let out = run_mono(EffectKind::Reverb, buf.clone(), &[], 512);
        assert_eq!(out.len(), buf.len());
        assert!(
            rms(&out[2_000..]) > 1e-5,
            "the reverb tail must be audible after the impulse"
        );
    }

    /// The pipeline relies on every effect being 1:1 for *any* block size; this
    /// is the test that catches an algorithm that buffers on its own.
    #[test]
    fn every_effect_is_one_to_one_for_every_block_size() {
        for kind in ALL_KINDS {
            for block in [1usize, 7, 64, 512, 1_024] {
                let buf = sine(440.0, 4_096);
                let out = run_mono(*kind, buf.clone(), &[], block);
                assert_eq!(out.len(), buf.len(), "{} with block {block}", kind.id());
                assert!(
                    out.iter().all(|s| s.is_finite()),
                    "{} produced a non-finite sample with block {block}",
                    kind.id()
                );
            }
        }
    }

    /// The channels must stay apart - feeding an interleaved stream to a mono
    /// algorithm is what used to turn the output into noise.
    #[test]
    fn a_silent_channel_stays_silent() {
        let mut effect = EffectKind::RingMod.create(SR, 2);
        effect.set_param(1, 1.0);
        let frames = 2_048;
        let mut channels = vec![sine(300.0, frames), vec![0.0; frames]];
        effect.process(&mut channels, frames);
        assert!(
            channels[1].iter().all(|s| *s == 0.0),
            "the silent channel must stay silent"
        );
        assert!(rms(&channels[0]) > 0.1);
    }

    /// Cheap deterministic white noise, for the denoiser tests.
    fn white_noise(n: usize, amplitude: f32) -> Vec<f32> {
        let mut state: u32 = 0x2545_f491;
        (0..n)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state as f32 / u32::MAX as f32 - 0.5) * 2.0 * amplitude
            })
            .collect()
    }

    /// DeepFilterNet3 adds 30 ms of lookahead, and only at 48 kHz: at any other
    /// rate the effect does nothing, so it must not report latency either.
    #[test]
    fn dfn_latency_is_declared_at_48_khz_only() {
        assert_eq!(EffectKind::NoiseReductionDfn.latency_samples(SR), 1_440);
        assert_eq!(EffectKind::NoiseReductionDfn.latency_samples(44_100), 0);
    }

    #[test]
    fn dfn_amount_zero_is_bit_exact() {
        let buf = sine(440.0, 4_096);
        let out = run_mono(EffectKind::NoiseReductionDfn, buf.clone(), &[(0, 0.0)], 512);
        assert_eq!(out, buf);
    }

    /// At a rate the model cannot handle the signal must go through untouched -
    /// not degraded, not delayed, not silent.
    #[test]
    fn dfn_passes_through_at_other_sample_rates() {
        let mut effect = EffectKind::NoiseReductionDfn.create(44_100, 1);
        let frames = 4_096;
        let original = sine(440.0, frames);
        let mut channels = vec![original.clone()];
        effect.process(&mut channels, frames);
        assert_eq!(channels[0], original);
    }

    #[test]
    fn dfn_denoises_noise_at_48_khz() {
        let noisy = white_noise(9_600, 0.1);
        let out = run_mono(
            EffectKind::NoiseReductionDfn,
            noisy.clone(),
            &[(0, 1.0)],
            dfn3_rs::FRAME_SIZE,
        );
        assert_eq!(out.len(), noisy.len(), "the effect must stay 1:1");
        assert!(out.iter().all(|s| s.is_finite()));
        assert!(
            rms(&out) < rms(&noisy) * 0.5,
            "expected the noise to drop: {} -> {}",
            rms(&noisy),
            rms(&out)
        );
    }

    /// A NaN or infinity must not poison the model (and must not come back out).
    #[test]
    fn dfn_survives_non_finite_input() {
        let mut buf = vec![0.0f32; 4_800];
        buf[100] = f32::NAN;
        buf[200] = f32::INFINITY;
        let out = run_mono(EffectKind::NoiseReductionDfn, buf, &[(0, 1.0)], 512);
        assert!(out.iter().all(|s| s.is_finite()), "output contains NaN/inf");
    }
}










