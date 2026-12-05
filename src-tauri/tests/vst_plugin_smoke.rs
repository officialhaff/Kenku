//! Opt-in smoke test of the VST2 hosting path with a real plugin.
//!
//! Run it with a stereo effect that has an audio input and output, e.g.
//!
//! ```text
//! set KENKU_TEST_VST=C:\Program Files\Steinberg\VSTPlugins\Youlean Loudness Meter 2.dll
//! cargo test --test vst_plugin_smoke -- --nocapture
//! ```
//!
//! Without `KENKU_TEST_VST` the test is skipped, so the default suite never
//! depends on what happens to be installed on the machine.

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use kenku_lib::audio::host::HostManager;

fn host_binary() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "kenku-vst-host.exe"
    } else {
        "kenku-vst-host"
    };
    let mut dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    for _ in 0..5 {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

#[test]
fn real_plugin_processes_audio_without_artefacts() {
    let Ok(plugin) = std::env::var("KENKU_TEST_VST") else {
        eprintln!("skipping: set KENKU_TEST_VST to a stereo VST2 .dll to run this test");
        return;
    };
    if host_binary().is_none() {
        eprintln!("skipping: build the helper first with `cargo build --bins`");
        return;
    }

    const BLOCK: usize = 256;
    const CHANNELS: usize = 2;
    const BLOCKS: usize = 120; // ~0.64 s at 48 kHz

    let manager = HostManager::new();
    let io = manager
        .ensure_started(48_000, CHANNELS as u32, BLOCK as u32)
        .expect("host process should start");

    let deadline = Instant::now() + Duration::from_secs(15);
    while !io.is_ready() && Instant::now() < deadline {
        assert!(io.is_alive(), "host died before becoming ready");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(io.is_ready(), "host did not become ready in time");

    manager.load(0, &plugin).expect("load command accepted");

    // Loading happens on the control thread, the confirmation arrives later.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = manager.status();
        if !status.slots[0].loading && status.slots[0].name.is_some() {
            break;
        }
        assert!(Instant::now() < deadline, "plugin never finished loading");
        assert!(io.is_alive(), "host died while loading the plugin");
        thread::sleep(Duration::from_millis(20));
    }
    eprintln!("loaded: {:?}", manager.status().slots[0]);

    // 440 Hz sine, amplitude 0.5, interleaved.
    let mut sent: Vec<f32> = Vec::with_capacity(BLOCK * CHANNELS * BLOCKS);
    for block in 0..BLOCKS {
        for frame in 0..BLOCK {
            let n = (block * BLOCK + frame) as f32;
            let value = 0.5 * (2.0 * std::f32::consts::PI * 440.0 * n / 48_000.0).sin();
            sent.push(value);
            sent.push(value);
        }
    }

    let mut received: Vec<f32> = Vec::with_capacity(sent.len());
    let mut buf = vec![0.0f32; BLOCK * CHANNELS];
    let mut offset = 0usize;
    let deadline = Instant::now() + Duration::from_secs(30);

    while received.len() < sent.len() && Instant::now() < deadline {
        if offset < sent.len() {
            let end = (offset + BLOCK * CHANNELS).min(sent.len());
            let pushed = io.push_input(&sent[offset..end], CHANNELS);
            if pushed > 0 {
                io.signal();
                offset += pushed * CHANNELS;
            }
        }
        let frames = io.pop_output(&mut buf, CHANNELS);
        if frames > 0 {
            received.extend_from_slice(&buf[..frames * CHANNELS]);
        } else {
            thread::sleep(Duration::from_millis(2));
        }
    }

    assert_eq!(
        received.len(),
        sent.len(),
        "plugin returned {} of {} samples",
        received.len(),
        sent.len()
    );
    assert!(
        received.iter().all(|s| s.is_finite()),
        "plugin produced non-finite samples"
    );
    assert!(
        received.iter().all(|s| s.abs() <= 8.0),
        "plugin output is wildly out of range"
    );

    // Skip the first blocks (plugin start-up) and compare loudness.
    let start = (BLOCKS / 4) * BLOCK * CHANNELS;
    let tail = &received[start..];
    let reference = &sent[start..];
    let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
    let rms_in = (reference.iter().map(|s| s * s).sum::<f32>() / reference.len() as f32).sqrt();
    let max_diff = tail
        .iter()
        .zip(reference)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    eprintln!("rms in {rms_in:.4} / out {rms:.4}, max |out - in| = {max_diff:.4}");

    assert!(
        rms > 0.01,
        "plugin output is silent (rms = {rms}); is it an effect with an audio input?"
    );

    let (dropped_in, dropped_out) = io.dropped_samples();
    assert_eq!(
        (dropped_in, dropped_out),
        (0, 0),
        "rings dropped samples while a plugin was loaded"
    );
}
