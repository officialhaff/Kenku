//! End-to-end test of the out-of-process VST stage.
//!
//! It spawns the real `kenku-vst-host` helper, exchanges audio through the
//! shared-memory rings and checks that a plugin-less chain is a bit-exact
//! pass-through. That covers the whole cross-process plumbing: mapping creation,
//! the auto-reset event, block framing and the ring buffers.
//!
//! The test is skipped when the helper binary has not been built yet
//! (`cargo build --bins`).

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
fn host_is_a_bit_exact_passthrough_without_plugins() {
    if host_binary().is_none() {
        eprintln!("skipping: build the helper first with `cargo build --bins`");
        return;
    }

    const BLOCK: usize = 128;
    const CHANNELS: usize = 2;
    const BLOCKS: usize = 8;

    let manager = HostManager::new();
    let io = manager
        .ensure_started(48_000, CHANNELS as u32, BLOCK as u32)
        .expect("host process should start");

    // Wait until the host has opened the mapping and started its audio thread.
    let deadline = Instant::now() + Duration::from_secs(15);
    while !io.is_ready() && Instant::now() < deadline {
        assert!(io.is_alive(), "host died before becoming ready");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(io.is_ready(), "host did not become ready in time");

    let mut sent: Vec<f32> = Vec::with_capacity(BLOCK * CHANNELS * BLOCKS);
    for block in 0..BLOCKS {
        for frame in 0..BLOCK {
            let value = (block * BLOCK + frame) as f32;
            sent.push(value);
            sent.push(-value);
        }
    }

    let mut received: Vec<f32> = Vec::with_capacity(sent.len());
    let mut buf = vec![0.0f32; BLOCK * CHANNELS];
    let mut offset = 0usize;
    let deadline = Instant::now() + Duration::from_secs(15);

    while received.len() < sent.len() && Instant::now() < deadline {
        if offset < sent.len() {
            let chunk = &sent[offset..(offset + BLOCK * CHANNELS).min(sent.len())];
            let pushed = io.push_input(chunk, CHANNELS);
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
        "host returned {} of {} samples",
        received.len(),
        sent.len()
    );
    assert_eq!(received, sent, "host altered the audio it passed through");

    let (dropped_in, dropped_out) = io.dropped_samples();
    assert_eq!((dropped_in, dropped_out), (0, 0), "rings lost samples");

    // A graceful shutdown has to be quick: the host flushes the plugin settings on
    // `Quit`, so the manager waits for the process instead of killing it.
    let started = Instant::now();
    manager.shutdown();
    let elapsed = started.elapsed();
    eprintln!("graceful shutdown took {elapsed:?}");
    assert!(
        elapsed < Duration::from_secs(2),
        "shutdown took {elapsed:?}; the host was killed instead of exiting cleanly"
    );
    assert!(!manager.alive(), "the host should be gone after shutdown");
}
