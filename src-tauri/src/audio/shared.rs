//! Cross-process shared memory for the out-of-process VST host.
//!
//! The main app (Tauri) owns capture/output; the host process (`kenku-vst-host`)
//! loads VST2 plugins and processes audio. Audio flows between the two processes
//! through two lock-free SPSC ring buffers laid out in a shared memory mapping.
//!
//! **Everything in this module is frame aware.** Interleaved audio must always
//! be moved in whole frames: pushing or dropping a partial frame permanently
//! shifts the interleave phase and turns stereo audio into noise.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

// Bumped whenever the layout or the semantics change, so a stale mapping left
// behind by an older build is never reused.
pub const SHM_ID: &str = "kenku_vst_shm_v2";
pub const INPUT_EVENT: &str = "kenku_vst_input_event_v2";

/// Environment variables that carry the *per session* object names to the host.
///
/// The names used to be constants, which meant any process of the same user could
/// open the mapping (`FILE_MAP_WRITE`) or the event and inject audio, blank the
/// header or pre-create a section of the wrong size (see `SECURITY-AUDIT.md`,
/// S-9). A fresh suffix per launch makes the object unguessable, and the host is
/// told the name through its own environment.
pub const SHM_ENV: &str = "KENKU_VST_SHM";
pub const EVENT_ENV: &str = "KENKU_VST_EVENT";

/// Maximum number of channels the host accepts from the shared header.
pub const MAX_CHANNELS: usize = 8;
/// Maximum block size the host accepts from the shared header. Anything bigger is
/// treated as a broken/hostile header instead of being allocated.
pub const MAX_BLOCK_FRAMES: usize = 8192;

/// Object name for this session: the constant plus the creator's pid.
pub fn session_shm_id() -> String {
    format!("{SHM_ID}-{}", std::process::id())
}

/// Event name for this session, same scheme.
pub fn session_event_id() -> String {
    format!("{INPUT_EVENT}-{}", std::process::id())
}

/// The mapping name the host must use: whatever the parent put in the
/// environment, falling back to the legacy constant when the host is started by
/// hand (developer tooling, tests).
pub fn mapping_name_from_env() -> String {
    std::env::var(SHM_ENV).unwrap_or_else(|_| SHM_ID.to_string())
}

/// The input-event name, same rule.
pub fn event_name_from_env() -> String {
    std::env::var(EVENT_ENV).unwrap_or_else(|_| INPUT_EVENT.to_string())
}

/// True when the values in the shared header are plausible.
///
/// Both sides use this: the parent refuses to publish a configuration the host
/// would reject, and the host refuses a header that asks for a multi-megabyte
/// block (`block_size = 4 000 000` used to be accepted, see S-9).
pub fn header_is_sane(sample_rate: u32, channels: u32, block_size: u32) -> bool {
    if channels == 0 || channels as usize > MAX_CHANNELS {
        return false;
    }
    if block_size == 0 || block_size as usize > MAX_BLOCK_FRAMES {
        return false;
    }
    (8_000..=384_000).contains(&sample_rate)
}
pub const MAGIC: u32 = 0x4B45_4E4B; // "KENK"
pub const VERSION: u32 = 2;
/// Maximum number of plugin slots the host keeps (indices 0..MAX_SLOTS).
pub const MAX_SLOTS: usize = 10;

/// Ring buffers are sized in *samples* (f32) and must be a power of two.
/// 8k samples is ~170 ms of stereo audio at 48 kHz - far more than the pipeline
/// ever buffers, but small enough to stay cache friendly.
pub const INPUT_CAPACITY: usize = 1 << 13; // 8192 samples
pub const OUTPUT_CAPACITY: usize = 1 << 13;

pub const HEADER_SIZE: usize = std::mem::size_of::<SharedHeader>();
pub const INPUT_OFFSET: usize = HEADER_SIZE;
pub const OUTPUT_OFFSET: usize = HEADER_SIZE + INPUT_CAPACITY * 4;
pub const TOTAL_SIZE: usize = HEADER_SIZE + (INPUT_CAPACITY + OUTPUT_CAPACITY) * 4;

