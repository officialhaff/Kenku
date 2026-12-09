//! The built-in DSP chain - a rack of effect slots that runs on the worker
//! thread between capture and the VST stage.
//!
//! The chain mirrors what the VST rack does, only the plugins are compiled in:
//!
//! * [`DspState`] is the *desired* state (which effect sits in which slot, with
//!   which parameter values). It lives in `AudioEngine` behind its mutex, is
//!   what presets store and what `dsp_status` reports to the UI.
//! * [`DspChain`] holds the live instances. It belongs to the worker thread and
//!   is fed [`DspCommand`]s through a ring buffer, so the audio path never takes
//!   a lock to read a parameter.
//! * The whole stage is off by default: while it is disabled (or no slot is
//!   occupied) `process` returns before touching a single sample, which is the
//!   bit-exact bypass the rest of the pipeline assumes.
//!
//! Effects themselves live in `audio/effects.rs`; see the notes there for how to
//! add one - the chain, the UI and presets pick it up without changes.

use serde::{Deserialize, Serialize};

use crate::audio::effects::{EffectKind, ParamSpec, ALL_KINDS, DspEffect};

/// Same limit as the VST rack, so both racks look and behave alike.
pub const MAX_DSP_SLOTS: usize = 10;

/// Clamps a value into the range of one parameter, replacing NaN/∞ with the
/// default: a preset file is user editable, and a broken number must not reach
/// the filters.
pub fn clamp_param(spec: &ParamSpec, value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(spec.min, spec.max)
    } else {
        spec.default
    }
}

// --- Desired state (engine side) -------------------------------------------

/// One occupied slot: the effect and its current values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DspSlot {
    pub kind: EffectKind,
    /// Values in `kind.params()` order.
    #[serde(default)]
    pub params: Vec<f32>,
}

impl DspSlot {
    pub fn new(kind: EffectKind) -> Self {
        Self {
            kind,
            params: kind.defaults(),
        }
    }

    /// Pads or truncates the values to the parameter table of the effect and
    /// clamps every one of them. A preset written by another version may have a
    /// different parameter count.
    fn normalize(&mut self) {
        let specs = self.kind.params();
        self.params.resize(specs.len(), 0.0);
        for (value, spec) in self.params.iter_mut().zip(specs) {
            *value = clamp_param(spec, *value);
        }
    }
}

/// The whole built-in chain as the app knows it: what the picker put where.
///
/// This is deliberately a plain, serializable struct - it is the preset format
/// and the IPC payload at the same time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DspState {
    /// Master switch of the "DSP effects" card. Off by default.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub slots: Vec<Option<DspSlot>>,
}

impl Default for DspState {
    fn default() -> Self {
        Self {
            enabled: false,
            slots: vec![None; MAX_DSP_SLOTS],
        }
    }
}

impl DspState {
    pub fn new() -> Self {
        Self::default()
    }

    fn check_slot(slot: usize) -> Result<(), String> {
        if slot >= MAX_DSP_SLOTS {
            return Err(format!(
                "slot {} is out of range (1..={MAX_DSP_SLOTS})",
                slot + 1
            ));
        }
        Ok(())
    }

    /// Puts a fresh effect (with its defaults) into a slot, replacing whatever
    /// was there.
    pub fn load(&mut self, slot: usize, kind: EffectKind) -> Result<(), String> {
        Self::check_slot(slot)?;
        self.slots.resize(MAX_DSP_SLOTS, None);
        self.slots[slot] = Some(DspSlot::new(kind));
        Ok(())
    }

    /// Restores a slot from a preset, clamping its values to today's table.
    pub fn load_slot(&mut self, slot: usize, mut state: DspSlot) -> Result<(), String> {
        Self::check_slot(slot)?;
        state.normalize();
        self.slots.resize(MAX_DSP_SLOTS, None);
        self.slots[slot] = Some(state);
        Ok(())
    }

