//! Real-time audio engine: capture -> DSP -> (out-of-process VST) -> monitor.
//!
//! Design rules that keep this glitch free:
//!
//! * **Nothing but ring-buffer copies runs on the device callbacks.** Effects and
//!   the VST round trip run on a dedicated worker thread; a slow denoiser or a
//!   slow plugin can therefore never stall capture or playback.
//! * **Everything is frame aligned.** Interleaved audio is only ever moved in
//!   whole frames, so the L/R phase can never shift (that alone used to turn the
//!   output into harsh noise).
//! * **A real jitter buffer.** The output ring is primed before playback starts
//!   and kept near a target fill level, so the two independent device clocks
//!   cannot starve the output callback.
//! * **Fixed processing blocks.** The VST host always sees exactly `block`
//!   frames, never a variable amount with stale samples at the end.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, SupportedStreamConfig};
use parking_lot::Mutex;
use rtrb::{Consumer, Producer, RingBuffer};

use crate::audio::channels::{InputChannelMode, fold_frame};
use crate::audio::dsp::{DspChain, DspCommand, DspState, DspStatus, MAX_DSP_SLOTS};
use crate::audio::effects::EffectKind;
use crate::audio::host::{HostManager, VstIo, VstStatus};
use crate::audio::trust;
use crate::audio::rt;

/// Preferred sample rate. Many VST plugins assume it, and 48 kHz is what most
/// audio interfaces run at.
const TARGET_SAMPLE_RATE: u32 = 48_000;
/// The internal bus is mono or stereo; more device channels are downmixed.
const MAX_PIPELINE_CHANNELS: usize = 2;
/// VST2 requires plugins to be prepared for at least 64 frames per block.
const MIN_BLOCK: u32 = 64;
const MAX_BLOCK: u32 = 2048;
/// Configuration the host is started with when the rack is restored (a preset)
/// before the pipeline runs. `start()` replaces it with the real sample rate and
/// block size and reloads the chain from the per-slot snapshots.
const IDLE_VST_RATE: u32 = TARGET_SAMPLE_RATE;
const IDLE_VST_CHANNELS: u32 = MAX_PIPELINE_CHANNELS as u32;
const IDLE_VST_BLOCK: u32 = 512;
/// How much unprocessed audio may pile up in front of the VST host before the
/// producer starts dropping (frames x blocks). Two blocks keeps the round trip
/// short; anything larger just adds latency.
const MAX_PENDING_VST_BLOCKS: usize = 2;
/// Crossfade length for the drift correction splice and for fade-outs.
const SLIP_FADE: usize = 32;
/// Room for the UI -> worker DSP commands. Commands are tiny and the worker
/// drains them every iteration, so this is far more than a UI can produce.
const DSP_COMMAND_CAPACITY: usize = 256;

/// Counters shared between the callbacks, the worker and the UI.
#[derive(Default)]
struct EngineStats {
    input_xruns: AtomicU64,
    dropped_input: AtomicU64,
    drift_corrections: AtomicU64,
    latency_ms: AtomicU32,
    block_frames: AtomicU32,
    sample_rate: AtomicU32,
    channels: AtomicU32,
    /// Level the capture callback last measured (0.0 ..= 1.0). It is what the
    /// microphone level bar shows while the pipeline runs - the very signal the
    /// voice is made of, not a second stream on the same device.
    input_peak: AtomicU32,
}

impl EngineStats {
    /// Last measured microphone level (0.0 ..= 1.0).
    fn input_peak(&self) -> f32 {
        f32::from_bits(self.input_peak.load(Ordering::Relaxed))
    }
}

/// Which role a playback stream plays (for the UI and for the diagnostics).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SinkRole {
    /// Local monitoring (headphones / speakers).
    Monitor,
    /// Everything else, typically a virtual cable that other applications read.
    Output,
}

impl SinkRole {
    fn as_str(self) -> &'static str {
        match self {
            SinkRole::Monitor => "monitor",
            SinkRole::Output => "output",
        }
    }
}

/// Per-stream counters, so the UI can show which destination is unhappy.
struct SinkCounters {
    name: String,
    role: SinkRole,
    xruns: AtomicU64,
    dropped: AtomicU64,
    rebuffers: AtomicU64,
    /// Times the destination fell behind so far that the stale backlog had to be
    /// dropped to get the latency back to the target.
    resyncs: AtomicU64,
    /// Target fill level of the ring in frames. Grows when the destination
    /// starves, so a busy machine ends up with a bigger safety margin instead of
    /// endless dropouts.
    /// Set when the device reported an error: the stream is gone, so feeding it
    /// only burns CPU.
    dead: AtomicBool,
    target_frames: AtomicU32,
    /// The first callbacks always starve a little: the host process, its threads
    /// and the device streams are still spinning up. Those are not glitches the
    /// user hears at the very start of a session, so they are not counted - but
    /// anything after the warm-up is.
    started: Instant,
}

/// How long the first callbacks are treated as "warming up".
const SINK_WARMUP: Duration = Duration::from_millis(400);

impl SinkCounters {
    fn new(name: String, role: SinkRole, target_frames: usize) -> Arc<Self> {
        Arc::new(Self {
            name,
            role,
            xruns: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            rebuffers: AtomicU64::new(0),
            resyncs: AtomicU64::new(0),
            dead: AtomicBool::new(false),
            target_frames: AtomicU32::new(target_frames as u32),
            started: Instant::now(),
        })
    }

    fn target(&self) -> usize {
        self.target_frames.load(Ordering::Relaxed) as usize
    }

    fn warmed_up(&self) -> bool {
        self.started.elapsed() >= SINK_WARMUP
    }

    /// Counters that behave as if the stream has already been running for a
    /// while, so unit tests can exercise the steady-state accounting.
    #[cfg(test)]
    fn for_test(name: &str, role: SinkRole, target_frames: usize) -> Arc<Self> {
        let started = Instant::now()
            .checked_sub(SINK_WARMUP * 2)
            .unwrap_or_else(Instant::now);
        Arc::new(Self {
            name: name.to_string(),
            role,
            xruns: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            rebuffers: AtomicU64::new(0),
            resyncs: AtomicU64::new(0),
            dead: AtomicBool::new(false),
            target_frames: AtomicU32::new(target_frames as u32),
            started,
        })
    }

    /// Called from the audio callback when it could not fill its buffer.
    fn grew_after_starve(&self, period: usize) {
        let current = self.target();
        let next = (current + period / 2).min(period * 4);
        self.target_frames.store(next as u32, Ordering::Relaxed);
    }
}

/// One playback destination plus its diagnostics counters.
struct SinkStream {
    stream: cpal::Stream,
    counters: Arc<SinkCounters>,
}

/// Diagnostics for a single destination.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SinkReport {
    pub name: String,
    pub role: String,
    pub xruns: u64,
    pub dropped: u64,
    /// Times the stale backlog had to be dropped to restore the latency.
    pub resyncs: u64,
}

/// Snapshot of the engine state for the UI.
#[derive(Debug, Clone, serde::Serialize)]
pub struct AudioStats {
    pub running: bool,
    pub sample_rate: u32,
    pub block_frames: u32,
    pub channels: u32,
    pub latency_ms: f32,
    pub input_xruns: u64,
    pub output_xruns: u64,
    pub dropped_input: u64,
    pub dropped_output: u64,
    pub drift_corrections: u64,
    /// "Hear myself": whether the local monitor currently carries the voice.
    /// Meaningless when no monitor sink is open (see `sinks`).
    pub monitor_enabled: bool,
    /// Level of "hear myself" (`1.0` = unchanged). What the slider under the switch
    /// shows, and the value a restart starts from.
    pub monitor_gain: f32,
    /// One entry per playback stream.
    pub sinks: Vec<SinkReport>,
    /// Peak level measured on the virtual cable's recording side, if one is
    /// being monitored (proves the audio really reaches the other application).
    pub cable_peak: Option<f32>,
}

#[derive(Debug, Clone, Copy)]
struct PipelineConfig {
    sample_rate: u32,
    channels: usize,
    block: usize,
}

/// Manages the real-time audio pipeline: capture -> DSP -> monitor.
pub struct AudioEngine {
    inner: Mutex<EngineInner>,
    vst: Arc<HostManager>,
    stats: Arc<EngineStats>,
    /// "Hear myself": whether the voice is also routed to the local monitor.
    ///
    /// Lives outside `EngineInner` so it survives a restart (the UI sends it once
    /// and the next session starts with the same choice). The worker streams stay
    /// open either way: muting only replaces the samples with silence, so toggling
    /// it back is instant.
    monitor: Arc<AtomicBool>,
    /// How loud "hear myself" is, `0.0 ..= 2.0` (`f32` bits in an `AtomicU32`).
    ///
    /// Only the monitor sink is scaled by this: the virtual output keeps its own
    /// level, so turning the voice down in the headphones never changes what Discord
    /// or OBS receives - the same idea as the panel's "Headphones" slider.
    monitor_gain: Arc<AtomicU32>,
    /// Preview capture that feeds the microphone level bar under the input
    /// picker while the pipeline is stopped (`start_mic_monitor`). It lives in
    /// its own lock, so opening or closing it never blocks the pipeline.
    mic_monitor: Mutex<Option<MicMonitor>>,
    /// Plugins the user has picked themselves; a preset may only restore those
    /// (see `audio/trust.rs` and `SECURITY-AUDIT.md`, S-2).
    trust: trust::Trust,
}

struct EngineInner {
    input: Option<cpal::Stream>,
    sinks: Vec<SinkStream>,
    /// Optional level meter on the virtual cable's recording endpoint.
    cable_monitor: Option<CableMonitor>,
    /// Built-in effect chain: which effect sits in which slot and with which
    /// values. This is the *desired* state (presets and `dsp_status` read it);
    /// the worker thread owns the live instances.
    dsp: DspState,
    /// Carries the changes above to the worker. `None` while nothing runs -
    /// `start()` then builds the chain straight from `dsp`.
    dsp_commands: Option<Producer<DspCommand>>,
    config: Option<PipelineConfig>,
    stop: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
}

impl EngineInner {
    /// Hands one DSP change to the worker.
    ///
    /// Without a running pipeline there is nothing to update: the chain is built
    /// from `dsp` on the next `start()`, so dropping the command loses nothing.
    fn send_dsp(&mut self, command: DspCommand) {
        if let Some(tx) = self.dsp_commands.as_mut() {
            if tx.push(command).is_err() {
                // Only a stalled/killed worker can fill the queue; the mirror is
                // still correct, so the chain is rebuilt from it on restart.
                eprintln!("[audio] dsp command queue is full");
            }
        }
    }
}

/// Capture stream that measures what actually arrives on the cable, i.e. what
/// the other application (Discord, OBS, ...) will record.
struct CableMonitor {
    _stream: cpal::Stream,
    peak: Arc<AtomicU32>,
}

impl CableMonitor {
    fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }
}

/// Preview capture on the selected microphone, used only by the level bar under
/// the input picker while the pipeline is stopped.
///
/// It measures and throws the samples away, so it can never leak into the voice
/// path. The stream is closed again as soon as the pipeline starts (the real
/// capture publishes its own level) or the window goes to the tray.
struct MicMonitor {
    /// Device the stream is open on: reopening an identical request would blink
    /// the bar for nothing.
    device: String,
    _stream: cpal::Stream,
    peak: Arc<AtomicU32>,
}