/// Header placed at the start of the shared memory mapping.
///
/// Mutable fields use atomics so both processes can safely access them.
#[repr(C)]
pub struct SharedHeader {
    pub magic: u32,
    pub version: u32,
    pub input_capacity: u32,
    pub output_capacity: u32,
    pub sample_rate: AtomicU32,
    pub channels: AtomicU32,
    pub block_size: AtomicU32,
    pub host_alive: AtomicU32,
    pub host_ready: AtomicU32,
    pub input_head: AtomicU64,
    pub input_tail: AtomicU64,
    pub output_head: AtomicU64,
    pub output_tail: AtomicU64,
    /// Samples lost because the input ring was full (the host fell behind).
    pub input_dropped: AtomicU64,
    /// Samples lost because the output ring was full (the app fell behind).
    pub output_dropped: AtomicU64,
}

/// Version of the app <-> host wire protocol.
///
/// The helper binary is part of this package but is built separately (`cargo run`
/// only builds `kenku`), so an outdated `kenku-vst-host.exe` is a real risk: it
/// would ignore commands it does not know and send events the app cannot parse.
/// The host reports this number on startup and the app refuses to use a helper
/// that speaks a different one.
pub const PROTOCOL_VERSION: u32 = 3;

/// Number of a slot the way people see it (1..=10).
///
/// The protocol, the registry and the state files count slots from 0; every
/// message the user reads, and every log line they may quote, counts from 1.
#[inline]
pub fn slot_no(slot: usize) -> usize {
    slot + 1
}

/// Identifies the saved settings of one plugin instance.
///
/// The same .dll loaded into two slots keeps two independent sets of parameters,
/// so a snapshot is keyed by the path **and** the slot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotStateRef {
    pub path: String,
    pub slot: usize,
}

/// Commands sent from the main app to the host process (one JSON line each).
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum HostCommand {
    Load {
        slot: usize,
        path: String,
        /// Echoed back in the reply so a late event cannot overwrite the state of
        /// a newer operation on the same slot.
        revision: u64,
        /// Where the parameters come from. `None` means "the snapshot saved for
        /// this (path, slot)"; a move points it at the source slot so the
        /// settings travel with the plugin.
        #[serde(default)]
        state_from: Option<SlotStateRef>,
        /// Explicit values to apply after instantiation, used when a preset is
        /// loaded: they win over the snapshot of the target slot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        values: Option<Vec<f32>>,
    },
    Remove {
        slot: usize,
        revision: u64,
    },
    OpenEditor { slot: usize },
    CloseEditor { slot: usize },
    SetParam { slot: usize, index: i32, value: f32 },
    /// Writes the parameter values of the slot's plugin to disk, so they can be
    /// restored when the plugin is instantiated again (moving a plugin to another
    /// slot re-creates the instance).
    SaveState { slot: usize },
    /// Asks for the *current* parameter values; the host answers with `State`.
    /// Saving a preset needs the values the knobs have right now.
    DumpState { slot: usize, revision: u64 },
    Quit,
}

/// Events sent from the host process back to the main app (one JSON line each).
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HostEvent {
    /// Sent once on startup; the app checks `protocol` against its own constant.
    /// 0 means the helper predates the field (it is outdated).
    Ready {
        #[serde(default)]
        protocol: u32,
    },
    Loaded {
        slot: usize,
        name: String,
        /// 0 when an older helper does not know about revisions.
        #[serde(default)]
        revision: u64,
    },
    LoadError {
        slot: usize,
        message: String,
        #[serde(default)]
        revision: u64,
    },
    Removed {
        slot: usize,
        #[serde(default)]
        revision: u64,
    },
    /// Reply to `DumpState`: the values in parameter-index order. An empty list
    /// means the slot holds no plugin (or the plugin exposes no parameters).
    State {
        slot: usize,
        #[serde(default)]
        revision: u64,
        #[serde(default)]
        values: Vec<f32>,
    },
    EditorOpened { slot: usize },
    EditorClosed { slot: usize },
    EditorError { slot: usize, message: String },
    Error { message: String },
}

