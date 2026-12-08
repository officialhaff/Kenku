//! Decoding: any file `symphonia` can read -> interleaved **stereo f32 at the
//! stream's rate**.
//!
//! This runs once per sound, offline, and the result is cached by the player, so
//! the audio callback never sees a decoder. Which formats exist is decided by the
//! crate features in `Cargo.toml` (`mp3`, `aac`, `isomp4`, `flac`, `vorbis`,
//! `wav`, `aiff`, `alac`, `adpcm`, `ogg`, `mkv`). Opus is **not** one of them -
//! `symphonia` has no Opus decoder at all, which the panel says out loud instead
//! of failing silently (`SOUNDBOARD-REPORT.md`, 5.1).
//!
//! Resampling is linear on purpose: it is the cheapest thing that is not audibly
//! broken for sound-clip material, and `rubato` (already a dependency, offline,
//! whole-file) can replace `resample` below without touching anything else.

use std::fs::File;
use std::path::Path;
use std::sync::Arc;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

/// A soundboard clip, not a podcast: anything bigger is refused before it is read.
///
/// Both limits exist because the decoded PCM of every sound the user has played
/// stays in memory (`player.rs`), so one huge file is a memory-exhaustion DoS that
/// outlives the click that caused it (`SECURITY-AUDIT.md`, S-5).
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Ten minutes at 48 kHz - the cap on what a single file may expand to.
const MAX_DECODED_FRAMES: usize = 48_000 * 60 * 10;

/// Decodes `path` into interleaved stereo samples at `out_rate`.
pub fn decode_stereo(path: &Path, out_rate: u32) -> Result<Arc<[f32]>, String> {
    let metadata = std::fs::metadata(path).map_err(|err| format!("{}: {err}", path.display()))?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{}: that file is too big ({} MB, the limit is {} MB)",
            path.display(),
            metadata.len() / (1024 * 1024),
            MAX_FILE_BYTES / (1024 * 1024)
        ));
    }

    let file = File::open(path).map_err(|err| format!("{}: {err}", path.display()))?;
    let source = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
        hint.with_extension(extension);
    }

    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|err| format!("{}: {err}", path.display()))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| format!("{}: no audio track", path.display()))?;
    let track_id = track.id;
    let params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| format!("{}: no audio parameters", path.display()))?;

    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|err| format!("{}: {err}", path.display()))?;

    let mut rate = params.sample_rate.unwrap_or(out_rate).max(1);
    let mut channels = params
        .channels
        .as_ref()
        .map(|channels| channels.count())
        .unwrap_or(2)
        .max(1);

    let mut raw: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            // A clean end of stream.
            Ok(None) => break,
            // Some readers report "past the end" as an IO error; that is not a
            // failure of the part we already decoded.
            Err(Error::IoError(_)) => break,
            Err(err) => return Err(format!("{}: {err}", path.display())),
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buffer) => {
                let samples = buffer.samples_interleaved();
                let frames = buffer.frames();
                if samples == 0 || frames == 0 {
                    continue;
                }
                // The decoded buffer is authoritative about the real layout.
                rate = buffer.spec().rate().max(1);
                channels = (samples / frames).max(1);
                if raw.len() / channels + frames > MAX_DECODED_FRAMES {
                    return Err(format!(
                        "{}: that file is too long (over {} minutes)",
                        path.display(),
                        MAX_DECODED_FRAMES / 48_000 / 60
                    ));
                }
                let offset = raw.len();
                raw.resize(offset + samples, 0.0);
                buffer.copy_to_slice_interleaved(&mut raw[offset..]);
            }
            // A damaged packet in the middle of a file: skip it, keep the rest.
            Err(Error::DecodeError(_)) => continue,
            Err(Error::IoError(_)) => break,
            Err(err) => return Err(format!("{}: {err}", path.display())),
        }
    }

    if raw.is_empty() {
        return Err(format!("{}: nothing to decode", path.display()));
    }

    let stereo = to_stereo(&raw, channels);
    Ok(Arc::from(resample(&stereo, rate, out_rate)))
}

/// Mono becomes two identical channels; anything wider keeps the first two.
fn to_stereo(raw: &[f32], channels: usize) -> Vec<f32> {
    let frames = raw.len() / channels.max(1);
    let mut out = Vec::with_capacity(frames * 2);
    if channels == 1 {
        for frame in 0..frames {
            let sample = raw[frame];
            out.push(sample);
            out.push(sample);
        }
    } else {
        for frame in 0..frames {
            let base = frame * channels;
            out.push(raw[base]);
            out.push(raw[base + 1]);
        }
    }
    out
}

/// Linear interpolation between the source and the device rate.
fn resample(src: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || src.is_empty() {
        return src.to_vec();
    }
    let source_frames = src.len() / 2;
    if source_frames == 0 {
        return Vec::new();
    }
    let step = from as f64 / to as f64;
    let out_frames = (((source_frames as f64) / step).round() as usize).max(1);
    let mut out = Vec::with_capacity(out_frames * 2);
    let last = source_frames - 1;
    for frame in 0..out_frames {
        let position = frame as f64 * step;
        let index = (position.floor() as usize).min(last);
        let next = (index + 1).min(last);
        let fraction = (position - index as f64) as f32;
        let left = src[index * 2];
        let right = src[index * 2 + 1];
        out.push(left + (src[next * 2] - left) * fraction);
        out.push(right + (src[next * 2 + 1] - right) * fraction);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_is_duplicated() {
        assert_eq!(to_stereo(&[0.1, 0.2, 0.3], 1), vec![0.1, 0.1, 0.2, 0.2, 0.3, 0.3]);
    }

    #[test]
    fn wide_channels_keep_the_first_two() {
        assert_eq!(to_stereo(&[0.1, 0.2, 0.9, 0.3, 0.4, 0.9], 3), vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn resample_keeps_the_duration() {
        // 48 frames at 48 kHz is 1 ms, and it has to stay 1 ms at 44.1 kHz.
        let source = vec![0.0f32; 48 * 2];
        assert_eq!(resample(&source, 48_000, 44_100).len() / 2, 44);
        assert_eq!(resample(&source, 48_000, 48_000).len(), source.len());
    }
}