impl MicMonitor {
    fn peak(&self) -> f32 {
        f32::from_bits(self.peak.load(Ordering::Relaxed))
    }
}

impl AudioEngine {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(EngineInner {
                input: None,
                sinks: Vec::new(),
                cable_monitor: None,
                dsp: DspState::new(),
                dsp_commands: None,
                config: None,
                stop: None,
                worker: None,
            }),
            vst: Arc::new(HostManager::new()),
            stats: Arc::new(EngineStats::default()),
            // Off until something turns it on: the monitor plays on the default
            // playback device, which is exactly the endpoint a Discord screen share
            // records, and hearing yourself during a call is rarely wanted. The
            // window's "Hear myself" switch (remembered in its preferences) is the
            // one that sets it.
            monitor: Arc::new(AtomicBool::new(false)),
            // 1.0: the monitor used to have no level control at all, so this keeps
            // the sound of a session that never touched the slider.
            monitor_gain: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            mic_monitor: Mutex::new(None),
            trust: trust::Trust::load(),
        }
    }

    /// Starts the pipeline.
    ///
    /// * `monitor` - local monitoring device (headphones/speakers), optional.
    /// * `output` - extra destination such as a virtual cable, optional.
    /// * `input_channels` - which device channels feed the bus (see
    ///   [`InputChannelMode`]): a mono microphone on a stereo endpoint has to be
    ///   copied into both bus channels or it is only heard on one side.
    ///
    /// At least one of the destinations must be given; the processed audio is
    /// written to every destination independently (own ring buffer, own clock
    /// domain).
    pub fn start(
        &self,
        input_name: &str,
        monitor: Option<&str>,
        output: Option<&str>,
        buffer_size: u32,
        input_channels: InputChannelMode,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock();

        // Reconfiguring always means a full restart.
        teardown(&mut inner);

        // The level-bar preview holds the same microphone the pipeline is about
        // to open; it closes first and the meter switches to the capture levels
        // of the pipeline itself (`mic_level`).
        self.stop_mic_monitor();

        let host = cpal::default_host();
        let input_device = pick_input_device(&host, input_name)?;

        let monitor = monitor.filter(|name| !name.trim().is_empty());
        let output = output.filter(|name| !name.trim().is_empty());
        if monitor.is_none() && output.is_none() {
            return Err("select at least one destination (monitor or virtual output)".to_string());
        }

        let block = buffer_size.clamp(MIN_BLOCK, MAX_BLOCK);

        // The microphone decides the pipeline sample rate; every destination is
        // asked for the same rate so all streams share a nominal clock.
        let input_config = pick_config(&input_device, true, TARGET_SAMPLE_RATE)?;
        let sample_rate = input_config.sample_rate();

        let device_input_channels = input_config.channels() as usize;
        let channels = device_input_channels.min(MAX_PIPELINE_CHANNELS).max(1);
        let block_frames = block as usize;
        let config = PipelineConfig {
            sample_rate,
            channels,
            block: block_frames,
        };

        eprintln!(
            "[audio] in: {sample_rate} Hz / {device_input_channels} ch ({:?}), bus: {channels} ch \
             from {:?}, block: {block_frames}, monitor: {monitor:?}, output: {output:?}",
            input_config.sample_format(),
            input_channels.as_str(),
        );

        // Destinations are opened one by one: a broken virtual cable must not
        // stop local monitoring from working.
        let mut destinations: Vec<(String, SinkRole)> = Vec::new();
        if let Some(name) = monitor {
            destinations.push((name.to_string(), SinkRole::Monitor));
        }
        if let Some(name) = output {
            if Some(name) != monitor {
                destinations.push((name.to_string(), SinkRole::Output));
            }
        }

        let capacity = (block_frames * 16).max(4096) * channels;
        let mut sink_streams: Vec<SinkStream> = Vec::new();
        let mut sink_handles: Vec<SinkHandle> = Vec::new();
        let mut failures: Vec<String> = Vec::new();

        for (name, role) in destinations {
            match build_sink(
                &host,
                &name,
                role,
                sample_rate,
                block,
                channels,
                capacity,
            ) {
                Ok((stream, handle, counters)) => {
                    sink_streams.push(SinkStream { stream, counters });
                    sink_handles.push(handle);
                    eprintln!("[audio] sink '{name}' opened as {}", role.as_str());
                }
                Err(err) => {
                    eprintln!("[audio] sink '{name}' failed: {err}");
                    failures.push(format!("{name}: {err}"));
                }
            }
        }

        if sink_handles.is_empty() {
            return Err(format!(
                "no playback device could be opened - {}",
                failures.join("; ")
            ));
        }

        let (input_stream, mic_consumer) = build_input(
            &input_device,
            input_config,
            block,
            device_input_channels,
            channels,
            input_channels,
            capacity,
            Arc::clone(&self.stats),
        )?;

        // Start the destinations *before* the worker exists: a stream that
        // refuses to start must not be fed by a worker whose consumer will never
        // read, which would spin at full speed and throw everything away.
        let mut alive_streams: Vec<SinkStream> = Vec::new();
        let mut alive_handles: Vec<SinkHandle> = Vec::new();
        for (stream, handle) in sink_streams.into_iter().zip(sink_handles) {
            match stream.stream.play() {
                Ok(()) => {
                    alive_streams.push(stream);
                    alive_handles.push(handle);
                }
                Err(err) => failures.push(format!("{}: {err}", stream.counters.name)),
            }
        }
        if alive_handles.is_empty() {
            return Err(format!(
                "no playback device could be started - {}",
                failures.join("; ")
            ));
        }

        // The device period is known now; it feeds the latency estimate below.
        let max_period = alive_handles
            .iter()
            .map(|sink| sink.period_frames)
            .max()
            .unwrap_or(block_frames);

        // The out-of-process VST stage. If it cannot start we keep working in
        // bypass mode instead of failing the whole pipeline.
        let vst = self
            .vst
            .ensure_started(sample_rate, channels as u32, block_frames as u32);

        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let stop = Arc::clone(&stop);
            let stats = Arc::clone(&self.stats);
            let monitor = Arc::clone(&self.monitor);
            let monitor_gain = Arc::clone(&self.monitor_gain);
            let vst_manager = Some(Arc::clone(&self.vst));
            // The built-in effects start from the desired state and are kept up
            // to date through this ring buffer, so the worker never takes a lock.
            let dsp = DspChain::from_state(&inner.dsp, sample_rate, channels, block_frames * 4);
            let (dsp_tx, dsp_rx) = RingBuffer::<DspCommand>::new(DSP_COMMAND_CAPACITY);
            inner.dsp_commands = Some(dsp_tx);
            thread::spawn(move || {
                worker_loop(
                    mic_consumer,
                    alive_handles,
                    dsp,
                    dsp_rx,
                    monitor,
                    monitor_gain,
                    vst,
                    vst_manager,
                    config,
                    stats,
                    stop,
                )
            })
        };

        if let Err(err) = input_stream.play() {
            stop.store(true, Ordering::Release);
            return Err(format!("failed to start input stream: {err}"));
        }

        // Level meter on the cable's recording side: it shows exactly what the
        // other application (Discord, OBS, ...) is going to record.
        let cable_monitor = alive_streams
            .iter()
            .find(|sink| sink.counters.role == SinkRole::Output)
            .map(|sink| sink.counters.name.clone())
            .and_then(|name| match build_cable_monitor(&host, &name) {
                Ok((monitor, input_name)) => {
                    eprintln!("[audio] measuring the virtual output through '{input_name}'");
                    Some(monitor)
                }
                Err(err) => {
                    eprintln!("[audio] cable level meter unavailable: {err}");
                    None
                }
            });

        // Rough end-to-end estimate: the sink prefill (four periods plus a block),
        // the WASAPI buffer of the device (about one period) and one capture
        // period.
        // Rough end-to-end estimate: the sink prefill (four periods plus a block),
        // the WASAPI buffer of the device (about one period) and one capture
        // period - plus whatever the built-in effects add (the pitch shifter and
        // the denoiser have lookahead, the others are delay free).
        let dsp_latency = inner.dsp.latency_frames(sample_rate);
        let latency_frames = (max_period * 5 + block_frames * 2 + dsp_latency) as f32;
        self.stats.latency_ms.store(
            (latency_frames * 1000.0 / sample_rate as f32).to_bits(),
            Ordering::Relaxed,
        );
        self.stats
            .sample_rate
            .store(sample_rate, Ordering::Relaxed);
        self.stats
            .block_frames
            .store(block_frames as u32, Ordering::Relaxed);
        self.stats
            .channels
            .store(channels as u32, Ordering::Relaxed);

        inner.input = Some(input_stream);
        inner.sinks = alive_streams;
        inner.cable_monitor = cable_monitor;
        inner.config = Some(config);
        inner.stop = Some(stop);
        inner.worker = Some(worker);

        if failures.is_empty() {
            Ok(())
        } else {
            // Partial success: the pipeline runs, but tell the user what failed.
            Err(format!("running, but {}", failures.join("; ")))
        }
    }

    pub fn stop(&self) -> Result<(), String> {
        // Stopping is a natural checkpoint: keep the plugin settings on disk so
        // the rack comes back the way it was.
        self.vst.save_all();
        {
            let mut inner = self.inner.lock();
            teardown(&mut inner);
        }
        // Otherwise the host process outlives the pipeline and keeps the loaded
        // plugins (their native code, their memory) and the shared mapping alive
        // until the app quits (SECURITY-AUDIT.md, S-20). `start()` brings it back
        // and restores the chain from the per-slot snapshots.
        self.vst.shutdown();
        Ok(())
    }

    // --- Microphone level bar ------------------------------------------------
    //
    // "Is the microphone picking anything up, and how loud is it?" has to be
    // answerable *before* Start is pressed, so the pipeline cannot be the only
    // source: while it is stopped the window opens a preview capture on the
    // selected device. While it runs the preview is closed and the meter reads
    // the level of the real capture instead - one device, one stream.

    /// Opens (or keeps) a preview capture on `input_name` for the level bar.
    ///
    /// An empty name means the system default microphone, like `start()`.
    pub fn start_mic_monitor(&self, input_name: &str) -> Result<(), String> {
        // Already metering this very device: keep the stream. Reopening it
        // would blink the bar every time the window is re-shown.
        let already_open = self
            .mic_monitor
            .lock()
            .as_ref()
            .map(|monitor| monitor.device == input_name)
            .unwrap_or(false);
        if already_open {
            return Ok(());
        }
        // Build first, swap afterwards: WASAPI takes a moment to spin a device
        // up and the lock must not be held while it does.
        let monitor = build_mic_monitor(&cpal::default_host(), input_name)?;
        *self.mic_monitor.lock() = Some(monitor);
        Ok(())
    }

    /// Closes the preview capture: the bar then shows the pipeline's level, or
    /// nothing at all when the pipeline is stopped too.
    pub fn stop_mic_monitor(&self) {
        *self.mic_monitor.lock() = None;
    }

    /// Level of the microphone for the bar under the input picker (0.0 ..= 1.0).
    ///
    /// A running pipeline wins: its capture is the signal the voice is actually
    /// made of. Without it the preview stream is asked, and when neither exists
    /// (no device picked, preview not started yet) there is nothing to show.
    pub fn mic_level(&self) -> Option<f32> {
        // Lock order matters, and it is always `inner` then `mic_monitor`
        // (`start` closes the preview while holding `inner`).
        let pipeline_runs = {
            let inner = self.inner.lock();
            inner.input.is_some()
        };
        if pipeline_runs {
            return Some(self.stats.input_peak());
        }
        self.mic_monitor
            .lock()
            .as_ref()
            .map(|monitor| monitor.peak())
    }

    // --- Built-in DSP chain -------------------------------------------------
    //
    // The UI drives the chain slot by slot; every change updates the desired
    // state (`inner.dsp`, what presets store) and is forwarded to the worker,
    // which owns the live effect instances.

    /// Master switch of the "DSP effects" card. Default is off.
    pub fn set_dsp_enabled(&self, enabled: bool) -> Result<(), String> {
        let mut inner = self.inner.lock();
        inner.dsp.enabled = enabled;
        inner.send_dsp(DspCommand::Enable(enabled));
        Ok(())
    }

    /// Puts a built-in effect into a slot, replacing whatever was there.
    pub fn load_dsp(&self, slot: usize, kind: EffectKind) -> Result<(), String> {
        let mut inner = self.inner.lock();
        inner.dsp.load(slot, kind)?;
        let params = inner
            .dsp
            .slots
            .get(slot)
            .and_then(|slot| slot.as_ref())
            .map(|slot| slot.params.clone())
            .unwrap_or_default();
        inner.send_dsp(DspCommand::Load { slot, kind, params });
        Ok(())
    }

    pub fn remove_dsp(&self, slot: usize) -> Result<(), String> {
        let mut inner = self.inner.lock();
        inner.dsp.remove(slot)?;
        inner.send_dsp(DspCommand::Remove { slot });
        Ok(())
    }

    /// Moves an effect to another slot (drag and drop / Alt+arrows in the rack).
    pub fn move_dsp(&self, from: usize, to: usize) -> Result<(), String> {
        let mut inner = self.inner.lock();
        inner.dsp.move_slot(from, to)?;
        inner.send_dsp(DspCommand::Move { from, to });
        Ok(())
    }

    /// Sets one knob of one slot. The value is clamped by `DspState`, and the
    /// clamped value is what the worker gets.
    pub fn set_dsp_param(&self, slot: usize, index: usize, value: f32) -> Result<(), String> {
        let mut inner = self.inner.lock();
        inner.dsp.set_param(slot, index, value)?;
        let value = inner
            .dsp
            .slots
            .get(slot)
            .and_then(|slot| slot.as_ref())
            .and_then(|slot| slot.params.get(index).copied())
            .unwrap_or(value);
        inner.send_dsp(DspCommand::Param { slot, index, value });
        Ok(())
    }

    /// Everything the UI needs to draw the rack and the sliders.
    pub fn dsp_status(&self) -> DspStatus {
        let inner = self.inner.lock();
        inner.dsp.status(self.status_sample_rate())
    }

    /// The whole chain - this is what a preset saves.
    pub fn dsp_state(&self) -> DspState {
        self.inner.lock().dsp.clone()
    }

    /// Replaces the whole chain (loading a preset, or migrating the settings an
    /// old preset stored as two global switches). Slots the state does not use
    /// are emptied, like the VST rack does on a preset load.
    pub fn apply_dsp_state(&self, mut state: DspState) -> Result<(), String> {
        state.slots.resize(MAX_DSP_SLOTS, None);
        let mut inner = self.inner.lock();
        for slot in 0..MAX_DSP_SLOTS {
            if state.slots[slot].is_some() {
                continue;
            }
            if inner.dsp.slots.get(slot).and_then(|slot| slot.as_ref()).is_some() {
                inner.dsp.remove(slot)?;
                inner.send_dsp(DspCommand::Remove { slot });
            }
        }
        for (slot, entry) in state.slots.iter().enumerate() {
            let Some(entry) = entry else { continue };
            inner.dsp.load_slot(slot, entry.clone())?;
            let params = inner
                .dsp
                .slots
                .get(slot)
                .and_then(|slot| slot.as_ref())
                .map(|slot| slot.params.clone())
                .unwrap_or_default();
            inner.send_dsp(DspCommand::Load {
                slot,
                kind: entry.kind,
                params,
            });
        }
        inner.dsp.enabled = state.enabled;
        inner.send_dsp(DspCommand::Enable(state.enabled));
        Ok(())
    }

    /// Sample rate the effects are (or will be) running at.
    fn status_sample_rate(&self) -> u32 {
        let rate = self.stats.sample_rate.load(Ordering::Relaxed);
        if rate == 0 {
            TARGET_SAMPLE_RATE
        } else {
            rate
        }
    }

    /// Turns local monitoring ("hear myself") on or off.
    ///
    /// This works live and never touches the streams: the monitor keeps running
    /// with silence while it is off, so the virtual output - and therefore
    /// Discord - is completely unaffected, and turning it back on does not
    /// re-prime the buffer.
    pub fn set_monitor(&self, enabled: bool) -> Result<(), String> {
        self.monitor.store(enabled, Ordering::Relaxed);
        Ok(())
    }

    pub fn monitor_enabled(&self) -> bool {
        self.monitor.load(Ordering::Relaxed)
    }

    /// Sets the "hear myself" level (`0.0 ..= 2.0`, i.e. 150 % is 1.5).
    ///
    /// Live, like the on/off switch: the worker reads the atomic on every block, so
    /// nothing is re-primed and the cable is never touched.
    pub fn set_monitor_gain(&self, gain: f32) {
        let gain = gain.clamp(0.0, 2.0);
        self.monitor_gain.store(gain.to_bits(), Ordering::Relaxed);
    }

    pub fn monitor_gain(&self) -> f32 {
        f32::from_bits(self.monitor_gain.load(Ordering::Relaxed))
    }

    pub fn load_vst(&self, slot: usize, path: &str) -> Result<(), String> {
        self.vst.load(slot, path)?;
        // Picking a plugin in the list is the explicit action that allows presets
        // to restore it later (see `audio/trust.rs`, SECURITY-AUDIT.md S-2).
        if self.trust.trust(path) {
            eprintln!("[vst] '{path}' is now trusted, presets may restore it");
        }
        Ok(())
    }

    /// True when the user has loaded this very plugin by hand before.
    pub fn plugin_trusted(&self, path: &str) -> bool {
        self.trust.is_trusted(path)
    }

    /// How many plugins the trust list remembers (About tab, diagnostics).
    pub fn trusted_plugin_count(&self) -> usize {
        self.trust.len()
    }

    pub fn remove_vst(&self, slot: usize) -> Result<(), String> {
        self.vst.remove(slot)
    }

    /// Moves a plugin to another slot (drag and drop in the plugin rack).
    pub fn move_vst(&self, from: usize, to: usize) -> Result<(), String> {
        self.vst.move_slot(from, to)
    }

    /// Slots that currently hold a plugin: `(slot, plugin name, path)`.
    ///
    /// This is what a preset is built from, together with the values below.
    pub fn vst_slots(&self) -> Vec<(usize, String, String)> {
        self.vst.loaded_slots()
    }

    /// Current parameter values of a slot's plugin (normalized VST2 values).
    pub fn dump_vst_params(&self, slot: usize) -> Result<Vec<f32>, String> {
        self.vst.dump_state(slot)
    }

    /// Loads a plugin and applies `values` instead of the slot's saved snapshot
    /// (that is how a preset brings its plugins back without touching the state
    /// the rack keeps for the slot itself).
    ///
    /// The host is started on demand: a preset is usually applied right after the
    /// app opens, when the pipeline - and therefore the host - is not running yet.
    pub fn load_vst_with_values(
        &self,
        slot: usize,
        path: &str,
        values: Vec<f32>,
    ) -> Result<(), String> {
        self.ensure_vst_host()?;
        self.vst.load_with_values(slot, path, values)
    }

    /// Makes sure the plugin host process exists, so the rack can be restored
    /// before the audio pipeline is started.
    ///
    /// The host is opened with a neutral configuration here; `start()` reconfigures
    /// it for the real sample rate and block size and reloads the chain from the
    /// per-slot snapshots.
    pub fn ensure_vst_host(&self) -> Result<(), String> {
        if self.vst.alive() {
            return Ok(());
        }
        self.vst
            .ensure_started(IDLE_VST_RATE, IDLE_VST_CHANNELS, IDLE_VST_BLOCK)
            .map(|_| ())
            .ok_or_else(|| "the plugin host could not be started".to_string())
    }

    /// Persists the settings of every loaded plugin (called when the app exits).
    pub fn save_vst_state(&self) {
        self.vst.save_all();
    }

    /// Flushes the plugin settings and shuts the host process down.
    pub fn shutdown_vst_host(&self) {
        self.vst.shutdown();
    }

    pub fn open_vst_editor(&self, slot: usize) -> Result<(), String> {
        self.vst.open_editor(slot)
    }

    pub fn close_vst_editor(&self, slot: usize) -> Result<(), String> {
        self.vst.close_editor(slot)
    }

    pub fn vst_status(&self) -> VstStatus {
        self.vst.status()
    }

    pub fn vst_host_pid(&self) -> Option<u32> {
        self.vst.host_pid()
    }

    pub fn audio_stats(&self) -> AudioStats {
        let inner = self.inner.lock();
        let sinks: Vec<SinkReport> = inner
            .sinks
            .iter()
            .map(|sink| SinkReport {
                name: sink.counters.name.clone(),
                role: sink.counters.role.as_str().to_string(),
                xruns: sink.counters.xruns.load(Ordering::Relaxed),
                dropped: sink.counters.dropped.load(Ordering::Relaxed),
                resyncs: sink.counters.resyncs.load(Ordering::Relaxed),
            })
            .collect();
        AudioStats {
            running: inner.input.is_some(),
            sample_rate: self.stats.sample_rate.load(Ordering::Relaxed),
            block_frames: self.stats.block_frames.load(Ordering::Relaxed),
            channels: self.stats.channels.load(Ordering::Relaxed),
            latency_ms: f32::from_bits(self.stats.latency_ms.load(Ordering::Relaxed)),
            input_xruns: self.stats.input_xruns.load(Ordering::Relaxed),
            output_xruns: sinks.iter().map(|sink| sink.xruns).sum(),
            dropped_input: self.stats.dropped_input.load(Ordering::Relaxed),
            dropped_output: sinks.iter().map(|sink| sink.dropped).sum(),
            drift_corrections: self.stats.drift_corrections.load(Ordering::Relaxed),
            monitor_enabled: self.monitor.load(Ordering::Relaxed),
            monitor_gain: self.monitor_gain(),
            sinks,
            cable_peak: inner.cable_monitor.as_ref().map(|monitor| monitor.peak()),
        }
    }
}