    pub fn remove(&mut self, slot: usize) -> Result<(), String> {
        Self::check_slot(slot)?;
        self.slots.resize(MAX_DSP_SLOTS, None);
        self.slots[slot] = None;
        Ok(())
    }

    /// Swaps two slots (drag and drop in the rack); an empty destination simply
    /// moves the effect there.
    pub fn move_slot(&mut self, from: usize, to: usize) -> Result<(), String> {
        Self::check_slot(from)?;
        Self::check_slot(to)?;
        self.slots.resize(MAX_DSP_SLOTS, None);
        self.slots.swap(from, to);
        Ok(())
    }

    pub fn set_param(&mut self, slot: usize, index: usize, value: f32) -> Result<(), String> {
        Self::check_slot(slot)?;
        self.slots.resize(MAX_DSP_SLOTS, None);
        let Some(state) = self.slots[slot].as_mut() else {
            return Err(format!("slot {} is empty", slot + 1));
        };
        let specs = state.kind.params();
        let Some(spec) = specs.get(index) else {
            return Err(format!("{} has no parameter {index}", state.kind.id()));
        };
        state.params.resize(specs.len(), 0.0);
        state.params[index] = clamp_param(spec, value);
        Ok(())
    }

    /// True when at least one slot holds an effect.
    pub fn any_effect(&self) -> bool {
        self.slots.iter().any(Option::is_some)
    }

    /// How many slots hold an effect.
    pub fn occupied_count(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    /// Latency the occupied effects add together, in samples.
    pub fn latency_frames(&self, sample_rate: u32) -> usize {
        self.slots
            .iter()
            .flatten()
            .map(|slot| slot.kind.latency_samples(sample_rate))
            .sum()
    }

    /// Everything the UI needs: the catalog of effects plus the current rack.
    pub fn status(&self, sample_rate: u32) -> DspStatus {
        DspStatus {
            enabled: self.enabled,
            any_effect: self.any_effect(),
            sample_rate,
            slots: self
                .slots
                .iter()
                .enumerate()
                .map(|(index, slot)| {
                    slot.as_ref().map(|slot| DspSlotStatus {
                        slot: index,
                        kind: slot.kind.id(),
                        label: slot.kind.label(),
                        params: slot.params.clone(),
                    })
                })
                .collect(),
            catalog: ALL_KINDS.iter().map(|kind| EffectInfo::of(*kind)).collect(),
            latency_ms: self.latency_frames(sample_rate) as f32 * 1_000.0 / sample_rate as f32,
        }
    }
}

// --- Status for the UI -----------------------------------------------------

/// One effect of the catalog, with the descriptors the UI draws sliders from.
#[derive(Debug, Clone, Serialize)]
pub struct EffectInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
    pub params: &'static [ParamSpec],
    /// Set when the effect only works at one sample rate (DeepFilterNet3 needs
    /// 48 kHz); the window explains why the slot then does nothing.
    pub sample_rate: Option<u32>,
}