/// A typed view over the shared memory region.
///
/// The underlying mapping must be kept alive for the whole process lifetime
/// (the constructor leaks the `Shmem` handle, so the OS mapping stays valid).
pub struct Shared {
    header: *mut SharedHeader,
    input: *mut f32,
    output: *mut f32,
}

// Safety: access is synchronized by the atomics in the header; each ring buffer
// has a single producer and a single consumer.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    /// # Safety
    /// `base` must point to a mapped region of at least [`TOTAL_SIZE`] bytes.
    pub unsafe fn from_ptr(base: *mut u8) -> Self {
        unsafe {
            Self {
                header: base as *mut SharedHeader,
                input: base.add(INPUT_OFFSET) as *mut f32,
                output: base.add(OUTPUT_OFFSET) as *mut f32,
            }
        }
    }

    #[inline]
    fn header(&self) -> &SharedHeader {
        unsafe { &*self.header }
    }

    /// Initializes the header (called by the main app when creating the mapping).
    pub fn init_header(&self) {
        unsafe {
            let h = &mut *self.header;
            h.magic = MAGIC;
            h.version = VERSION;
            h.input_capacity = INPUT_CAPACITY as u32;
            h.output_capacity = OUTPUT_CAPACITY as u32;
            h.sample_rate.store(0, Ordering::Relaxed);
            h.channels.store(0, Ordering::Relaxed);
            h.block_size.store(0, Ordering::Relaxed);
            h.host_alive.store(0, Ordering::Relaxed);
            h.host_ready.store(0, Ordering::Relaxed);
            h.input_head.store(0, Ordering::Relaxed);
            h.input_tail.store(0, Ordering::Relaxed);
            h.output_head.store(0, Ordering::Relaxed);
            h.output_tail.store(0, Ordering::Relaxed);
            h.input_dropped.store(0, Ordering::Relaxed);
            h.output_dropped.store(0, Ordering::Relaxed);
        }
    }

    pub fn check_magic(&self) -> bool {
        let h = self.header();
        h.magic == MAGIC && h.version == VERSION
    }

    // -- config --
    pub fn set_config(&self, sample_rate: u32, channels: u32, block_size: u32) {
        let h = self.header();
        h.sample_rate.store(sample_rate, Ordering::Relaxed);
        h.channels.store(channels, Ordering::Relaxed);
        h.block_size.store(block_size, Ordering::Relaxed);
    }

    pub fn sample_rate(&self) -> u32 {
        self.header().sample_rate.load(Ordering::Relaxed)
    }

    pub fn channels(&self) -> u32 {
        self.header().channels.load(Ordering::Relaxed)
    }

    pub fn block_size(&self) -> u32 {
        self.header().block_size.load(Ordering::Relaxed)
    }

    // -- host liveness --
    pub fn host_heartbeat(&self) {
        self.header().host_alive.store(1, Ordering::Relaxed);
    }

    pub fn host_alive(&self) -> bool {
        self.header().host_alive.load(Ordering::Relaxed) != 0
    }

    pub fn set_host_ready(&self, ready: bool) {
        self.header()
            .host_ready
            .store(ready as u32, Ordering::Release);
    }

    pub fn is_host_ready(&self) -> bool {
        self.header().host_ready.load(Ordering::Acquire) != 0
    }

    /// Drops whatever is buffered in both rings. Called when (re)starting the
    /// host so a new session never starts with stale audio.
    pub fn reset_rings(&self) {
        let h = self.header();
        h.input_tail.store(0, Ordering::Relaxed);
        h.input_head.store(0, Ordering::Relaxed);
        h.output_tail.store(0, Ordering::Relaxed);
        h.output_head.store(0, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
    }

    // -- input ring (main app produces, host consumes) --
    /// Free space of the input ring, in frames, for the given channel count.
    pub fn input_free_frames(&self, channels: usize) -> usize {
        let h = self.header();
        free_frames(&h.input_head, &h.input_tail, INPUT_CAPACITY, channels)
    }

    /// Buffered frames in the input ring (host side view).
    pub fn input_pending_frames(&self, channels: usize) -> usize {
        let h = self.header();
        available_frames(&h.input_head, &h.input_tail, channels)
    }

    /// Pushes whole frames. Returns the number of **frames** written.
    pub fn push_input_frames(&self, samples: &[f32], channels: usize) -> usize {
        let h = self.header();
        push_frames(
            &h.input_head,
            &h.input_tail,
            &h.input_dropped,
            self.input,
            INPUT_CAPACITY,
            samples,
            channels,
        )
    }

    /// Pops whole frames. Returns the number of **frames** read into `out`.
    pub fn pop_input_frames(&self, out: &mut [f32], channels: usize) -> usize {
        let h = self.header();
        pop_frames(
            &h.input_head,
            &h.input_tail,
            self.input,
            INPUT_CAPACITY,
            out,
            channels,
        )
    }

    // -- output ring (host produces, main app consumes) --
    pub fn output_free_frames(&self, channels: usize) -> usize {
        let h = self.header();
        free_frames(&h.output_head, &h.output_tail, OUTPUT_CAPACITY, channels)
    }

    pub fn output_pending_frames(&self, channels: usize) -> usize {
        let h = self.header();
        available_frames(&h.output_head, &h.output_tail, channels)
    }

    pub fn push_output_frames(&self, samples: &[f32], channels: usize) -> usize {
        let h = self.header();
        push_frames(
            &h.output_head,
            &h.output_tail,
            &h.output_dropped,
            self.output,
            OUTPUT_CAPACITY,
            samples,
            channels,
        )
    }

    pub fn pop_output_frames(&self, out: &mut [f32], channels: usize) -> usize {
        let h = self.header();
        pop_frames(
            &h.output_head,
            &h.output_tail,
            self.output,
            OUTPUT_CAPACITY,
            out,
            channels,
        )
    }

    /// Total samples dropped on the host side (for diagnostics).
    pub fn dropped_samples(&self) -> (u64, u64) {
        let h = self.header();
        (
            h.input_dropped.load(Ordering::Relaxed),
            h.output_dropped.load(Ordering::Relaxed),
        )
    }
}