/// Stops the streams and joins the worker thread.
fn teardown(inner: &mut EngineInner) {
    inner.cable_monitor = None;
    for sink in inner.sinks.drain(..) {
        let _ = sink.stream.pause();
        drop(sink);
    }
    if let Some(stream) = inner.input.take() {
        let _ = stream.pause();
        drop(stream);
    }
    if let Some(stop) = inner.stop.take() {
        stop.store(true, Ordering::Release);
    }
    // Dropping the producer makes the worker's `pop()` fail, which ends its
    // command drain; the chain is rebuilt from `inner.dsp` on the next start.
    inner.dsp_commands = None;
    if let Some(worker) = inner.worker.take() {
        let _ = worker.join();
    }
    inner.config = None;
}

/// Off-real-time worker: capture ring -> DSP -> VST host -> playback ring.
fn worker_loop(
    mut mic: Consumer<f32>,
    mut sinks: Vec<SinkHandle>,
    mut dsp: DspChain,
    mut dsp_commands: Consumer<DspCommand>,
    monitor: Arc<AtomicBool>,
    monitor_gain: Arc<AtomicU32>,
    mut vst: Option<VstIo>,
    vst_manager: Option<Arc<HostManager>>,
    config: PipelineConfig,
    stats: Arc<EngineStats>,
    stop: Arc<AtomicBool>,
) {
    // This thread has the same deadline as the device callbacks: it must turn
    // input into output within one block.
    rt::enter_pro_audio();

    let ch = config.channels;
    let block = config.block;
    let max_frames = block * 4;
    let mut vst_buf = vec![0.0f32; max_frames * ch];
    // Capture that has been popped from the ring and processed but not yet
    // accepted by the host. Keeping it here means back-pressure costs latency
    // instead of lost audio.
    let mut carry = vec![0.0f32; max_frames * ch];
    let mut carry_frames = 0usize;
    let mut next_respawn = Instant::now() + Duration::from_secs(1);
    // A spawned host needs a moment to open the mapping. Until it is ready the
    // audio bypasses the plugin chain, otherwise minutes worth of capture would
    // be queued up and the plugin would start working on stale audio.
    let mut vst_ready = false;

    while !stop.load(Ordering::Acquire) {
        let mut did_work = false;

        // Apply everything the UI changed since the last iteration. The ring is
        // small, the commands are cheap and the UI coalesces slider moves, so
        // this never costs more than a few pushes per block.
        while let Ok(command) = dsp_commands.pop() {
            dsp.apply(command);
        }

        if let Some(io) = vst.as_ref() {
            let ready = io.is_alive() && io.is_ready();
            if ready && !vst_ready {
                // Drop anything that was buffered before the host came up.
                io.reset();
            }
            vst_ready = ready;
        } else {
            vst_ready = false;
        }

        // 1) Capture -> DSP -> VST input ring (or straight to playback).
        let monitor_on = monitor.load(Ordering::Relaxed);
        // Read once per block: the slider is a live control, not a rebuild.
        let monitor_level = f32::from_bits(monitor_gain.load(Ordering::Relaxed));
        if carry_frames == 0 {
            let pending_mic = mic.slots() / ch;
            if pending_mic > 0 {
                let want = pending_mic.min(max_frames);
                carry_frames = pop_frames(&mut mic, &mut carry, want, ch);
                // The DSP chain runs exactly once per chunk, even if the chunk
                // is handed to the host in several parts.
                if carry_frames > 0 {
                    dsp.process(&mut carry[..carry_frames * ch], carry_frames);
                }
            }
        }

        if carry_frames > 0 {
            match vst.as_ref().filter(|_| vst_ready) {
                Some(io) => {
                    // Never queue more than a couple of blocks in front of the
                    // plugin: a slow plugin must cost latency, not grow the
                    // delay forever.
                    let room = (block * MAX_PENDING_VST_BLOCKS)
                        .saturating_sub(io.pending_input_frames(ch));
                    let to_push = carry_frames.min(room);
                    if to_push > 0 {
                        let pushed = io.push_input(&carry[..to_push * ch], ch);
                        if pushed > 0 {
                            io.signal();
                        }
                        if pushed < to_push {
                            stats
                                .dropped_input
                                .fetch_add(((to_push - pushed) * ch) as u64, Ordering::Relaxed);
                        }
                        // Slide the unsent remainder to the front.
                        let sent = pushed * ch;
                        let total = carry_frames * ch;
                        if sent > 0 && sent < total {
                            carry.copy_within(sent..total, 0);
                        }
                        carry_frames -= pushed;
                        did_work = pushed > 0;
                    }
                }
                None => {
                    // Back-pressure: only hand the audio over when a destination
                    // actually has room, otherwise the worker would spin at full
                    // speed dropping everything it pops.
                    if any_sink_has_room(&sinks, carry_frames, ch) {
                        fan_out(
                            &mut sinks,
                            &carry[..carry_frames * ch],
                            carry_frames,
                            ch,
                            monitor_on,
                            monitor_level,
                            &stats,
                        );
                        carry_frames = 0;
                        did_work = true;
                    }
                }
            }
        }

        // 2) VST output ring -> playback ring.
        if let Some(io) = vst.as_ref().filter(|io| io.is_alive()) {
            for _ in 0..2 {
                let pending = io.pending_output_frames(ch);
                if pending == 0 {
                    break;
                }
                let want = pending.min(max_frames);
                if !any_sink_has_room(&sinks, want, ch) {
                    // Nothing can take this block: leave it in the host ring.
                    break;
                }
                let frames = io.pop_output(&mut vst_buf[..want * ch], ch);
                if frames == 0 {
                    break;
                }
                did_work = true;
                fan_out(&mut sinks, &vst_buf[..frames * ch], frames, ch, monitor_on, monitor_level, &stats);
                if frames < want {
                    break;
                }
            }
        }

        // 3) Bring a crashed/killed host back and reload its plugin chain.
        let needs_host = match vst.as_ref() {
            Some(io) => !io.is_alive(),
            None => true,
        };
        if needs_host {
            if let Some(manager) = vst_manager.as_ref() {
                let now = Instant::now();
                if now >= next_respawn {
                    next_respawn = now + Duration::from_secs(2);
                    if let Some(io) =
                        manager.ensure_started(config.sample_rate, ch as u32, block as u32)
                    {
                        io.reset();
                        vst = Some(io);
                    }
                }
            }
        }

        if !did_work {
            thread::sleep(Duration::from_micros(500));
        }
    }
}

