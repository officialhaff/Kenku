//! How a device's input channels are folded into the pipeline's bus channels.
//!
//! Shared verbatim by the voice changer (`audio/engine.rs`) and the sound panel
//! (`soundboard/player.rs`, through `#[path]` in `soundboard/mod.rs`): both capture
//! a microphone and both run into the same WASAPI fact of life -
//!
//! > A single microphone on an audio interface arrives as one live channel of a
//! > stereo endpoint: input 1 goes to the left channel, input 2 to the right.
//! > Reading that endpoint as stereo puts the voice in the left ear only.
//!
//! So one definition decides what `Stereo` / `Left` / `Right` / `Mix` mean, and
//! `fold_frame` is the only place that touches samples: a fix here is a fix in both
//! windows, and the two can never disagree about what the option does.

use cpal::{FromSample, Sample, SizedSample};

/// Which device channel(s) feed the bus.
///
/// The choice belongs to the *device*, not to the effect chain: it is a property of
/// how the interface is wired, and it is applied whenever the capture stream is
/// opened (a device change rebuilds that stream anyway).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputChannelMode {
    /// Device channels map 1:1 onto the bus (left stays left).
    #[default]
    Stereo,
    /// Device channel 1 (left) into every bus channel.
    Left,
    /// Device channel 2 (right) into every bus channel; a mono device keeps its
    /// only channel.
    Right,
    /// `(left + right) / 2` into every bus channel.
    Mix,
}

impl InputChannelMode {
    /// Parses what the UI sends. Anything unknown - including the empty string of an
    /// older preference file - means `Stereo`, so a stale value can never keep a
    /// stream from opening.
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "left" | "mono-left" | "mono_left" => Self::Left,
            "right" | "mono-right" | "mono_right" => Self::Right,
            "mix" | "mono" => Self::Mix,
            _ => Self::Stereo,
        }
    }

    /// The value the UI and the settings files use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stereo => "stereo",
            Self::Left => "left",
            Self::Right => "right",
            Self::Mix => "mix",
        }
    }
}

/// Folds one frame of the device into one frame of the bus.
///
/// `frame` holds the device's channels for a single instant and `out` the bus
/// channels for the same instant; `out` may be mono or stereo, and the mono modes
/// fill it with the same value either way. Everything is counted from the slice
/// lengths, so a device with more channels than the bus (an 8-channel interface)
/// simply drops the rest - which is what the callers have always done.
#[inline]
pub fn fold_frame<T>(frame: &[T], mode: InputChannelMode, out: &mut [f32])
where
    T: SizedSample,
    f32: FromSample<T>,
{
    if frame.is_empty() || out.is_empty() {
        return;
    }
    let device_channels = frame.len();
    match mode {
        InputChannelMode::Stereo => {
            for (channel, slot) in out.iter_mut().enumerate() {
                let src = channel.min(device_channels - 1);
                *slot = f32::from_sample(frame[src]);
            }
        }
        InputChannelMode::Left | InputChannelMode::Right => {
            // A mono device has a single channel: both picks are the same.
            let src = if mode == InputChannelMode::Left {
                0
            } else {
                (device_channels - 1).min(1)
            };
            let value = f32::from_sample(frame[src]);
            out.fill(value);
        }
        InputChannelMode::Mix => {
            let value = if device_channels > 1 {
                (f32::from_sample(frame[0]) + f32::from_sample(frame[1])) * 0.5
            } else {
                f32::from_sample(frame[0])
            };
            out.fill(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fold(frame: &[f32], mode: InputChannelMode, bus: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; bus];
        fold_frame(frame, mode, &mut out);
        out
    }

    #[test]
    fn stereo_keeps_the_channels_apart() {
        assert_eq!(
            fold(&[0.5, -0.5], InputChannelMode::Stereo, 2),
            vec![0.5, -0.5]
        );
        // A mono device is duplicated into a stereo bus.
        assert_eq!(fold(&[0.25], InputChannelMode::Stereo, 2), vec![0.25, 0.25]);
    }

    #[test]
    fn mono_modes_centre_a_single_live_channel() {
        // Input 1 of an interface: live left, silent right - the classic case.
        assert_eq!(fold(&[0.5, 0.0], InputChannelMode::Left, 2), vec![0.5, 0.5]);
        // The same microphone wired to input 2.
        assert_eq!(
            fold(&[0.0, 0.5], InputChannelMode::Right, 2),
            vec![0.5, 0.5]
        );
        // Two inputs of one interface averaged into a mono voice.
        assert_eq!(fold(&[1.0, 0.0], InputChannelMode::Mix, 2), vec![0.5, 0.5]);
    }

    #[test]
    fn mono_modes_keep_a_single_channel_device_intact() {
        assert_eq!(fold(&[0.5], InputChannelMode::Right, 2), vec![0.5, 0.5]);
        assert_eq!(fold(&[0.5], InputChannelMode::Mix, 2), vec![0.5, 0.5]);
        assert_eq!(fold(&[0.5], InputChannelMode::Left, 1), vec![0.5]);
    }

    #[test]
    fn extra_device_channels_are_dropped_not_wrapped() {
        // An 8-channel interface into a stereo bus: the first two channels win.
        let frame = [0.1f32, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8];
        assert_eq!(fold(&frame, InputChannelMode::Stereo, 2), vec![0.1, 0.2]);
        assert_eq!(fold(&frame, InputChannelMode::Right, 2), vec![0.2, 0.2]);
    }

    #[test]
    fn an_empty_frame_is_ignored_instead_of_panicking() {
        let mut out = [7.0f32; 2];
        fold_frame::<f32>(&[], InputChannelMode::Left, &mut out);
        assert_eq!(out, [7.0, 7.0]);
    }

    #[test]
    fn parsing_survives_unknown_values() {
        assert_eq!(InputChannelMode::parse("left"), InputChannelMode::Left);
        assert_eq!(
            InputChannelMode::parse(" Mono-Right "),
            InputChannelMode::Right
        );
        assert_eq!(InputChannelMode::parse("mix"), InputChannelMode::Mix);
        assert_eq!(InputChannelMode::parse("mono"), InputChannelMode::Mix);
        // An older or hand-edited preference must never break a stream.
        assert_eq!(InputChannelMode::parse(""), InputChannelMode::Stereo);
        assert_eq!(
            InputChannelMode::parse("quadraphonic"),
            InputChannelMode::Stereo
        );
        for mode in [
            InputChannelMode::Stereo,
            InputChannelMode::Left,
            InputChannelMode::Right,
            InputChannelMode::Mix,
        ] {
            assert_eq!(InputChannelMode::parse(mode.as_str()), mode);
        }
    }
}
