//! The rack has to be usable before the audio pipeline runs.
//!
//! Presets are normally applied right after the app opens, when the audio
//! pipeline - and therefore the plugin host - has not been started yet. The
//! engine starts the helper on demand for that (with an idle configuration that
//! `start()` later replaces), which is what this test covers.
//!
//! It lives in its own test binary: the helper maps a fixed shared-memory name,
//! so two hosts in one process would fight over the same mapping.
//!
//! Skipped when the helper binary has not been built yet (`cargo build --bins`).

use std::path::PathBuf;

use kenku_lib::audio::AudioEngine;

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
fn the_host_starts_on_demand_for_the_rack() {
    if host_binary().is_none() {
        eprintln!("skipping: build the helper first with `cargo build --bins`");
        return;
    }

    let engine = AudioEngine::new();
    assert!(
        !engine.vst_status().alive,
        "nothing should be running before the rack is touched"
    );

    engine
        .ensure_vst_host()
        .expect("the host should start without the audio pipeline");

    let status = engine.vst_status();
    assert!(status.alive, "the helper process is not running");
    assert!(
        status.slots.iter().all(|slot| slot.name.is_none()),
        "the rack starts empty"
    );

    // Slots without a plugin must not block a preset save.
    assert!(
        engine.dump_vst_params(0).is_err(),
        "dumping an empty slot has to be rejected"
    );

    engine.shutdown_vst_host();
    assert!(!engine.vst_status().alive, "shutdown has to stop the helper");
}