/// One playback destination as seen by the worker.
struct SinkHandle {
    producer: Producer<f32>,
    counters: Arc<SinkCounters>,
    /// Private copy of the block, because the drift correction splices it.
    scratch: Vec<f32>,
    /// Frames the device asks for in one callback.
    period_frames: usize,
    /// Scratch for the re-buffering silence.
    silence: Vec<f32>,
}

/// True when at least one destination can accept `frames` more frames.
///
/// This is the worker's back-pressure: without it a stalled destination makes the
/// loop pop and discard at full speed instead of simply waiting.
fn any_sink_has_room(sinks: &[SinkHandle], frames: usize, ch: usize) -> bool {
    sinks.iter().any(|sink| {
        !sink.counters.dead.load(Ordering::Relaxed) && sink.producer.slots() / ch >= frames
    })
}

/// Writes one block to every destination.
///
/// Each sink has its own ring buffer and its own clock, so the drift correction
/// and the re-buffering run per sink. A destination that was left without audio
/// (the first callbacks of a device can ask for its whole buffer at once, and the
/// caller may deliver in a different block size than the device period) is topped
/// up with silence instead of starving forever: without that the ring never
/// recovers its fill level and clicks on every callback.
///
/// `monitor_on` is the "hear myself" flag: when it is off the monitor gets
/// silence instead of the voice. The stream keeps running, the virtual output is
/// untouched and turning it back on is instant.
///
/// `monitor_gain` scales *only* the monitor sink (`1.0` = unchanged), so the
/// headphones can be quieter than the cable without touching what Discord hears.
fn fan_out(
    sinks: &mut [SinkHandle],
    data: &[f32],
    frames: usize,
    ch: usize,
    monitor_on: bool,
    monitor_gain: f32,
    stats: &EngineStats,
) {
    let samples = frames * ch;
    if samples == 0 {
        return;
    }
    for sink in sinks.iter_mut() {
        if sink.counters.dead.load(Ordering::Relaxed) {
            continue;
        }
        let target = sink.counters.target();
        let capacity = sink.producer.buffer().capacity() / ch;
        let fill = capacity.saturating_sub(sink.producer.slots() / ch);

        if fill < sink.period_frames {
            let missing = target.saturating_sub(fill);
            if missing > 0 {
                let needed = missing * ch;
                if sink.silence.len() < needed {
                    sink.silence.resize(needed, 0.0);
                }
                let _ = sink.producer.push_partial_slice(&sink.silence[..needed]);
                sink.counters.rebuffers.fetch_add(1, Ordering::Relaxed);
            }
        }

        if sink.scratch.len() < samples {
            sink.scratch.resize(samples, 0.0);
        }
        if sink.counters.role == SinkRole::Monitor && monitor_on && (monitor_gain - 1.0).abs() > 1e-4
        {
            // The headphones get the voice at their own level; the cable below is
            // never touched by this slider.
            for (out, input) in sink.scratch[..samples]
                .iter_mut()
                .zip(data[..samples].iter())
            {
                *out = input * monitor_gain;
            }
        } else if monitor_on || sink.counters.role != SinkRole::Monitor {
            sink.scratch[..samples].copy_from_slice(&data[..samples]);
        } else {
            // "Hear myself" is off: keep feeding the monitor stream so it stays
            // open and in sync, but with silence.
            sink.scratch[..samples].fill(0.0);
        }
        push_to_output(
            &mut sink.producer,
            &mut sink.scratch[..samples],
            frames,
            ch,
            target,
            stats,
            &sink.counters,
        );
    }
}

/// Reads whole frames out of a ring buffer.
fn pop_frames(
    consumer: &mut Consumer<f32>,
    buf: &mut [f32],
    want_frames: usize,
    ch: usize,
) -> usize {
    let want = want_frames * ch;
    if want == 0 || want > buf.len() {
        return 0;
    }
    let (popped, _rest) = consumer.pop_partial_slice(&mut buf[..want]);
    popped.len() / ch
}

/// Writes whole frames into the playback ring, keeping its fill level near the
/// target so that clock drift between the devices cannot starve playback.
fn push_to_output(
    out: &mut Producer<f32>,
    data: &mut [f32],
    frames: usize,
    ch: usize,
    target: usize,
    stats: &EngineStats,
    counters: &SinkCounters,
) {
    let mut frames = frames;
    let capacity = out.buffer().capacity() / ch;
    let free = out.slots() / ch;
    let fill = capacity.saturating_sub(free);

    // The capture and playback devices have independent crystals and the caller
    // may deliver in a different block size than the device period, so the ring
    // level is regulated towards the target: drop what is above it (a splice
    // with a short crossfade) instead of letting the latency grow for good.
    let excess = fill.saturating_sub(target);
    if excess > 0 && frames > SLIP_FADE + 1 {
        let drop = excess.min(frames - SLIP_FADE - 1);
        if drop > 0 {
            frames = slip_drop_frames(&mut data[..frames * ch], frames, ch, drop);
            stats.drift_corrections.fetch_add(1, Ordering::Relaxed);
        }
    }

    let (_pushed, rest) = out.push_partial_slice(&data[..frames * ch]);
    if !rest.is_empty() && counters.warmed_up() {
        // A device that has not started consuming yet (right after `play()`)
        // rejects what we push; that is part of the warm-up, not a glitch.
        counters
            .dropped
            .fetch_add(rest.len() as u64, Ordering::Relaxed);
    }
}