#[inline]
fn ring_used(head: &AtomicU64, tail: &AtomicU64) -> usize {
    let head_val = head.load(Ordering::Acquire);
    let tail_val = tail.load(Ordering::Acquire);
    head_val.wrapping_sub(tail_val) as usize
}

#[inline]
fn available_frames(head: &AtomicU64, tail: &AtomicU64, channels: usize) -> usize {
    ring_used(head, tail) / channels.max(1)
}

#[inline]
fn free_frames(head: &AtomicU64, tail: &AtomicU64, capacity: usize, channels: usize) -> usize {
    capacity.saturating_sub(ring_used(head, tail)) / channels.max(1)
}

/// SPSC ring push of whole frames. Returns the number of frames written.
///
/// Copies with two `copy_from_slice` calls (one per side of the wrap) instead of
/// a per-sample modulo loop, which is several times faster.
fn push_frames(
    head: &AtomicU64,
    tail: &AtomicU64,
    dropped: &AtomicU64,
    data: *mut f32,
    capacity: usize,
    samples: &[f32],
    channels: usize,
) -> usize {
    let ch = channels.max(1);
    let requested_frames = samples.len() / ch;
    if requested_frames == 0 {
        return 0;
    }

    let mask = capacity - 1;
    let head_val = head.load(Ordering::Relaxed);
    let tail_val = tail.load(Ordering::Acquire);
    let used = head_val.wrapping_sub(tail_val) as usize;
    let free = capacity.saturating_sub(used);
    let frames = requested_frames.min(free / ch);
    if frames == 0 {
        dropped.fetch_add((requested_frames * ch) as u64, Ordering::Relaxed);
        return 0;
    }

    let n = frames * ch;
    let start = (head_val as usize) & mask;
    let first = n.min(capacity - start);
    unsafe {
        let dst = std::slice::from_raw_parts_mut(data.add(start), first);
        dst.copy_from_slice(&samples[..first]);
        if n > first {
            let dst = std::slice::from_raw_parts_mut(data, n - first);
            dst.copy_from_slice(&samples[first..n]);
        }
    }
    head.store(head_val.wrapping_add(n as u64), Ordering::Release);

    if frames < requested_frames {
        dropped.fetch_add(((requested_frames - frames) * ch) as u64, Ordering::Relaxed);
    }
    frames
}

