//! The one definition of "gain" in the application: a value in dB turned into a
//! factor, and the ramp that gets there without a click.
//!
//! Two places apply it and they have to sound the same: the `Gain` effect of the
//! DSP chain (`audio/effects.rs`) and the panel's microphone trim
//! (`soundboard/player.rs`, the "Mic gain" slider). The DSP window compiles this
//! file as `crate::audio::gain`, the panel as `soundboard::gain` (`#[path]` in
//! `soundboard/mod.rs`) - the same trick `audio/channels.rs` uses so both windows
//! mean the same thing by "mono microphone on a stereo endpoint".
//!
//! There is no crate behind this: a gain in dB *is* `10^(dB/20)`. What is worth
//! sharing is the ramp, because that is where "sounds like a knob" and "sounds like
//! a click" are decided.

/// How long a new factor takes to arrive, in seconds.
///
/// The slider is a live control: the page sends one step per frame while it is
/// dragged, and applying a step inside a single sample is a click in the stream
/// (the "zipper"). Twenty milliseconds is short enough to feel immediate and long
/// enough to be inaudible.
pub const SMOOTHING_SECONDS: f32 = 0.02;

/// `dB -> linear`.
fn db_to_factor(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// A factor that moves to its target instead of jumping to it.
///
/// A **straight line** on purpose: an exponential approach never quite arrives in
/// `f32` - the per-step delta shrinks below one ULP and the value stalls a hair
/// short of the target - which would leave "0 dB" multiplying by 0.9999 forever
/// instead of the exact unity a bypass promises. The line crosses the distance in
/// [`SMOOTHING_SECONDS`] and lands on the target exactly.
///
/// `Copy` on purpose: a mixer keeps one per destination and advances its own copy
/// while it writes a block, which is one borrow less inside a callback.
///
/// ```ignore
/// let mut gain = Ramp::from_db(6.0);            // +6 dB, already there
/// gain.set_db(0.0, 48_000.0);                 // the slider moved
/// for sample in block {
///     *sample *= gain.advance();              // smooth, and exact at the end
/// }
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Ramp {
    target: f32,
    current: f32,
    /// What one sample adds while the ramp is moving; `0.0` once settled.
    increment: f32,
    /// Samples left before the target is reached; `0` once settled.
    remaining: u32,
}

impl Ramp {
    /// A ramp that starts **settled** at `db`: the first block is already at the
    /// value the user chose instead of gliding there from the default.
    pub fn from_db(db: f32) -> Self {
        let factor = db_to_factor(db);
        Self {
            target: factor,
            current: factor,
            increment: 0.0,
            remaining: 0,
        }
    }

    /// Heads for a new value in dB (what a slider sets). A ramp that is already
    /// moving restarts from where it is now, so a fast drag cannot queue up.
    pub fn set_db(&mut self, db: f32, sample_rate: f32) {
        self.target = db_to_factor(db);
        self.retarget(sample_rate);
    }

    /// Jumps to the target: the effect or slot has just been (re)built and has no
    /// history to glide out of.
    pub fn settle(&mut self) {
        self.current = self.target;
        self.increment = 0.0;
        self.remaining = 0;
    }

    /// True when one constant factor would be exact for this block.
    pub fn settled(&self) -> bool {
        self.remaining == 0
    }

    /// The factor to multiply by right now.
    pub fn current(&self) -> f32 {
        self.current
    }

    /// Advances one sample and returns the factor to use for it.
    pub fn advance(&mut self) -> f32 {
        if self.remaining > 0 {
            self.remaining -= 1;
            self.current = if self.remaining == 0 {
                // Land on the target exactly instead of one increment short.
                self.target
            } else {
                self.current + self.increment
            };
        }
        self.current
    }

    /// Recomputes the slope for the distance that is left.
    fn retarget(&mut self, sample_rate: f32) {
        let samples = (SMOOTHING_SECONDS * sample_rate.max(1.0)).round() as u32;
        let distance = self.target - self.current;
        if samples == 0 || distance == 0.0 {
            self.settle();
        } else {
            self.increment = distance / samples as f32;
            self.remaining = samples;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: f32 = 48_000.0;

    #[test]
    fn db_becomes_the_factor_the_slider_promises() {
        assert!((db_to_factor(6.0) - 1.9953).abs() < 1e-4);
        assert!((db_to_factor(-6.0) - 0.5012).abs() < 1e-4);
        assert_eq!(db_to_factor(0.0), 1.0, "0 dB must be exactly unity");
    }

    /// A fresh ramp is already at its value: nothing fades in when a stream opens.
    #[test]
    fn a_fresh_ramp_is_settled() {
        let ramp = Ramp::from_db(12.0);
        assert!(ramp.settled());
        assert_eq!(ramp.current(), db_to_factor(12.0));
    }

    /// The whole point: a jump arrives as a slope, and it lands exactly.
    #[test]
    fn a_jump_arrives_as_a_ramp_and_lands_exactly() {
        let mut ramp = Ramp::from_db(0.0);
        ramp.set_db(24.0, SR);
        assert!(!ramp.settled());

        let mut previous = ramp.current();
        let mut biggest: f32 = 0.0;
        let mut samples = 0;
        while !ramp.settled() {
            let now = ramp.advance();
            biggest = biggest.max((now - previous).abs());
            previous = now;
            samples += 1;
            assert!(samples <= 96_000, "the ramp never arrived");
        }
        assert!(biggest < 0.02, "the jump landed in one sample ({biggest})");
        assert_eq!(samples, 960, "20 ms at 48 kHz is 960 samples");
        assert_eq!(ramp.current(), db_to_factor(24.0), "the landing is exact");
    }

    /// Unity stays bit-exact: a settled ramp returns exactly 1.0, so the multiply
    /// cannot colour the voice - and a slider that comes back to 0 dB lands on
    /// exactly 1.0 again (this is what an exponential approach fails to do in f32).
    #[test]
    fn unity_is_exact_and_comes_back() {
        let mut ramp = Ramp::from_db(0.0);
        for _ in 0..1_000 {
            assert_eq!(ramp.advance(), 1.0);
        }

        ramp.set_db(9.0, SR);
        while !ramp.settled() {
            ramp.advance();
        }
        assert_eq!(ramp.current(), db_to_factor(9.0));

        ramp.set_db(0.0, SR);
        while !ramp.settled() {
            ramp.advance();
        }
        assert_eq!(ramp.current(), 1.0, "0 dB must be a true bypass again");
    }

    /// A new target mid-ramp restarts from where the ramp is, and a target it is
    /// already at settles instead of leaving a slope behind.
    #[test]
    fn retargeting_mid_ramp_restarts_from_where_it_is() {
        let mut ramp = Ramp::from_db(0.0);
        ramp.set_db(12.0, SR);
        for _ in 0..240 {
            ramp.advance();
        }
        let halfway = ramp.current();
        assert!(halfway > 1.0 && halfway < db_to_factor(12.0));

        ramp.set_db(0.0, SR);
        let mut samples = 0;
        while !ramp.settled() {
            ramp.advance();
            samples += 1;
        }
        assert_eq!(samples, 960, "the way back takes its 20 ms from here");
        assert_eq!(ramp.current(), 1.0);

        // Setting the value it already has must not start a ramp.
        ramp.set_db(0.0, SR);
        assert!(ramp.settled());
    }
}