/// Removes `drop` frames from the start of `data` using a short crossfade, so the
/// splice is inaudible. Returns the new frame count.
///
/// Dropping a single frame every few seconds is enough to track the drift between
/// two consumer audio clocks; a larger drop is used once after a stall to bring
/// the latency back to its target.
fn slip_drop_frames(data: &mut [f32], frames: usize, ch: usize, drop: usize) -> usize {
    let drop = drop.min(frames.saturating_sub(1)).max(1);
    let fade = SLIP_FADE.min(frames - drop);
    // Crossfade the "old" continuation with the "new" one (`drop` frames later).
    for f in 0..fade {
        let t = f as f32 / fade as f32;
        for c in 0..ch {
            let old = data[f * ch + c];
            let new = data[(f + drop) * ch + c];
            data[f * ch + c] = old + (new - old) * t;
        }
    }
    // Then shift the remainder left by `drop` frames.
    for f in fade..frames - drop {
        for c in 0..ch {
            data[f * ch + c] = data[(f + drop) * ch + c];
        }
    }
    frames - drop
}

/// The buffer size the device will actually accept, clamped to the range the
/// back-end reports (WASAPI shared mode typically allows exactly one value - the
/// engine period - and silently rounds anything else up).
fn fixed_buffer_size(supported: &SupportedStreamConfig, requested: u32) -> cpal::BufferSize {
    cpal::BufferSize::Fixed(period_frames(supported, requested) as u32)
}

/// The device period in frames, i.e. how many frames one callback delivers.
fn period_frames(supported: &SupportedStreamConfig, requested: u32) -> usize {
    match supported.buffer_size() {
        cpal::SupportedBufferSize::Range { min, max } => requested.clamp(*min, *max) as usize,
        cpal::SupportedBufferSize::Unknown => requested as usize,
    }
}

/// Builds the capture stream, retrying with the device default buffer size if
/// the requested fixed size is not supported.
fn build_input(
    device: &cpal::Device,
    supported: SupportedStreamConfig,
    block: u32,
    device_channels: usize,
    pipeline_channels: usize,
    mode: InputChannelMode,
    capacity: usize,
    stats: Arc<EngineStats>,
) -> Result<(cpal::Stream, Consumer<f32>), String> {
    let format = supported.sample_format();
    let base = supported.config();
    let preferred = fixed_buffer_size(&supported, block);
    let mut last = String::from("no supported capture configuration");
    for buffer_size in [preferred, cpal::BufferSize::Default] {
        let mut config = base.clone();
        config.buffer_size = buffer_size;
        let (producer, consumer) = RingBuffer::<f32>::new(capacity);
        match input_stream_of(
            device,
            config,
            format,
            device_channels,
            pipeline_channels,
            mode,
            producer,
            Arc::clone(&stats),
        ) {
            Ok(stream) => return Ok((stream, consumer)),
            Err(err) => last = err,
        }
    }
    Err(last)
}

fn input_stream_of(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    format: SampleFormat,
    device_channels: usize,
    pipeline_channels: usize,
    mode: InputChannelMode,
    producer: Producer<f32>,
    stats: Arc<EngineStats>,
) -> Result<cpal::Stream, String> {
    macro_rules! arm {
        ($sample:ty) => {
            make_input_stream::<$sample>(
                device,
                config,
                device_channels,
                pipeline_channels,
                mode,
                producer,
                stats,
            )
        };
    }
    match format {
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
        other => Err(format!("unsupported capture sample format {other:?}")),
    }
}

fn make_input_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    device_channels: usize,
    pipeline_channels: usize,
    mode: InputChannelMode,
    mut producer: Producer<f32>,
    stats: Arc<EngineStats>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + 'static,
    f32: FromSample<T>,
{
    // Reused per callback; grown once and then allocation free.
    let mut scratch: Vec<f32> = Vec::with_capacity(16_384);
    let mut boosted = false;
    // Level for the microphone bar: measured where the samples already are, so
    // it costs nothing and shows exactly what the voice is made of.
    let mut level = 0.0f32;
    let error_stats = Arc::clone(&stats);
    // A fresh WASAPI stream often reports one overrun while it settles (the
    // device runs before the worker has drained its first buffer). That is the
    // same start-up artefact the sinks ignore, so the counter only starts after
    // the warm-up.
    let warm_until = Instant::now() + SINK_WARMUP;
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                if !boosted {
                    boosted = true;
                    rt::enter_pro_audio();
                }
                let frames =
                    convert_input(data, device_channels, pipeline_channels, mode, &mut scratch);
                if frames == 0 {
                    return;
                }
                let samples = &scratch[..frames * pipeline_channels];
                let mut highest = 0.0f32;
                for sample in samples {
                    let value = sample.abs();
                    if value > highest {
                        highest = value;
                    }
                }
                // Fast attack, slow release: a reading taken a few dozen
                // milliseconds apart still catches every syllable.
                level = highest.max(level * 0.85);
                stats.input_peak.store(level.to_bits(), Ordering::Relaxed);
                let (_pushed, rest) = producer.push_partial_slice(samples);
                if !rest.is_empty() {
                    stats
                        .dropped_input
                        .fetch_add(rest.len() as u64, Ordering::Relaxed);
                }
            },
            move |err: cpal::Error| {
                eprintln!("[audio] capture stream error: {err}");
                if Instant::now() >= warm_until {
                    error_stats.input_xruns.fetch_add(1, Ordering::Relaxed);
                }
            },
            None,
        )
        .map_err(|e| format!("capture stream: {e}"))
}

/// Opens one playback destination: its stream, the worker-side handle and the
/// shared counters.
fn build_sink(
    host: &cpal::Host,
    name: &str,
    role: SinkRole,
    sample_rate: u32,
    block: u32,
    pipeline_channels: usize,
    capacity: usize,
) -> Result<(cpal::Stream, SinkHandle, Arc<SinkCounters>), String> {
    let device = pick_output_device(host, name)?;
    let supported = pick_config(&device, false, sample_rate)?;
    let device_channels = supported.channels() as usize;

    let format = supported.sample_format();
    let mut base = supported.config();
    let period = period_frames(&supported, block);
    // Prime with four periods plus one processing block (~40 ms here). WASAPI
    // hands a fresh stream its whole buffer at once, callbacks arrive in
    // period-sized chunks and USB devices jitter, so this is the margin that
    // keeps the *other* side (a stalled microphone, a busy machine) from
    // starving the destination. `fan_out` tops the ring up if it ever drops.
    let target = period * 4 + block as usize;
    let counters = SinkCounters::new(name.to_string(), role, target);
    // Ask for the pipeline rate even when the device does not advertise it:
    // WASAPI shared mode converts on the fly, which is what lets a 48 kHz
    // microphone feed a cable that is configured for 44.1 kHz.
    base.sample_rate = sample_rate;

    let mut last = String::from("no usable playback configuration");
    for buffer_size in [cpal::BufferSize::Fixed(period as u32), cpal::BufferSize::Default] {
        let mut config = base.clone();
        config.buffer_size = buffer_size;
        let (mut producer, consumer) = RingBuffer::<f32>::new(capacity);

        let silence = vec![0.0f32; target * pipeline_channels];
        let _ = producer.push_partial_slice(&silence);

        match output_stream_of(
            &device,
            config,
            format,
            device_channels,
            pipeline_channels,
            period,
            consumer,
            Arc::clone(&counters),
        ) {
            Ok(stream) => {
                eprintln!(
                    "[audio] sink '{name}': period {period} frames, target {target}, channels {device_channels}"
                );
                let handle = SinkHandle {
                    producer,
                    counters: Arc::clone(&counters),
                    scratch: Vec::new(),
                    period_frames: period,
                    silence: Vec::new(),
                };
                return Ok((stream, handle, counters));
            }
            Err(err) => last = err,
        }
    }
    Err(last)
}

/// Text between the parentheses of an endpoint name, e.g.
/// `"CABLE Input (VB-Audio Virtual Cable)" -> "VB-Audio Virtual Cable"`.
fn device_core(name: &str) -> Option<&str> {
    let open = name.find('(')?;
    let close = name.rfind(')')?;
    (close > open).then(|| &name[open + 1..close])
}

/// Finds the *recording* endpoint that belongs to a virtual playback device.
///
/// Virtual cables come in pairs: everything written to the playback endpoint
/// shows up on the recording one, which is what other applications record. The
/// names differ per locale (`"CABLE Input"` becomes `"Динамики"` in Russian), so
/// the match is done on the driver description in parentheses, falling back to a
/// literal `Input -> Output` translation.
fn cable_capture_name(playback: &str, inputs: &[String]) -> Option<String> {
    let translated = playback.replace("Input", "Output");
    if translated != playback {
        if let Some(found) = inputs.iter().find(|name| **name == translated) {
            return Some(found.clone());
        }
    }

    let core = device_core(playback)?;
    let mut best: Option<(u8, &String)> = None;
    for name in inputs {
        if name == playback {
            continue;
        }
        let same_driver = device_core(name)
            .map(|candidate| candidate.eq_ignore_ascii_case(core))
            .unwrap_or(false);
        if !same_driver {
            continue;
        }
        // Prefer the endpoint that is clearly the capture side of the cable.
        let lower = name.to_lowercase();
        let mut score: u8 = 1;
        if lower.contains("output") || lower.contains("cable") {
            score += 2;
        }
        if lower.contains("input") {
            score = score.saturating_sub(1);
        }
        if best.map(|(current, _)| score > current).unwrap_or(true) {
            best = Some((score, name));
        }
    }
    best.map(|(_, name)| name.clone())
}

/// Opens a level meter on the cable's recording side, so the UI can prove that
/// the audio really reaches the other application (Discord, OBS, ...).
fn build_cable_monitor(
    host: &cpal::Host,
    playback_name: &str,
) -> Result<(CableMonitor, String), String> {
    let inputs: Vec<String> = host
        .input_devices()
        .map_err(|err| format!("failed to enumerate capture devices: {err}"))?
        .map(|device| device.to_string())
        .collect();
    let capture_name = cable_capture_name(playback_name, &inputs).ok_or_else(|| {
        format!("no recording endpoint matches the virtual output '{playback_name}'")
    })?;

    let device = pick_input_device(host, &capture_name)?;
    let supported = pick_config(&device, true, TARGET_SAMPLE_RATE)?;
    let format = supported.sample_format();

    let peak = Arc::new(AtomicU32::new(0.0f32.to_bits()));
    let mut last = String::from("no usable configuration for the level meter");
    for buffer_size in [
        fixed_buffer_size(&supported, MAX_BLOCK),
        cpal::BufferSize::Default,
    ] {
        let mut config = supported.config();
        config.buffer_size = buffer_size;
        match build_peak_stream(&device, config, format, Arc::clone(&peak)) {
            Ok(stream) => {
                stream
                    .play()
                    .map_err(|err| format!("level meter could not start: {err}"))?;
                return Ok((
                    CableMonitor {
                        _stream: stream,
                        peak,
                    },
                    capture_name,
                ));
            }
            Err(err) => last = err,
        }
    }
    Err(last)
}