/// SPSC ring pop of whole frames. Returns the number of frames read.
fn pop_frames(
    head: &AtomicU64,
    tail: &AtomicU64,
    data: *mut f32,
    capacity: usize,
    out: &mut [f32],
    channels: usize,
) -> usize {
    let ch = channels.max(1);
    let mask = capacity - 1;
    let head_val = head.load(Ordering::Acquire);
    let tail_val = tail.load(Ordering::Relaxed);
    let used = head_val.wrapping_sub(tail_val) as usize;
    let frames = (out.len() / ch).min(used / ch);
    if frames == 0 {
        return 0;
    }

    let n = frames * ch;
    let start = (tail_val as usize) & mask;
    let first = n.min(capacity - start);
    unsafe {
        let src = std::slice::from_raw_parts(data.add(start), first);
        out[..first].copy_from_slice(src);
        if n > first {
            let src = std::slice::from_raw_parts(data, n - first);
            out[first..n].copy_from_slice(src);
        }
    }
    tail.store(tail_val.wrapping_add(n as u64), Ordering::Release);
    frames
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a `Shared` view over heap storage that outlives the view.
    fn make_shared() -> (Vec<u64>, Shared) {
        let words = TOTAL_SIZE / 8 + 8;
        let mut storage = vec![0u64; words];
        let base = storage.as_mut_ptr() as *mut u8;
        let shared = unsafe { Shared::from_ptr(base) };
        shared.init_header();
        (storage, shared)
    }

    #[test]
    fn header_roundtrip() {
        let (_keep, shared) = make_shared();
        assert!(shared.check_magic());
        shared.set_config(48_000, 2, 256);
        assert_eq!(shared.sample_rate(), 48_000);
        assert_eq!(shared.channels(), 2);
        assert_eq!(shared.block_size(), 256);
    }

    #[test]
    fn rings_move_whole_frames_only() {
        let (_keep, shared) = make_shared();
        let ch = 2;

        let samples = vec![0.5f32; INPUT_CAPACITY];
        let pushed = shared.push_input_frames(&samples, ch);
        assert_eq!(pushed * ch, INPUT_CAPACITY);
        assert_eq!(shared.push_input_frames(&[1.0; 8], ch), 0);

        // A buffer that is not a whole number of frames must never consume a
        // partial frame (that would permanently swap L/R).
        let mut out = vec![0.0f32; 101]; // odd -> 50 stereo frames
        let popped = shared.pop_input_frames(&mut out, ch);
        assert_eq!(popped, 50);
        assert_eq!(shared.input_pending_frames(ch), INPUT_CAPACITY / ch - 50);
    }

    #[test]
    fn output_ring_roundtrip_preserves_order() {
        let (_keep, shared) = make_shared();
        let ch = 2;
        let frames = 64;
        let mut sent = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            sent.push(i as f32);
            sent.push(-(i as f32));
        }
        assert_eq!(shared.push_output_frames(&sent, ch), frames);

        let mut out = vec![0.0f32; frames * ch];
        assert_eq!(shared.pop_output_frames(&mut out, ch), frames);
        assert_eq!(out, sent);
    }

    #[test]
    fn ring_wraps_without_corruption() {
        let (_keep, shared) = make_shared();
        let ch = 2;
        let mut out = vec![0.0f32; 256 * ch];
        for round in 0..64u32 {
            let mut sent = Vec::with_capacity(256 * ch);
            for i in 0..256u32 {
                let v = (round * 256 + i) as f32;
                sent.push(v);
                sent.push(v);
            }
            assert_eq!(shared.push_output_frames(&sent, ch), 256);
            assert_eq!(shared.pop_output_frames(&mut out, ch), 256);
            assert_eq!(out, sent, "round {round}");
        }
    }

    #[test]
    fn reset_rings_clears_buffered_audio() {
        let (_keep, shared) = make_shared();
        shared.push_output_frames(&[0.25; 64], 2);
        assert_eq!(shared.output_pending_frames(2), 32);
        shared.reset_rings();
        assert_eq!(shared.output_pending_frames(2), 0);
    }
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    /// The app and the helper are separate binaries, so whatever these enums look
    /// like has to survive the JSON trip - otherwise one side silently rejects the
    /// other ("invalid command" in the host, a slot stuck on "loading…" in the UI).
    #[test]
    fn every_command_round_trips_through_json() {
        let commands = [
            HostCommand::Load {
                slot: 3,
                path: "C:\\VST\\x.dll".to_string(),
                revision: 7,
                state_from: None,
                values: None,
            },
            HostCommand::Load {
                slot: 3,
                path: "C:\\VST\\x.dll".to_string(),
                revision: 8,
                state_from: Some(SlotStateRef {
                    path: "C:\\VST\\y.dll".to_string(),
                    slot: 1,
                }),
                values: None,
            },
            // A preset load carries the whole parameter set over the pipe.
            HostCommand::Load {
                slot: 4,
                path: "C:\\VST\\z.dll".to_string(),
                revision: 10,
                state_from: None,
                values: Some(vec![0.0, 0.25, 1.0]),
            },
            HostCommand::Remove {
                slot: 1,
                revision: 9,
            },
            HostCommand::OpenEditor { slot: 0 },
            HostCommand::CloseEditor { slot: 0 },
            HostCommand::SetParam {
                slot: 2,
                index: 4,
                value: 0.5,
            },
            HostCommand::SaveState { slot: 5 },
            HostCommand::DumpState {
                slot: 5,
                revision: 11,
            },
            HostCommand::Quit,
        ];

        for command in commands {
            let json = serde_json::to_string(&command).expect("serialise a command");
            let back: HostCommand =
                serde_json::from_str(&json).unwrap_or_else(|err| panic!("{json}: {err}"));
            assert_eq!(format!("{command:?}"), format!("{back:?}"));
        }
    }

    #[test]
    fn every_event_round_trips_through_json() {
        let events = [
            HostEvent::Ready {
                protocol: PROTOCOL_VERSION,
            },
            HostEvent::Loaded {
                slot: 1,
                name: "X".to_string(),
                revision: 3,
            },
            HostEvent::LoadError {
                slot: 1,
                message: "boom".to_string(),
                revision: 4,
            },
            HostEvent::Removed {
                slot: 1,
                revision: 5,
            },
            HostEvent::State {
                slot: 1,
                revision: 6,
                values: vec![0.5, 1.0],
            },
            HostEvent::EditorOpened { slot: 1 },
            HostEvent::EditorClosed { slot: 1 },
            HostEvent::EditorError {
                slot: 1,
                message: "boom".to_string(),
            },
            HostEvent::Error {
                message: "boom".to_string(),
            },
        ];

        for event in events {
            let json = serde_json::to_string(&event).expect("serialise an event");
            let back: HostEvent =
                serde_json::from_str(&json).unwrap_or_else(|err| panic!("{json}: {err}"));
            assert_eq!(format!("{event:?}"), format!("{back:?}"));
        }
    }

    /// A helper built before `revision` existed must not hang the rack.
    #[test]
    fn a_legacy_event_without_a_revision_still_parses() {
        let event: HostEvent = serde_json::from_str(r#"{"event":"loaded","slot":0,"name":"X"}"#)
            .expect("a legacy event must still parse");
        match event {
            HostEvent::Loaded { revision, .. } => assert_eq!(revision, 0),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    /// A helper that predates the protocol field must still be recognised as
    /// outdated instead of being silently ignored.
    #[test]
    fn a_legacy_ready_event_reports_protocol_zero() {
        let event: HostEvent =
            serde_json::from_str(r#"{"event":"ready"}"#).expect("a legacy ready must parse");
        match event {
            HostEvent::Ready { protocol } => assert_eq!(protocol, 0),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    /// Slot indices stay 0-based on the wire; the numbers in front of the user
    /// are 1-based, so the translation lives in exactly one place.
    #[test]
    fn slot_numbers_start_at_one() {
        assert_eq!(slot_no(0), 1);
        assert_eq!(slot_no(MAX_SLOTS - 1), MAX_SLOTS);
    }
}

