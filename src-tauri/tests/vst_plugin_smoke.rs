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
use kenku_lib::audio::vst_state;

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

    // --- Moving a plugin between slots (drag and drop in the UI) -------------
    // The chain order is the slot order, so a move reloads both slots.
    let wait_for_slot = |slot: usize, occupied: bool| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let status = manager.status();
            let entry = &status.slots[slot];
            if !entry.loading && entry.name.is_some() == occupied {
                return entry.clone();
            }
            assert!(
                Instant::now() < deadline,
                "slot {slot} never settled (occupied = {occupied})"
            );
            assert!(io.is_alive(), "host died while moving the plugin");
            thread::sleep(Duration::from_millis(20));
        }
    };

    let name = manager.status().slots[0].name.clone();
    manager.move_slot(0, 3).expect("move accepted");
    let moved = wait_for_slot(3, true);
    wait_for_slot(0, false);
    assert_eq!(moved.name, name, "the same plugin ended up in the new slot");
    eprintln!("moved: {:?} -> slot 3: {:?}", name, moved.name);

    // And back, so a swap-free move works in both directions.
    manager.move_slot(3, 0).expect("move back accepted");
    wait_for_slot(0, true);
    wait_for_slot(3, false);

    // --- Settings follow the plugin ------------------------------------------
    // The host has to create a new instance for the new slot, so the values are
    // written to %LOCALAPPDATA%\kenku\vst-state before the move and applied again
    // afterwards. Snapshots are keyed by (plugin, slot).
    const PARAM: i32 = 0;
    const VALUE: f32 = 0.42;
    manager.set_param(0, PARAM, VALUE).expect("parameter set");
    thread::sleep(Duration::from_millis(200)); // SetParam is asynchronous

    manager.move_slot(0, 5).expect("move with state accepted");
    wait_for_slot(5, true);
    wait_for_slot(0, false);

    // Dump what the *new* instance holds; if the restore worked this writes the
    // same value back over the saved file.
    manager.save_state(5).expect("state dump requested");
    thread::sleep(Duration::from_millis(300));
    let moved = vst_state::load(&plugin, 5).expect("the host wrote a settings file");
    eprintln!(
        "slot 5: {} parameters, #{} = {} (expected ~{})",
        moved.len(),
        PARAM,
        moved.get(PARAM as usize).copied().unwrap_or(f32::NAN),
        VALUE
    );
    assert!(!moved.is_empty(), "no parameters were remembered");
    assert!(
        (moved[PARAM as usize] - VALUE).abs() < 0.02,
        "the plugin lost its settings when it moved: got {}, expected {VALUE}",
        moved[PARAM as usize]
    );

    // --- The same .dll in two slots keeps two sets of settings ---------------
    // Give slot 5 a different value, then load the same plugin into slot 0: it has
    // to come back with the value it had during its earlier stay in slot 0.
    manager.set_param(5, PARAM, 0.11).expect("second value");
    thread::sleep(Duration::from_millis(200));
    manager.save_state(5).expect("dump slot 5");

    manager.load(0, &plugin).expect("load the same plugin into slot 0");
    wait_for_slot(0, true);
    manager.save_state(0).expect("dump slot 0");
    thread::sleep(Duration::from_millis(300));

    let slot0 = vst_state::load(&plugin, 0).expect("slot 0 snapshot");
    let slot5 = vst_state::load(&plugin, 5).expect("slot 5 snapshot");
    eprintln!("slot 0: {slot0:?}");
    eprintln!("slot 5: {slot5:?}");
    assert!(
        (slot0[PARAM as usize] - VALUE).abs() < 0.02,
        "slot 0 must keep its own value, got {}",
        slot0[PARAM as usize]
    );
    assert!(
        (slot5[PARAM as usize] - 0.11).abs() < 0.02,
        "slot 5 must keep its own value, got {}",
        slot5[PARAM as usize]
    );

    // Moving *out of* an empty slot has to be rejected by the manager.
    let err = manager.move_slot(3, 4).unwrap_err();
    assert!(
        err.contains("no plugin"),
        "unexpected error for an empty source: {err}"
    );

    // Leave the machine as we found it.
    vst_state::forget(&plugin, 0);
    vst_state::forget(&plugin, 3);
    vst_state::forget(&plugin, 5);
}