/// Opens the preview capture behind the microphone level bar.
///
/// It is deliberately a plain peak meter (`build_peak_stream`): the samples are
/// metered and dropped, nothing is stored or routed anywhere.
fn build_mic_monitor(host: &cpal::Host, name: &str) -> Result<MicMonitor, String> {
    let device = pick_input_device(host, name)?;
    let supported = pick_config(&device, true, TARGET_SAMPLE_RATE)?;
    let format = supported.sample_format();
    let resolved = device.to_string();

    let peak = Arc::new(AtomicU32::new(0.0f32.to_bits()));
    let mut last = String::from("no usable configuration for the microphone meter");
    for buffer_size in [
        // A small block keeps the bar responsive - this stream only scans for
        // the peak, so it costs next to nothing.
        fixed_buffer_size(&supported, 512),
        cpal::BufferSize::Default,
    ] {
        let mut config = supported.config();
        config.buffer_size = buffer_size;
        match build_peak_stream(&device, config, format, Arc::clone(&peak)) {
            Ok(stream) => {
                stream
                    .play()
                    .map_err(|err| format!("microphone meter could not start: {err}"))?;
                return Ok(MicMonitor {
                    device: resolved,
                    _stream: stream,
                    peak,
                });
            }
            Err(err) => last = err,
        }
    }
    Err(last)
}

fn build_peak_stream(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    format: SampleFormat,
    peak: Arc<AtomicU32>,
) -> Result<cpal::Stream, String> {
    macro_rules! arm {
        ($sample:ty) => {
            make_peak_stream::<$sample>(device, config, peak)
        };
    }
    match format {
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
        other => Err(format!("unsupported level meter format {other:?}")),
    }
}

fn make_peak_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    peak: Arc<AtomicU32>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + 'static,
    f32: FromSample<T>,
{
    let mut level = 0.0f32;
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _info: &cpal::InputCallbackInfo| {
                let mut highest = 0.0f32;
                for sample in data {
                    let value = f32::from_sample(*sample).abs();
                    if value > highest {
                        highest = value;
                    }
                }
                // Fast attack, slow release so a reading taken once a second
                // still reflects what happened.
                level = highest.max(level * 0.85);
                peak.store(level.to_bits(), Ordering::Relaxed);
            },
            move |err: cpal::Error| {
                eprintln!("[audio] level meter error: {err}");
            },
            None,
        )
        .map_err(|err| format!("level meter stream: {err}"))
}

fn output_stream_of(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    format: SampleFormat,
    device_channels: usize,
    pipeline_channels: usize,
    period_frames: usize,
    consumer: Consumer<f32>,
    counters: Arc<SinkCounters>,
) -> Result<cpal::Stream, String> {
    macro_rules! arm {
        ($sample:ty) => {
            make_output_stream::<$sample>(
                device,
                config,
                device_channels,
                pipeline_channels,
                period_frames,
                consumer,
                counters,
            )
        };
    }
    match format {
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
        other => Err(format!("unsupported playback sample format {other:?}")),
    }
}

fn make_output_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    device_channels: usize,
    pipeline_channels: usize,
    period_frames: usize,
    mut consumer: Consumer<f32>,
    counters: Arc<SinkCounters>,
) -> Result<cpal::Stream, String>
where
    T: SizedSample + 'static,
    T: FromSample<f32>,
{
    let mut scratch: Vec<f32> = Vec::with_capacity(16_384);
    let mut boosted = false;
    let error_counters = Arc::clone(&counters);
    let label = counters.name.clone();
    device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _info: &cpal::OutputCallbackInfo| {
                if !boosted {
                    boosted = true;
                    rt::enter_pro_audio();
                }
                let frames = data.len() / device_channels.max(1);
                if frames == 0 {
                    return;
                }

                // If we fell far behind (a device stall, a heavily loaded
                // machine), throw away the stale backlog so the latency returns
                // to the target instead of growing for good.
                let keep = counters.target();
                let queued = consumer.slots() / pipeline_channels;
                let skip = queued.saturating_sub(frames + keep + 4 * period_frames);
                if skip > 0 {
                    counters.resyncs.fetch_add(1, Ordering::Relaxed);
                    let mut dropped = 0;
                    while dropped < skip {
                        let take = (skip - dropped).min(1024) * pipeline_channels;
                        if scratch.len() < take {
                            scratch.resize(take, 0.0);
                        }
                        let (popped, _) = consumer.pop_partial_slice(&mut scratch[..take]);
                        if popped.is_empty() {
                            break;
                        }
                        dropped += popped.len() / pipeline_channels;
                    }
                }

                // Only ever take whole frames out of the ring.
                let available = (consumer.slots() / pipeline_channels).min(frames);
                let needed = available * pipeline_channels;
                if scratch.len() < needed {
                    scratch.resize(needed.max(4096), 0.0);
                }
                let filled = if available > 0 {
                    let (popped, _rest) = consumer.pop_partial_slice(&mut scratch[..needed]);
                    popped.len() / pipeline_channels
                } else {
                    0
                };

                if skip > 0 && filled > 0 {
                    // The splice after dropping the backlog needs a fade-in,
                    // otherwise it clicks.
                    fade_in(
                        &mut scratch[..filled * pipeline_channels],
                        pipeline_channels,
                        SLIP_FADE,
                    );
                }

                if filled < frames {
                    // Underrun: fade the tail out instead of cutting it off, so
                    // the (rare) dropout does not click.
                    let warm = counters.warmed_up();
                    if warm {
                        counters.xruns.fetch_add(1, Ordering::Relaxed);
                        counters.grew_after_starve(period_frames);
                    }
                    if debug_starves() {
                        eprintln!(
                            "[audio] starve on '{}' ({}): wanted {frames}, got {filled}, ring {}, target {}",
                            counters.name,
                            if warm { "running" } else { "warm-up" },
                            consumer.slots() / pipeline_channels,
                            counters.target()
                        );
                    }
                    let samples = filled * pipeline_channels;
                    fade_out(&mut scratch[..samples], pipeline_channels, SLIP_FADE);
                }

                write_output(
                    &scratch[..filled * pipeline_channels],
                    filled,
                    frames,
                    pipeline_channels,
                    device_channels,
                    data,
                );
            },
            move |err: cpal::Error| {
                eprintln!("[audio] playback stream error ({label}): {err}");
                if error_counters.warmed_up() {
                    error_counters.xruns.fetch_add(1, Ordering::Relaxed);
                }
                // The stream is dead: keep the worker from feeding a ring that
                // nobody drains.
                error_counters.dead.store(true, Ordering::Relaxed);
            },
            None,
        )
        .map_err(|e| format!("playback stream: {e}"))
}

/// `KENKU_DEBUG_UNDERRUN=1` logs every buffer starvation to stderr.
///
/// Read once: the value is consulted from the audio callback, which must not
/// touch the environment (that allocates and locks).
fn debug_starves() -> bool {
    use std::sync::OnceLock;
    static FLAG: OnceLock<bool> = OnceLock::new();
    *FLAG.get_or_init(|| std::env::var_os("KENKU_DEBUG_UNDERRUN").is_some())
}

/// Converts device samples into the interleaved f32 pipeline bus.
///
/// `mode` decides what happens to the device's channels: `audio/channels.rs` owns
/// that decision, because the sound panel's passthrough needs exactly the same one.
fn convert_input<T>(
    data: &[T],
    device_channels: usize,
    pipeline_channels: usize,
    mode: InputChannelMode,
    out: &mut Vec<f32>,
) -> usize
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let device_channels = device_channels.max(1);
    let frames = data.len() / device_channels;
    out.clear();
    if frames == 0 || pipeline_channels == 0 {
        return 0;
    }
    // `clear` + `resize` keeps the allocation: the callback reuses `out` forever,
    // so the steady state never allocates.
    out.resize(frames * pipeline_channels, 0.0);
    for frame in 0..frames {
        let base = frame * device_channels;
        let source = &data[base..base + device_channels];
        let bus = &mut out[frame * pipeline_channels..(frame + 1) * pipeline_channels];
        fold_frame(source, mode, bus);
    }
    frames
}

/// Converts the pipeline bus into device samples, up/downmixing as needed and
/// filling the remainder with silence.
fn write_output<T>(
    src: &[f32],
    filled: usize,
    frames: usize,
    pipeline_channels: usize,
    device_channels: usize,
    dst: &mut [T],
) where
    T: SizedSample,
    T: FromSample<f32>,
{
    let device_channels = device_channels.max(1);
    for f in 0..frames {
        let left = if f < filled {
            src[f * pipeline_channels]
        } else {
            0.0
        };
        let right = if pipeline_channels > 1 && f < filled {
            src[f * pipeline_channels + 1]
        } else {
            left
        };

        if device_channels == 1 {
            let mono = if pipeline_channels > 1 {
                (left + right) * 0.5
            } else {
                left
            };
            dst[f] = T::from_sample(mono);
        } else {
            for c in 0..device_channels {
                let value = if c == 0 { left } else { right };
                dst[f * device_channels + c] = T::from_sample(value);
            }
        }
    }
}

/// Applies a short linear fade-out to the very end of `data`.
fn fade_out(data: &mut [f32], channels: usize, fade_frames: usize) {
    let channels = channels.max(1);
    let frames = data.len() / channels;
    let fade = fade_frames.min(frames);
    if fade == 0 {
        return;
    }
    for i in 0..fade {
        let frame = frames - fade + i;
        let gain = 1.0 - (i + 1) as f32 / fade as f32;
        for c in 0..channels {
            data[frame * channels + c] *= gain;
        }
    }
}

/// Applies a short linear fade-in to the beginning of `data`.
fn fade_in(data: &mut [f32], channels: usize, fade_frames: usize) {
    let channels = channels.max(1);
    let frames = data.len() / channels;
    let fade = fade_frames.min(frames);
    if fade == 0 {
        return;
    }
    for i in 0..fade {
        let gain = i as f32 / fade as f32;
        for c in 0..channels {
            data[i * channels + c] *= gain;
        }
    }
}

