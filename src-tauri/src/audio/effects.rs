//! Built-in voice effects: noise reduction (`nnnoiseless`) and pitch shifting.
//!
//! Both effects are **channel aware and strictly 1:1**: for `frames` input
//! frames a channel always produces exactly `frames` output frames. That
//! invariant is what keeps the pipeline free of drift and of channel swaps -
//! feeding an interleaved L/R stream to a mono algorithm (as an earlier version
//! did) or letting the effect eat a few samples per call produces the harsh,
//! garbled audio this module is meant to avoid.
//!
//! Everything here runs on the worker thread, never inside a device callback,
//! so it may allocate on (rare) state transitions but not per block.

/// Real-time adjustable effect parameters (shared with the UI).
#[derive(Clone, Copy)]
pub struct Params {
    /// Pitch shift in semitones: 0.0 = off, +12 = octave up, -12 = octave down.
    pub pitch_semitones: f32,
    /// Noise-reduction amount in [0.0, 1.0]: 0.0 = off, 1.0 = full.
    pub denoise_intensity: f32,
}

impl Default for Params {
    fn default() -> Self {
        Self {
            pitch_semitones: 0.0,
            denoise_intensity: 0.0,
        }
    }
}

impl Params {
    /// True when neither effect would change the signal.
    #[inline]
    pub fn is_bypass(&self) -> bool {
        self.pitch_semitones.abs() < 1e-4 && self.denoise_intensity <= 0.0
    }
}

#[inline]
fn semitones_to_ratio(semitones: f32) -> f32 {
    2f32.powf(semitones / 12.0)
}

/// Combines the effects into a single per-channel processing stage.
pub struct VoiceProcessor {
    sample_rate: u32,
    channels: usize,
    /// Per-channel de-interleaved working buffers.
    buffers: Vec<Vec<f32>>,
    denoisers: Vec<Option<Denoiser>>,
    shifters: Vec<PitchShifter>,
    denoise_enabled: bool,
}

impl VoiceProcessor {
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        let channels = channels.max(1);
        Self {
            sample_rate,
            channels,
            buffers: (0..channels).map(|_| Vec::with_capacity(4096)).collect(),
            // Created on first use: a `DenoiseState` owns a copy of the neural
            // model, so nothing is allocated while noise reduction is switched
            // off.
            denoisers: (0..channels).map(|_| None).collect(),
            shifters: (0..channels).map(|_| PitchShifter::new()).collect(),
            denoise_enabled: false,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Processes `frames` interleaved frames in place.
    ///
    /// `io` must hold at least `frames * channels()` samples.
    pub fn process(&mut self, io: &mut [f32], frames: usize, params: &Params) {
        let channels = self.channels;
        let needed = frames * channels;
        if frames == 0 || io.len() < needed {
            return;
        }

        let ratio = semitones_to_ratio(params.pitch_semitones);
        let pitch_enabled = (ratio - 1.0).abs() > 1e-4;
        let denoise_enabled = params.denoise_intensity > 0.0;

        // Bit-exact bypass: no copies, no work.
        if !pitch_enabled && !denoise_enabled {
            return;
        }

        // The neural denoiser keeps internal history; (re)create it when it is
        // switched on so the previous (stale) state is not mixed in - and so the
        // model is only allocated when the effect is actually used.
        if denoise_enabled && !self.denoise_enabled {
            for slot in &mut self.denoisers {
                match slot {
                    Some(denoiser) => denoiser.reset(),
                    None => *slot = Some(Denoiser::new()),
                }
            }
        }
        self.denoise_enabled = denoise_enabled;

        // De-interleave once.
        for (c, buf) in self.buffers.iter_mut().enumerate() {
            if buf.len() < frames {
                buf.resize(frames, 0.0);
            }
            let dst = &mut buf[..frames];
            for (f, sample) in dst.iter_mut().enumerate() {
                *sample = io[f * channels + c];
            }
        }

        for c in 0..channels {
            let buf = &mut self.buffers[c][..frames];
            if denoise_enabled {
                if let Some(denoiser) = self.denoisers[c].as_mut() {
                    denoiser.process(buf, params.denoise_intensity);
                }
            }
            if pitch_enabled {
                self.shifters[c].process(buf, ratio);
            }
        }

        // Re-interleave.
        for (c, buf) in self.buffers.iter().enumerate() {
            for f in 0..frames {
                io[f * channels + c] = buf[f];
            }
        }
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

// --- Pitch shifter ---------------------------------------------------------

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

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, sample_rate: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * freq * i as f32 / sample_rate).sin())
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|&s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    fn zero_crossing_freq(x: &[f32], sample_rate: f32) -> f32 {
        let mut crossings = 0usize;
        for w in x.windows(2) {
            if (w[0] < 0.0) != (w[1] < 0.0) {
                crossings += 1;
            }
        }
        crossings as f32 * sample_rate / (2.0 * x.len() as f32)
    }