impl EffectInfo {
    fn of(kind: EffectKind) -> Self {
        Self {
            id: kind.id(),
            label: kind.label(),
            description: kind.description(),
            params: kind.params(),
            sample_rate: kind.required_sample_rate(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DspSlotStatus {
    pub slot: usize,
    pub kind: &'static str,
    pub label: &'static str,
    pub params: Vec<f32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DspStatus {
    pub enabled: bool,
    pub any_effect: bool,
    /// Sample rate the chain is (or will be) running at. Effects that only work
    /// at one rate compare this against `catalog[..].sample_rate`.
    pub sample_rate: u32,
    /// `MAX_DSP_SLOTS` entries; `null` for an empty slot.
    pub slots: Vec<Option<DspSlotStatus>>,
    pub catalog: Vec<EffectInfo>,
    /// Latency the effects add, so the panel can show where it comes from.
    pub latency_ms: f32,
}

// --- Live chain (worker side) ----------------------------------------------

/// One change the UI made, sent to the worker through a ring buffer.
#[derive(Debug, Clone)]
pub enum DspCommand {
    Enable(bool),
    Load {
        slot: usize,
        kind: EffectKind,
        params: Vec<f32>,
    },
    Remove {
        slot: usize,
    },
    Move {
        from: usize,
        to: usize,
    },
    Param {
        slot: usize,
        index: usize,
        value: f32,
    },
}

/// The chain that actually runs: one live instance per occupied slot, in slot
/// order. Owned by the worker thread.
pub struct DspChain {
    sample_rate: u32,
    channels: usize,
    enabled: bool,
    slots: Vec<Option<Box<dyn DspEffect>>>,
    /// De-interleaved working buffers, reused for every block.
    scratch: Vec<Vec<f32>>,
}

impl DspChain {
    /// Builds the live chain from the desired state (at `start()` and whenever
    /// the pipeline is restarted).
    pub fn from_state(
        state: &DspState,
        sample_rate: u32,
        channels: usize,
        max_frames: usize,
    ) -> Self {
        let channels = channels.max(1);
        let mut chain = Self {
            sample_rate,
            channels,
            enabled: state.enabled,
            slots: (0..MAX_DSP_SLOTS).map(|_| None).collect(),
            scratch: (0..channels).map(|_| vec![0.0; max_frames.max(1)]).collect(),
        };
        for (index, slot) in state.slots.iter().enumerate().take(MAX_DSP_SLOTS) {
            if let Some(slot) = slot {
                chain.install(index, slot.kind, &slot.params);
            }
        }
        chain
    }

    /// Creates the effect and applies the stored values to it.
    fn install(&mut self, slot: usize, kind: EffectKind, params: &[f32]) {
        let mut effect = kind.create(self.sample_rate, self.channels);
        for (index, spec) in kind.params().iter().enumerate() {
            let value = params.get(index).copied().unwrap_or(spec.default);
            effect.set_param(index, clamp_param(spec, value));
        }
        // `create` starts an effect at its *defaults*; a reset then makes it start
        // from the values the slot actually holds, which is what keeps an effect
        // that ramps its parameters (`Gain`) from gliding there for the first
        // hundred milliseconds of a session.
        effect.reset();
        if slot < self.slots.len() {
            self.slots[slot] = Some(effect);
        }
    }

    /// Applies one command from the UI. Cheap, and the only allocation is the
    /// (rare) creation of an effect instance.
    pub fn apply(&mut self, command: DspCommand) {
        match command {
            DspCommand::Enable(enabled) => {
                if self.enabled && !enabled {
                    // Drop the tails so switching back on starts clean instead
                    // of releasing a burst of stale reverb.
                    for effect in self.slots.iter_mut().flatten() {
                        effect.reset();
                    }
                }
                self.enabled = enabled;
            }
            DspCommand::Load { slot, kind, params } => self.install(slot, kind, &params),
            DspCommand::Remove { slot } => {
                if let Some(slot) = self.slots.get_mut(slot) {
                    *slot = None;
                }
            }
            DspCommand::Move { from, to } => {
                if from < self.slots.len() && to < self.slots.len() {
                    self.slots.swap(from, to);
                }
            }
            DspCommand::Param { slot, index, value } => {
                if let Some(effect) = self.slots.get_mut(slot).and_then(Option::as_mut) {
                    effect.set_param(index, value);
                }
            }
        }
    }

    /// True when processing would not change a single sample.
    #[inline]
    pub fn is_bypass(&self) -> bool {
        !self.enabled || self.slots.iter().all(Option::is_none)
    }

    /// Processes `frames` interleaved frames in place.
    ///
    /// The interleaved stream is de-interleaved once, every occupied slot runs
    /// in slot order over the de-interleaved channels, and the result is
    /// interleaved again - the same 1:1, frame-aligned contract the pipeline is
    /// built around.
    pub fn process(&mut self, io: &mut [f32], frames: usize) {
        let channels = self.channels;
        if frames == 0 || io.len() < frames * channels || self.is_bypass() {
            return;
        }
        // A block bigger than the one the chain was built for (the buffer size
        // is a user setting) is rare and costs one reallocation.
        if self.scratch.iter().any(|buf| buf.len() < frames) {
            for buf in &mut self.scratch {
                buf.resize(frames, 0.0);
            }
        }

        let Self {
            slots, scratch, ..
        } = self;
        for c in 0..channels {
            let buf = &mut scratch[c];
            for f in 0..frames {
                buf[f] = io[f * channels + c];
            }
        }

        for effect in slots.iter_mut().flatten() {
            effect.process(scratch, frames);
        }

        for c in 0..channels {
            let buf = &scratch[c];
            for f in 0..frames {
                io[f * channels + c] = buf[f];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 48_000;

    fn sine(freq: f32, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (std::f32::consts::TAU * freq * i as f32 / SR as f32).sin() * 0.25)
            .collect()
    }

    fn peak(x: &[f32]) -> f32 {
        x.iter().fold(0.0f32, |a, s| a.max(s.abs()))
    }

    #[test]
    fn a_fresh_state_is_disabled_and_empty() {
        let state = DspState::new();
        assert!(!state.enabled);
        assert!(!state.any_effect());
        assert_eq!(state.slots.len(), MAX_DSP_SLOTS);
        assert_eq!(state.latency_frames(SR), 0);
    }

    #[test]
    fn slots_load_move_and_remove() {
        let mut state = DspState::new();
        state.load(0, EffectKind::Tone).unwrap();
        state.load(2, EffectKind::Echo).unwrap();
        assert_eq!(state.slots[0].as_ref().unwrap().kind, EffectKind::Tone);
        assert!(state.any_effect());

        state.move_slot(0, 1).unwrap();
        assert!(state.slots[0].is_none(), "the source slot must be emptied");
        assert_eq!(state.slots[1].as_ref().unwrap().kind, EffectKind::Tone);

        state.remove(2).unwrap();
        assert!(state.slots[2].is_none());
        assert_eq!(state.slots.len(), MAX_DSP_SLOTS);

        assert!(state.load(MAX_DSP_SLOTS, EffectKind::Tone).is_err());
        assert!(state.move_slot(0, MAX_DSP_SLOTS).is_err());
        assert!(state.remove(MAX_DSP_SLOTS).is_err());
    }

    #[test]
    fn params_are_clamped_and_validated() {
        let mut state = DspState::new();
        state.load(0, EffectKind::Limiter).unwrap();

        state.set_param(0, 0, 100.0).unwrap();
        assert_eq!(state.slots[0].as_ref().unwrap().params[0], 0.0);
        state.set_param(0, 0, f32::NAN).unwrap();
        assert_eq!(state.slots[0].as_ref().unwrap().params[0], -1.0);

        assert!(state.set_param(0, 9, 0.0).is_err(), "no such parameter");
        assert!(state.set_param(5, 0, 0.0).is_err(), "the slot is empty");
        assert!(state.set_param(MAX_DSP_SLOTS, 0, 0.0).is_err());
    }

    #[test]
    fn a_disabled_chain_is_bit_exact() {
        let mut state = DspState::new();
        state.load(0, EffectKind::PitchShift).unwrap();
        state.enabled = false;
        let mut chain = DspChain::from_state(&state, SR, 2, 512);
        assert!(chain.is_bypass());

        let original: Vec<f32> = sine(300.0, 512 * 2);
        let mut io = original.clone();
        chain.process(&mut io, 512);
        assert_eq!(io, original);
    }

    #[test]
    fn an_enabled_chain_without_effects_is_bit_exact() {
        let mut state = DspState::new();
        state.enabled = true;
        let mut chain = DspChain::from_state(&state, SR, 2, 512);
        let original: Vec<f32> = sine(300.0, 512 * 2);
        let mut io = original.clone();
        chain.process(&mut io, 512);
        assert_eq!(io, original);
    }

    /// Slot order is the processing order: boosting into a limiter is not the
    /// same as limiting into a boost.
    #[test]
    fn slots_run_in_order() {
        let frames = 9_600;
        let input: Vec<f32> = sine(100.0, frames);

        let build = |first: EffectKind, second: EffectKind| {
            let mut state = DspState::new();
            state.enabled = true;
            state.load(0, first).unwrap();
            state.load(1, second).unwrap();
            // Slot 0 gets the tone, slot 1 the limiter - whichever they are.
            if first == EffectKind::Tone {
                state.set_param(0, 0, 12.0).unwrap();
                state.set_param(1, 0, -20.0).unwrap();
            } else {
                state.set_param(0, 0, -20.0).unwrap();
                state.set_param(1, 0, 12.0).unwrap();
            }
            let mut chain = DspChain::from_state(&state, SR, 1, 4_096);
            let mut io = input.clone();
            for chunk in io.chunks_mut(512) {
                let n = chunk.len();
                chain.process(chunk, n);
            }
            peak(&io)
        };

        let boost_then_limit = build(EffectKind::Tone, EffectKind::Limiter);
        let limit_then_boost = build(EffectKind::Limiter, EffectKind::Tone);
        assert!(
            boost_then_limit < limit_then_boost * 0.5,
            "order did not matter: {boost_then_limit} vs {limit_then_boost}"
        );
    }

    /// The recipe for "my microphone is too quiet": a gain slot, and a limiter
    /// behind it so a boost into a loud voice cannot clip the cable.
    #[test]
    fn a_gain_slot_lifts_the_block_and_a_limiter_catches_it() {
        let frames = 9_600;
        let input: Vec<f32> = sine(100.0, frames);
        let run = |state: &DspState| {
            let mut chain = DspChain::from_state(state, SR, 1, 4_096);
            let mut io = input.clone();
            for chunk in io.chunks_mut(512) {
                let n = chunk.len();
                chain.process(chunk, n);
            }
            peak(&io)
        };

        let mut state = DspState::new();
        state.enabled = true;
        state.load(0, EffectKind::Gain).unwrap();
        state.set_param(0, 0, 12.0).unwrap();
        let ratio = run(&state) / peak(&input);
        assert!((ratio - 3.981).abs() < 0.01, "+12 dB gave a factor of {ratio}");

        state.load(1, EffectKind::Limiter).unwrap();
        state.set_param(1, 0, -1.0).unwrap();
        let ceiling = 10f32.powf(-1.0 / 20.0);
        let clipped = run(&state);
        assert!(
            clipped <= ceiling + 1e-3,
            "the limiter let {clipped} through a {ceiling} ceiling"
        );
    }

    #[test]
    fn commands_reach_the_running_chain() {
        let mut state = DspState::new();
        state.enabled = true;
        let mut chain = DspChain::from_state(&state, SR, 1, 512);

        // A sine peaking at 1.0, so a -6 dB limiter has something to catch.
        let original: Vec<f32> = sine(100.0, 512).iter().map(|s| s * 4.0).collect();

        // An empty chain leaves the audio alone.
        let mut io = original.clone();
        chain.process(&mut io, 512);
        assert_eq!(io, original);

        // Adding a limiter through a command changes the output.
        chain.apply(DspCommand::Load {
            slot: 0,
            kind: EffectKind::Limiter,
            params: vec![-6.0, 50.0],
        });
        let mut io = original.clone();
        chain.process(&mut io, 512);
        assert!(
            peak(&io) < peak(&original) * 0.75,
            "the limiter did not touch the chain: {} vs {}",
            peak(&io),
            peak(&original)
        );

        // ... and removing it restores the bypass.
        chain.apply(DspCommand::Remove { slot: 0 });
        let mut io = original.clone();
        chain.process(&mut io, 512);
        assert_eq!(io, original);
    }

    #[test]
    fn status_lists_the_catalog_and_the_rack() {
        let mut state = DspState::new();
        state.load(1, EffectKind::Echo).unwrap();
        let status = state.status(SR);
        assert!(!status.enabled);
        assert!(status.any_effect);
        assert_eq!(status.catalog.len(), ALL_KINDS.len());
        assert!(status.catalog.iter().any(|info| info.id == "echo"));
        assert!(!status.catalog[0].params.is_empty());
        assert_eq!(status.slots.len(), MAX_DSP_SLOTS);
        assert!(status.slots[0].is_none());
        assert_eq!(status.slots[1].as_ref().unwrap().kind, "echo");
    }

    /// What the window actually receives for the new effect: the name, the one
    /// knob (in dB, no unit-less number) and no sample-rate restriction.
    #[test]
    fn the_catalog_offers_gain_with_one_db_knob() {
        let status = DspState::new().status(SR);
        let gain = status
            .catalog
            .iter()
            .find(|info| info.id == "gain")
            .expect("the catalog must offer Gain");
        assert_eq!(gain.label, "Gain");
        assert!(!gain.description.is_empty());
        assert_eq!(gain.sample_rate, None, "Gain works at any rate");
        assert_eq!(gain.params.len(), 1);
        assert_eq!(gain.params[0].unit, "dB");
        assert_eq!(gain.params[0].default, 6.0);
        assert_eq!(EffectKind::Gain.latency_samples(SR), 0, "a multiply is delay free");
    }

    /// The payload the window deserializes: the catalog has to survive `serde_json`
    /// with the new effect in it (a `ParamSpec` that cannot serialize would leave
    /// the whole rack empty).
    #[test]
    fn the_status_payload_serializes_with_the_new_effect() {
        let status = DspState::new().status(SR);
        let json = serde_json::to_string(&status).expect("the status must serialize");
        assert!(json.contains("\"gain\""), "no gain in {json}");
        assert!(json.contains("\"dB\""));
        assert!(json.contains("\"catalog\""));
    }

    #[test]
    fn presets_round_trip_through_json() {
        let mut state = DspState::new();
        state.enabled = true;
        state.load(0, EffectKind::NoiseReduction).unwrap();
        state.set_param(0, 0, 0.25).unwrap();

        let json = serde_json::to_string(&state).expect("serialize");
        let back: DspState = serde_json::from_str(&json).expect("deserialize");
        assert!(back.enabled);
        assert_eq!(
            back.slots[0].as_ref().unwrap().kind,
            EffectKind::NoiseReduction
        );
        assert!((back.slots[0].as_ref().unwrap().params[0] - 0.25).abs() < 1e-6);
    }

    /// A preset from a version that knew nothing about the chain must still
    /// deserialize into "off, no effects".
    #[test]
    fn an_old_preset_json_deserializes() {
        let back: DspState = serde_json::from_str("{}").expect("deserialize");
        assert!(!back.enabled);
        assert!(!back.any_effect());
    }

    #[test]
    fn latency_is_the_sum_of_the_occupied_slots() {
        let mut state = DspState::new();
        state.load(0, EffectKind::PitchShift).unwrap();
        state.load(1, EffectKind::NoiseReduction).unwrap();
        state.load(2, EffectKind::Tone).unwrap();
        let expected = EffectKind::PitchShift.latency_samples(SR)
            + EffectKind::NoiseReduction.latency_samples(SR);
        assert_eq!(state.latency_frames(SR), expected);
    }

    /// DeepFilterNet3 adds 1440 samples at 48 kHz, and nothing at any other rate
    /// (it bypasses there), so the panel must follow the running rate.
    #[test]
    fn deepfilternet_latency_follows_the_sample_rate() {
        let mut state = DspState::new();
        state.load(0, EffectKind::NoiseReductionDfn).unwrap();
        assert_eq!(state.latency_frames(SR), 1_440);
        assert_eq!(state.latency_frames(44_100), 0);
    }
}



