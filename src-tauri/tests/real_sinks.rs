//! Real-hardware integration test for the multi-destination pipeline.
//!
//! Give it the endpoint names of your machine, e.g.
//!
//! ```text
//! $env:KENKU_TEST_INPUT   = 'Микрофон (fifine Microphone)'
//! $env:KENKU_TEST_MONITOR = 'Realtek Digital Output (Realtek(R) Audio)'
//! $env:KENKU_TEST_CABLE   = 'Динамики (VB-Audio Virtual Cable)'
//! cargo test --test real_sinks -- --nocapture
//! ```
//!
//! Pick a monitor that is silent (S/PDIF / HDMI without speakers) when running
//! this unattended: the microphone is routed to it at unity gain.
//!
//! Without the environment variables every test skips, so the default suite never
//! depends on the machine.

use std::sync::{Mutex, MutexGuard};
use std::thread::sleep;
use std::time::Duration;

use kenku_lib::audio::{list_devices, AudioEngine, InputChannelMode};

/// These tests open the *same* physical endpoints, so they must not run
/// concurrently: two engines on one WASAPI device in shared mode starve each
/// other and the counters show glitches that have nothing to do with the code
/// under test. `cargo test` runs the tests of one binary in parallel by default,
/// so the serialisation is done here instead of relying on `--test-threads=1`.
static SERIAL: Mutex<()> = Mutex::new(());

fn exclusive() -> MutexGuard<'static, ()> {
    // A panicking test poisons the lock; the next one still has to run.
    SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

struct Fixture {
    input: String,
    monitor: String,
    cable: String,
}

fn fixture() -> Option<Fixture> {
    let input = env("KENKU_TEST_INPUT")?;
    let monitor = env("KENKU_TEST_MONITOR")?;
    let cable = env("KENKU_TEST_CABLE")?;

    // Fail loudly if a name does not exist: silently skipping would hide typos.
    let devices = list_devices();
    for (role, name) in [("input", &input), ("monitor", &monitor), ("cable", &cable)] {
        let all = if role == "input" {
            &devices.inputs
        } else {
            &devices.outputs
        };
        assert!(
            all.iter().any(|device| &device.name == name),
            "{role} device '{name}' not found; available: {:?}",
            all.iter().map(|d| &d.name).collect::<Vec<_>>()
        );
    }
    Some(Fixture {
        input,
        monitor,
        cable,
    })
}

#[test]
fn two_destinations_run_without_drops() {
    let _serial = exclusive();
    let Some(fx) = fixture() else {
        eprintln!("skipping: set KENKU_TEST_INPUT/MONITOR/CABLE");
        return;
    };

    let engine = AudioEngine::new();
    engine
        .start(&fx.input, Some(&fx.monitor), Some(&fx.cable), 256, InputChannelMode::Stereo)
        .expect("start with two destinations");

    // Warm-up: the host process, its threads and the device streams need a few
    // periods to spin up, so the counters are only meaningful afterwards.
    sleep(Duration::from_millis(600));
    let warm = engine.audio_stats();
    assert!(warm.running);
    assert_eq!(warm.sinks.len(), 2, "both destinations must be open");

    sleep(Duration::from_millis(1200));
    let stats = engine.audio_stats();
    println!("{stats:#?}");

    assert_eq!(
        stats.sinks.iter().filter(|sink| sink.role == "monitor").count(),
        1
    );
    assert_eq!(
        stats.sinks.iter().filter(|sink| sink.role == "output").count(),
        1
    );
    for (before, after) in warm.sinks.iter().zip(stats.sinks.iter()) {
        // Sustained glitching, lost audio and resyncs are failures. A single
        // device-level hiccup is tolerated: this machine has several USB audio
        // endpoints and the test itself spawns a plugin host, which is a far
        // noisier environment than the app (an isolated run is 0 for 0 here).
        let xruns = after.xruns - before.xruns;
        println!(
            "'{}': {} xruns, {} dropped, {} resyncs in 1.2 s",
            after.name,
            xruns,
            after.dropped - before.dropped,
            after.resyncs - before.resyncs
        );
        assert!(
            xruns <= 2,
            "'{}' glitched in the steady state: {xruns} xruns in 1.2 s",
            after.name
        );
        assert_eq!(
            after.dropped, before.dropped,
            "'{}' lost samples in the steady state: {} -> {}",
            after.name, before.dropped, after.dropped
        );
        assert_eq!(
            after.resyncs, before.resyncs,
            "'{}' had to resync in the steady state: {} -> {}",
            after.name, before.resyncs, after.resyncs
        );
    }
    assert_eq!(stats.input_xruns, 0, "capture must be clean");
    assert_eq!(stats.block_frames, 256);

    // The level meter on the cable's recording side must be running: that is the
    // exact signal the other application (Discord, OBS, ...) records.
    assert!(
        stats.cable_peak.is_some(),
        "the virtual output should expose a level meter"
    );
    println!(
        "cable level: {:.4} ({:.0} dBFS)",
        stats.cable_peak.unwrap_or(0.0),
        20.0 * stats.cable_peak.unwrap_or(0.0).max(1e-9).log10()
    );

    engine.stop().expect("stop");
    let stopped = engine.audio_stats();
    assert!(!stopped.running);
    assert!(stopped.sinks.is_empty());
}

#[test]
fn virtual_output_works_without_a_monitor() {
    let _serial = exclusive();
    let Some(fx) = fixture() else {
        eprintln!("skipping: set KENKU_TEST_INPUT/MONITOR/CABLE");
        return;
    };

    let engine = AudioEngine::new();
    engine
        .start(&fx.input, None, Some(&fx.cable), 256, InputChannelMode::Stereo)
        .expect("start with only a virtual output");
    sleep(Duration::from_millis(800));
    let stats = engine.audio_stats();
    assert!(stats.running);
    assert_eq!(stats.sinks.len(), 1);
    assert_eq!(stats.sinks[0].role, "output");
    assert_eq!(stats.sinks[0].name, fx.cable);
    engine.stop().expect("stop");
}