/// Picks the best supported stream configuration at `target_rate`.
///
/// Preference order: f32 samples (no conversion), then stereo, then the fewest
/// channels - a device that advertises 8 channels would otherwise make the whole
/// pipeline eight times more expensive for no reason.
fn pick_config(
    device: &cpal::Device,
    is_input: bool,
    target_rate: u32,
) -> Result<SupportedStreamConfig, String> {
    let ranges: Vec<cpal::SupportedStreamConfigRange> = if is_input {
        device
            .supported_input_configs()
            .map_err(|e| format!("failed to query capture configs: {e}"))?
            .collect()
    } else {
        device
            .supported_output_configs()
            .map_err(|e| format!("failed to query playback configs: {e}"))?
            .collect()
    };

    let mut best: Option<(u32, SupportedStreamConfig)> = None;
    for range in ranges {
        if target_rate < range.min_sample_rate() || target_rate > range.max_sample_rate() {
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
        if best.as_ref().map(|(s, _)| score < *s).unwrap_or(true) {
            best = Some((score, range.with_sample_rate(target_rate)));
        }
    }

    if let Some((_, config)) = best {
        return Ok(config);
    }

    // Fall back to the device default (e.g. a microphone that only does 44.1 kHz).
    let default = if is_input {
        device.default_input_config()
    } else {
        device.default_output_config()
    };
    default.map_err(|e| format!("device has no usable stream configuration: {e}"))
}

fn pick_input_device(host: &cpal::Host, name: &str) -> Result<cpal::Device, String> {
    if name.is_empty() {
        return host
            .default_input_device()
            .ok_or_else(|| "no default input device available".to_string());
    }

    host.input_devices()
        .map_err(|e| format!("failed to enumerate input devices: {e}"))?
        .find(|d| d.to_string() == name)
        .ok_or_else(|| format!("input device '{name}' not found"))
}

fn pick_output_device(host: &cpal::Host, name: &str) -> Result<cpal::Device, String> {
    if name.is_empty() {
        return host
            .default_output_device()
            .ok_or_else(|| "no default output device available".to_string());
    }

    host.output_devices()
        .map_err(|e| format!("failed to enumerate output devices: {e}"))?
        .find(|d| d.to_string() == name)
        .ok_or_else(|| format!("output device '{name}' not found"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a worker-side destination for tests.
    fn test_sink(
        producer: Producer<f32>,
        role: SinkRole,
        target: usize,
        period: usize,
    ) -> (SinkHandle, Arc<SinkCounters>) {
        let counters = SinkCounters::for_test("test sink", role, target);
        let handle = SinkHandle {
            producer,
            counters: Arc::clone(&counters),
            scratch: Vec::new(),
            period_frames: period,
            silence: Vec::new(),
        };
        (handle, counters)
    }

    #[test]
    fn slip_drops_exactly_one_frame() {
        let ch = 2;
        let frames = 128;
        let mut data: Vec<f32> = (0..frames)
            .flat_map(|f| {
                let v = f as f32;
                [v, -v]
            })
            .collect();

        let out_frames = slip_drop_frames(&mut data, frames, ch, 1);
        assert_eq!(out_frames, frames - 1);
        // After the crossfade window the signal is simply shifted by one frame.
        for f in SLIP_FADE..out_frames {
            assert_eq!(data[f * ch], (f + 1) as f32);
            assert_eq!(data[f * ch + 1], -((f + 1) as f32));
        }
    }

    #[test]
    fn slip_is_continuous() {
        // A ramp whose samples are 1/1000 apart: the splice must not introduce a
        // jump larger than the crossfade itself.
        let ch = 1;
        let frames = 256;
        let mut data: Vec<f32> = (0..frames).map(|f| f as f32 / 1000.0).collect();
        let out_frames = slip_drop_frames(&mut data, frames, ch, 1);
        let mut worst: f32 = 0.0;
        for w in data[..out_frames].windows(2) {
            worst = worst.max((w[1] - w[0]).abs());
        }
        assert!(
            worst < 0.01,
            "slip introduced a discontinuity of {worst}"
        );
    }

    #[test]
    fn fade_out_reaches_silence() {
        let mut data = vec![1.0f32; 64 * 2];
        fade_out(&mut data, 2, 32);
        assert_eq!(data[63 * 2], 0.0);
        assert!((data[0] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn fade_in_starts_from_silence() {
        let mut data = vec![1.0f32; 64 * 2];
        fade_in(&mut data, 2, 32);
        assert_eq!(data[0], 0.0);
        assert!((data[63 * 2] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn write_output_upmixes_mono_to_stereo() {
        let src = vec![0.5f32; 8]; // 8 mono frames
        let mut dst = vec![0.0f32; 8 * 2];
        write_output(&src, 8, 8, 1, 2, &mut dst);
        for frame in dst.chunks(2) {
            assert_eq!(frame[0], 0.5);
            assert_eq!(frame[1], 0.5);
        }
    }

    #[test]
    fn write_output_downmixes_stereo_to_mono() {
        // L = 1.0, R = 0.0 -> mono 0.5
        let src: Vec<f32> = (0..8).flat_map(|_| [1.0f32, 0.0]).collect();
        let mut dst = vec![0.0f32; 8];
        write_output(&src, 8, 8, 2, 1, &mut dst);
        for value in dst {
            assert_eq!(value, 0.5);
        }
    }

    #[test]
    fn write_output_fills_underruns_with_silence() {
        let src = vec![1.0f32; 4 * 2];
        let mut dst = vec![9.0f32; 8 * 2];
        write_output(&src, 4, 8, 2, 2, &mut dst);
        assert_eq!(dst[4 * 2], 0.0);
        assert_eq!(dst[7 * 2 + 1], 0.0);
    }

    #[test]
    fn convert_input_duplicates_mono_into_a_stereo_bus() {
        let data = vec![0.25f32, 0.75, -0.5];
        let mut out = Vec::new();
        let frames = convert_input(&data, 1, 2, InputChannelMode::Stereo, &mut out);
        assert_eq!(frames, 3);
        assert_eq!(out, vec![0.25, 0.25, 0.75, 0.75, -0.5, -0.5]);
    }

    #[test]
    fn mono_modes_centre_a_single_live_channel() {
        // An interface streaming input 1 into the left channel only: the right
        // channel is silent, which is exactly the "only in my left ear" case.
        let data = vec![0.5f32, 0.0, -0.25, 0.0];
        let mut out = Vec::new();

        let frames = convert_input(&data, 2, 2, InputChannelMode::Left, &mut out);
        assert_eq!(frames, 2);
        assert_eq!(out, vec![0.5, 0.5, -0.25, -0.25]);

        // The same microphone wired to input 2.
        let data = vec![0.0f32, 0.5, 0.0, -0.25];
        convert_input(&data, 2, 2, InputChannelMode::Right, &mut out);
        assert_eq!(out, vec![0.5, 0.5, -0.25, -0.25]);

        // Two inputs of one interface (a stereo pair) averaged into a mono voice.
        let data = vec![1.0f32, 0.0, 0.0, 0.5];
        convert_input(&data, 2, 2, InputChannelMode::Mix, &mut out);
        assert_eq!(out, vec![0.5, 0.5, 0.25, 0.25]);
    }

    #[test]
    fn mono_modes_keep_a_single_channel_device_intact() {
        // A real mono endpoint: "right" has nothing to pick, and the mix is the
        // only channel rather than silence.
        let data = vec![0.5f32, -0.25];
        let mut out = Vec::new();

        convert_input(&data, 1, 2, InputChannelMode::Right, &mut out);
        assert_eq!(out, vec![0.5, 0.5, -0.25, -0.25]);

        convert_input(&data, 1, 2, InputChannelMode::Mix, &mut out);
        assert_eq!(out, vec![0.5, 0.5, -0.25, -0.25]);
    }

    #[test]
    fn stereo_mode_keeps_the_channels_apart() {
        let data = vec![0.5f32, -0.5, 0.25, -0.25];
        let mut out = Vec::new();
        convert_input(&data, 2, 2, InputChannelMode::Stereo, &mut out);
        assert_eq!(out, vec![0.5, -0.5, 0.25, -0.25]);
    }

    #[test]
    fn a_mono_bus_gets_the_mixed_value() {
        // Destinations can be mono; a mono mode must still fold down to one
        // channel instead of writing past the bus.
        let data = vec![1.0f32, 0.0];
        let mut out = Vec::new();
        convert_input(&data, 2, 1, InputChannelMode::Mix, &mut out);
        assert_eq!(out, vec![0.5]);
    }

    #[test]
    fn channel_mode_parsing_survives_unknown_values() {
        assert_eq!(InputChannelMode::parse("left"), InputChannelMode::Left);
        assert_eq!(
            InputChannelMode::parse(" Mono-Right "),
            InputChannelMode::Right
        );
        assert_eq!(InputChannelMode::parse("mix"), InputChannelMode::Mix);
        assert_eq!(InputChannelMode::parse("mono"), InputChannelMode::Mix);
        // An older or hand-edited preference must never break `start()`.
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

    #[test]
    fn device_core_extracts_the_driver_description() {
        assert_eq!(
            device_core("CABLE Input (VB-Audio Virtual Cable)"),
            Some("VB-Audio Virtual Cable")
        );
        assert_eq!(
            device_core("Динамики (3- USB Audio CODEC )"),
            Some("3- USB Audio CODEC ")
        );
        assert_eq!(device_core("no parentheses here"), None);
    }

    #[test]
    fn finds_the_recording_side_of_a_virtual_cable() {
        let inputs = vec![
            "Микрофон (fifine Microphone)".to_string(),
            "CABLE Output (VB-Audio Virtual Cable)".to_string(),
        ];

        // Russian Windows renames the playback endpoint to "Динамики", so the
        // match has to go through the driver description in parentheses.
        assert_eq!(
            cable_capture_name("Динамики (VB-Audio Virtual Cable)", &inputs).as_deref(),
            Some("CABLE Output (VB-Audio Virtual Cable)")
        );
        // English names translate directly.
        assert_eq!(
            cable_capture_name("CABLE Input (VB-Audio Virtual Cable)", &inputs).as_deref(),
            Some("CABLE Output (VB-Audio Virtual Cable)")
        );
        // Real hardware has no virtual peer.
        assert!(cable_capture_name("Динамики (3- USB Audio CODEC )", &inputs).is_none());
    }

    #[test]
    fn fan_out_writes_every_destination() {
        const CH: usize = 2;
        const FRAMES: usize = 128;
        let (first_tx, mut first_rx) = RingBuffer::<f32>::new(4096);
        let (second_tx, mut second_rx) = RingBuffer::<f32>::new(4096);
        // period = 0 disables the re-buffering so this test only checks fan-out.
        let (first, monitor) = test_sink(first_tx, SinkRole::Monitor, 64, 0);
        let (second, cable) = test_sink(second_tx, SinkRole::Output, 64, 0);
        let mut sinks = vec![first, second];
        let stats = EngineStats::default();
        let data: Vec<f32> = (0..FRAMES * CH).map(|i| i as f32).collect();

        fan_out(&mut sinks, &data, FRAMES, CH, true, 1.0, &stats);

        let mut first = vec![0.0f32; FRAMES * CH];
        let mut second = vec![0.0f32; FRAMES * CH];
        let (a, _) = first_rx.pop_partial_slice(&mut first);
        let (b, _) = second_rx.pop_partial_slice(&mut second);
        assert_eq!(a.len(), FRAMES * CH);
        assert_eq!(b.len(), FRAMES * CH);
        assert_eq!(first, data);
        assert_eq!(second, data);
        assert_eq!(monitor.dropped.load(Ordering::Relaxed), 0);
        assert_eq!(cable.dropped.load(Ordering::Relaxed), 0);
    }

    /// The drift correction is a per-destination decision: a sink whose buffer is
    /// already full loses one frame, the others are untouched.
    #[test]
    fn drift_correction_is_per_destination() {
        const CH: usize = 2;
        const FRAMES: usize = 64;
        let (empty_tx, mut empty_rx) = RingBuffer::<f32>::new(1024);
        let (full_tx, mut full_rx) = RingBuffer::<f32>::new(1024);

        let (empty, empty_counters) = test_sink(empty_tx, SinkRole::Monitor, 64, 0);
        let (full, full_counters) = test_sink(full_tx, SinkRole::Output, 64, 0);
        let mut sinks = vec![empty, full];

        // Pre-fill the second ring well above the target level.
        {
            let producer = &mut sinks[1].producer;
            let backlog = vec![1.0f32; 200 * CH];
            assert_eq!(producer.push_partial_slice(&backlog).0.len(), backlog.len());
        }

        let stats = EngineStats::default();
        let data: Vec<f32> = (0..FRAMES * CH).map(|i| i as f32).collect();
        fan_out(&mut sinks, &data, FRAMES, CH, true, 1.0, &stats);

        let mut first = vec![0.0f32; FRAMES * CH];
        let (a, _) = empty_rx.pop_partial_slice(&mut first);
        assert_eq!(a.len(), FRAMES * CH, "the empty sink keeps every frame");

        // The full sink is 136 frames above its target (64), so the regulator
        // removes as much as fits into one block (64 - fade - 1 = 31 frames).
        let expected_drop = FRAMES - SLIP_FADE - 1;
        let mut second = vec![0.0f32; 1024];
        let (b, _) = full_rx.pop_partial_slice(&mut second);
        assert_eq!(
            b.len(),
            (200 + FRAMES - expected_drop) * CH,
            "the full sink drops exactly the surplus that fits into one block"
        );
        assert_eq!(stats.drift_corrections.load(Ordering::Relaxed), 1);
        assert_eq!(empty_counters.dropped.load(Ordering::Relaxed), 0);
        assert_eq!(full_counters.dropped.load(Ordering::Relaxed), 0);
    }

    /// A destination whose ring is full must report what it could not take.
    #[test]
    fn full_destination_reports_dropped_samples() {
        const CH: usize = 2;
        let (tx, _rx) = RingBuffer::<f32>::new(512); // 256 frames
        let (handle, counters) = test_sink(tx, SinkRole::Monitor, 64, 0);
        let mut sinks = vec![handle];
        let stats = EngineStats::default();
        let data = vec![0.5f32; 128 * CH];

        for _ in 0..4 {
            fan_out(&mut sinks, &data, 128, CH, true, 1.0, &stats);
        }

        assert!(
            counters.dropped.load(Ordering::Relaxed) > 0,
            "a full ring must count the samples it could not take"
        );
    }

    /// The monitor slider scales the headphones only: the virtual output keeps the
    /// voice at its own level, which is the whole point of a separate monitor gain.
    #[test]
    fn the_monitor_gain_scales_only_the_monitor() {
        const CH: usize = 2;
        const FRAMES: usize = 128;
        let (monitor_tx, mut monitor_rx) = RingBuffer::<f32>::new(4096);
        let (output_tx, mut output_rx) = RingBuffer::<f32>::new(4096);
        let (monitor, _) = test_sink(monitor_tx, SinkRole::Monitor, 64, 0);
        let (output, _) = test_sink(output_tx, SinkRole::Output, 64, 0);
        let mut sinks = vec![monitor, output];
        let stats = EngineStats::default();
        let data = vec![1.0f32; FRAMES * CH];

        fan_out(&mut sinks, &data, FRAMES, CH, true, 0.5, &stats);

        let mut heard = vec![0.0f32; FRAMES * CH];
        let (headphones, _) = monitor_rx.pop_partial_slice(&mut heard);
        assert!(
            headphones.iter().all(|sample| (sample - 0.5).abs() < 1e-6),
            "the headphones get half the level"
        );

        let mut sent = vec![0.0f32; FRAMES * CH];
        let (cable, _) = output_rx.pop_partial_slice(&mut sent);
        assert!(
            cable.iter().all(|sample| (sample - 1.0).abs() < 1e-6),
            "the cable is untouched by the monitor slider"
        );
    }

    /// "Hear myself" off: the monitor gets silence, the virtual output (and so
    /// Discord) keeps the voice.
    #[test]
    fn muting_the_monitor_silences_only_the_monitor() {
        const CH: usize = 2;
        const FRAMES: usize = 128;
        let (monitor_tx, mut monitor_rx) = RingBuffer::<f32>::new(4096);
        let (output_tx, mut output_rx) = RingBuffer::<f32>::new(4096);
        let (monitor, _) = test_sink(monitor_tx, SinkRole::Monitor, 64, 0);
        let (output, _) = test_sink(output_tx, SinkRole::Output, 64, 0);
        let mut sinks = vec![monitor, output];
        let stats = EngineStats::default();
        let data = vec![0.75f32; FRAMES * CH];

        fan_out(&mut sinks, &data, FRAMES, CH, false, 1.0, &stats);

        let mut heard = vec![1.0f32; FRAMES * CH];
        let (a, _) = monitor_rx.pop_partial_slice(&mut heard);
        assert_eq!(
            a.len(),
            FRAMES * CH,
            "the muted monitor still gets a full block, so it stays open"
        );
        assert!(a.iter().all(|s| *s == 0.0), "the muted monitor must be silent");

        let mut sent = vec![0.0f32; FRAMES * CH];
        let (b, _) = output_rx.pop_partial_slice(&mut sent);
        assert_eq!(b.len(), FRAMES * CH);
        assert!(
            b.iter().all(|s| *s == 0.75),
            "the virtual output keeps the voice while monitoring is off"
        );
    }

    /// A destination whose stream died must be skipped instead of being fed a
    /// ring that nobody drains.
    #[test]
    fn a_dead_destination_is_not_fed() {
        const CH: usize = 2;
        let (tx, rx) = RingBuffer::<f32>::new(4096);
        let (handle, counters) = test_sink(tx, SinkRole::Monitor, 64, 0);
        let mut sinks = vec![handle];
        let stats = EngineStats::default();
        let data = vec![0.5f32; 128 * CH];

        counters.dead.store(true, Ordering::Relaxed);
        fan_out(&mut sinks, &data, 128, CH, true, 1.0, &stats);

        assert_eq!(rx.slots(), 0, "a dead destination receives nothing");
        assert!(
            !any_sink_has_room(&sinks, 128, CH),
            "the worker must not treat it as a live destination"
        );
    }

    /// A destination that was left without audio is topped up with silence, so it
    /// can recover instead of clicking on every callback.
    #[test]
    fn starving_destination_is_rebuffered() {
        const CH: usize = 2;
        const FRAMES: usize = 32;
        let (tx, mut rx) = RingBuffer::<f32>::new(4096);
        // Device period 128, target 256: the ring starts empty and must be
        // re-buffered up to the target before the audio is written.
        let (handle, counters) = test_sink(tx, SinkRole::Monitor, 256, 128);
        let mut sinks = vec![handle];
        let stats = EngineStats::default();

        let data: Vec<f32> = (0..FRAMES * CH).map(|i| i as f32 + 1.0).collect();
        fan_out(&mut sinks, &data, FRAMES, CH, true, 1.0, &stats);

        assert_eq!(counters.rebuffers.load(Ordering::Relaxed), 1);
        let mut out = vec![0.0f32; 4096];
        let (filling, _) = rx.pop_partial_slice(&mut out);
        let frames = filling.len() / CH;
        assert_eq!(frames, 256 + FRAMES, "silence up to the target + the audio");
        assert!(filling[..256 * CH].iter().all(|sample| *sample == 0.0));
        assert_eq!(&filling[256 * CH..], &data[..]);
    }

    /// Picking a configuration must never panic and must always return something
    /// the stream builders can use. This one only queries the devices, it does
    /// not open any stream.
    #[test]
    fn negotiation_returns_a_usable_configuration() {
        let host = cpal::default_host();
        let Some(input) = host.default_input_device() else {
            eprintln!("skipping: no default input device");
            return;
        };
        let input_config =
            pick_config(&input, true, TARGET_SAMPLE_RATE).expect("input configuration");
        assert!(input_config.sample_rate() >= 8_000);
        assert!(input_config.channels() >= 1);

        let Some(output) = host.default_output_device() else {
            eprintln!("skipping: no default output device");
            return;
        };
        let output_config = pick_config(&output, false, input_config.sample_rate())
            .expect("output configuration");
        assert!(output_config.channels() >= 1);
        eprintln!("capture: {input_config:?}\nplayback: {output_config:?}");
    }

    /// Drives the real worker thread with two ring buffers standing in for the
    /// device callbacks: the audio must arrive in order, complete and without
    /// channel swaps (this is what used to fail with plugins loaded).
    #[test]
    fn worker_passes_audio_through_in_order() {
        const BLOCK: usize = 64;
        const CH: usize = 2;
        const FRAMES: usize = 400;
        let capacity = BLOCK * 16 * CH;

        let (mut mic_tx, mic_rx) = RingBuffer::<f32>::new(capacity);
        let (out_tx, mut out_rx) = RingBuffer::<f32>::new(capacity);

        let stop = Arc::new(AtomicBool::new(false));
        let config = PipelineConfig {
            sample_rate: 48_000,
            channels: CH,
            block: BLOCK,
        };

        let handle = {
            let stop = Arc::clone(&stop);
            let stats = Arc::new(EngineStats::default());
            let (sink, _counters) = test_sink(out_tx, SinkRole::Monitor, BLOCK, 0);
            let (dsp_tx, dsp_rx) = RingBuffer::<DspCommand>::new(DSP_COMMAND_CAPACITY);
            let dsp = DspChain::from_state(&DspState::new(), 48_000, CH, BLOCK * 4);
            thread::spawn(move || {
                // Holding the producer keeps the command ring connected; the
                // test never sends anything, so the chain stays bypassed.
                let _dsp_tx = dsp_tx;
                worker_loop(
                    mic_rx,
                    vec![sink],
                    dsp,
                    dsp_rx,
                    Arc::new(AtomicBool::new(true)),
                    Arc::new(AtomicU32::new(1.0f32.to_bits())),
                    None, // bypass mode: no VST round trip in this test
                    None,
                    config,
                    stats,
                    stop,
                )
            })
        };

        let mut next_frame = 0usize;
        let mut received: Vec<f32> = Vec::new();
        let mut buf = vec![0.0f32; BLOCK * CH];
        let deadline = Instant::now() + Duration::from_secs(10);

        while received.len() < FRAMES * CH && Instant::now() < deadline {
            if next_frame < FRAMES {
                let end = (next_frame + BLOCK).min(FRAMES);
                let chunk: Vec<f32> = (next_frame..end)
                    .flat_map(|f| [f as f32, f as f32])
                    .collect();
                let (pushed, _rest) = mic_tx.push_partial_slice(&chunk);
                next_frame += pushed.len() / CH;
            }
            let (popped, _rest) = out_rx.pop_partial_slice(&mut buf);
            received.extend_from_slice(popped);
            if popped.is_empty() {
                thread::sleep(Duration::from_millis(1));
            }
        }

        stop.store(true, Ordering::Release);
        let _ = handle.join();

        assert!(
            received.len() >= FRAMES * CH,
            "received {} of {} samples",
            received.len(),
            FRAMES * CH
        );

        let mut previous = -1.0f32;
        for frame in received.chunks(CH) {
            assert_eq!(frame[0], frame[1], "channels swapped");
            assert!(
                frame[0] > previous,
                "frames out of order: {} after {previous}",
                frame[0]
            );
            assert!(
                frame[0] - previous <= 1.0,
                "dropped {} frames",
                frame[0] - previous - 1.0
            );
            previous = frame[0];
        }
    }
}