    #[test]
    fn pitch_shifter_doubles_frequency() {
        let sr = 48_000.0;
        let mut buf = sine(440.0, sr, 48_000);
        let mut shifter = PitchShifter::new();
        shifter.process(&mut buf, 2.0);

        // Skip the initial delay-line fill.
        let tail = &buf[24_000..];
        let freq = zero_crossing_freq(tail, sr);
        assert!(
            (700.0..1_060.0).contains(&freq),
            "expected ~880 Hz, got {freq}"
        );
    }

    #[test]
    fn pitch_shifter_halves_frequency() {
        let sr = 48_000.0;
        let mut buf = sine(440.0, sr, 48_000);
        let mut shifter = PitchShifter::new();
        shifter.process(&mut buf, 0.5);

        let tail = &buf[24_000..];
        let freq = zero_crossing_freq(tail, sr);
        assert!(
            (170.0..280.0).contains(&freq),
            "expected ~220 Hz, got {freq}"
        );
    }

    #[test]
    fn pitch_shifter_is_real_time() {
        let mut buf = sine(220.0, 48_000.0, 48_000);
        let before = buf.len();
        let mut shifter = PitchShifter::new();
        shifter.process(&mut buf, 2.0);
        assert_eq!(buf.len(), before, "pitch shifter must be 1:1");
        assert!(rms(&buf[24_000..]) > 0.1, "output should not be silent");
    }

    #[test]
    fn denoiser_is_sample_exact_and_never_gaps() {
        let mut denoiser = Denoiser::new();
        let mut out = Vec::new();
        let chunk = 512;
        for _ in 0..40 {
            let mut block = sine(1_000.0, 48_000.0, chunk);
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
    fn denoise_zero_intensity_is_bit_exact() {
        let mut denoiser = Denoiser::new();
        let original = sine(440.0, 48_000.0, 1024);
        let mut block = original.clone();
        denoiser.process(&mut block, 0.0);
        assert_eq!(block, original);
    }

    #[test]
    fn voice_processor_keeps_channels_separate() {
        // The left channel must not leak into the right one, which is exactly
        // what happens when an interleaved stream is fed to a mono algorithm.
        let mut processor = VoiceProcessor::new(48_000, 2);
        let frames = 4096;
        let mut io = vec![0.0f32; frames * 2];
        let left = sine(300.0, 48_000.0, frames);
        for f in 0..frames {
            io[f * 2] = left[f];
        }
        let params = Params {
            pitch_semitones: 7.0,
            denoise_intensity: 0.0,
        };
        processor.process(&mut io, frames, &params);
        for f in 0..frames {
            assert_eq!(io[f * 2 + 1], 0.0, "right channel leaked at frame {f}");
        }
        assert!(rms(&io[2048 * 2..]) > 0.01, "left channel must be audible");
    }

    #[test]
    fn voice_processor_bypass_is_untouched() {
        let mut processor = VoiceProcessor::new(48_000, 2);
        let frames = 512;
        let original = sine(500.0, 48_000.0, frames * 2);
        let mut io = original.clone();
        processor.process(&mut io, frames, &Params::default());
        assert_eq!(io, original);
    }

    /// Nothing is allocated for the denoiser until noise reduction is enabled.
    #[test]
    fn denoiser_is_created_lazily() {
        let mut processor = VoiceProcessor::new(48_000, 2);
        assert!(processor.denoisers.iter().all(|d| d.is_none()));

        let frames = 512;
        let mut io = vec![0.0f32; frames * 2];
        let params = Params {
            pitch_semitones: 0.0,
            denoise_intensity: 0.6,
        };
        processor.process(&mut io, frames, &params);
        assert!(processor.denoisers.iter().all(|d| d.is_some()));
    }
}