#[test]
fn the_same_device_twice_is_opened_once() {
    let _serial = exclusive();
    let Some(fx) = fixture() else {
        eprintln!("skipping: set KENKU_TEST_INPUT/MONITOR/CABLE");
        return;
    };

    let engine = AudioEngine::new();
    engine
        .start(&fx.input, Some(&fx.monitor), Some(&fx.monitor), 256, InputChannelMode::Stereo)
        .expect("start with a duplicated destination");
    sleep(Duration::from_millis(600));
    let stats = engine.audio_stats();
    assert_eq!(stats.sinks.len(), 1, "the same endpoint must not be doubled");
    engine.stop().expect("stop");
}

/// Highest cable level seen during a short window, in `samples` x 100 ms steps.
fn loudest_cable_peak(engine: &AudioEngine, samples: usize) -> f32 {
    let mut loudest = 0.0f32;
    for _ in 0..samples {
        sleep(Duration::from_millis(100));
        if let Some(peak) = engine.audio_stats().cable_peak {
            loudest = loudest.max(peak);
        }
    }
    loudest
}

/// "Hear myself" is a live toggle: muting the monitor must leave the virtual
/// output - and therefore a Discord call - completely untouched.
#[test]
fn muting_the_monitor_keeps_the_virtual_output_alive() {
    let _serial = exclusive();
    let Some(fx) = fixture() else {
        eprintln!("skipping: set KENKU_TEST_INPUT/MONITOR/CABLE");
        return;
    };

    let engine = AudioEngine::new();
    engine
        .start(&fx.input, Some(&fx.monitor), Some(&fx.cable), 256, InputChannelMode::Stereo)
        .expect("start with a monitor and a cable");
    // Monitoring is off until the window's switch turns it on (a monitor on the
    // default playback device is what a Discord screen share records), so the test
    // enables it explicitly instead of relying on the startup state.
    assert!(
        !engine.audio_stats().monitor_enabled,
        "monitoring starts off"
    );
    engine.set_monitor(true).expect("unmute the monitor");
    assert!(
        engine.audio_stats().monitor_enabled,
        "the engine must report the enabled state"
    );
    sleep(Duration::from_millis(800));

    let before = loudest_cable_peak(&engine, 3);

    engine.set_monitor(false).expect("mute the monitor");
    assert!(
        !engine.audio_stats().monitor_enabled,
        "the engine must report the muted state"
    );
    // Let whatever was already buffered play out.
    sleep(Duration::from_millis(300));
    let after = loudest_cable_peak(&engine, 4);

    println!("cable level: {before:.5} -> {after:.5} with the monitor muted");
    assert!(
        engine
            .audio_stats()
            .sinks
            .iter()
            .any(|sink| sink.role == "monitor"),
        "the monitor stream stays open, it is only fed silence"
    );
    if before > 0.0002 {
        assert!(
            after > 0.0002,
            "the virtual output must keep the voice while monitoring is off, got {after}"
        );
    } else {
        eprintln!("the microphone is silent here, only checking the plumbing");
    }

    engine.set_monitor(true).expect("unmute the monitor");
    assert!(engine.audio_stats().monitor_enabled);
    engine.stop().expect("stop");
}

#[test]
fn starting_without_any_destination_is_rejected() {
    let _serial = exclusive();
    let Some(fx) = fixture() else {
        eprintln!("skipping: set KENKU_TEST_INPUT/MONITOR/CABLE");
        return;
    };
    let engine = AudioEngine::new();
    let err = engine
        .start(&fx.input, None, None, 256, InputChannelMode::Stereo)
        .expect_err("starting without a destination must fail");
    assert!(err.contains("destination"), "unexpected error: {err}");
}

/// The microphone bar under the input picker has to work *before* the pipeline
/// is started, and it must never keep the microphone once the pipeline needs it.
#[test]
fn microphone_preview_meters_the_input_without_the_pipeline() {
    let _serial = exclusive();
    let Some(fx) = fixture() else {
        eprintln!("skipping: set KENKU_TEST_INPUT/MONITOR/CABLE");
        return;
    };

    let engine = AudioEngine::new();
    assert_eq!(engine.mic_level(), None, "nothing is metering yet");

    engine
        .start_mic_monitor(&fx.input)
        .expect("open the preview capture");
    // A fresh stream needs a period or two before it reports anything.
    sleep(Duration::from_millis(400));
    let level = engine.mic_level().expect("the preview must report a level");
    println!("preview level: {level:.5}");

    // Asking for the same device again keeps the open stream instead of
    // reopening it (the bar would blink otherwise).
    engine
        .start_mic_monitor(&fx.input)
        .expect("the same device must be reused");

    // The pipeline owns the microphone while it runs: `start` closes the
    // preview first, and the bar keeps working from the capture level.
    engine
        .start(&fx.input, Some(&fx.monitor), None, 256, InputChannelMode::Stereo)
        .expect("start with a monitor");
    sleep(Duration::from_millis(500));
    assert!(
        engine.mic_level().is_some(),
        "the bar must keep working while the pipeline runs"
    );

    engine.stop().expect("stop");
    assert_eq!(
        engine.mic_level(),
        None,
        "the preview closes with the pipeline and is not reopened by itself"
    );

    // A device that does not exist is an error, not a silently dead meter.
    assert!(
        engine
            .start_mic_monitor("kenku: no such microphone")
            .is_err(),
        "an unknown device must be reported"
    );
    engine.stop_mic_monitor();
}
