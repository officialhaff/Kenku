//! Opt-in test of the preset round trip with a real plugin.
//!
//! It checks the three pieces a preset relies on: the parameter dump
//! (`DumpState`), applying explicit values while a plugin is loaded (`Load` with
//! `values`) and the slot snapshot that follows it, so a host restart keeps the
//! preset's settings.
//!
//! ```text
//! set KENKU_TEST_VST=C:\Program Files\Steinberg\VSTPlugins\Youlean Loudness Meter 2.dll
//! cargo test --test preset_live -- --nocapture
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

/// Blocks until the host reports the slot as instantiated.
fn wait_loaded(manager: &HostManager, slot: usize) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = manager.status();
        if let Some(info) = status.slots.get(slot) {
            if info.name.is_some() && !info.loading {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "slot {slot} did not finish loading: {}",
            status.error.unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_preset_brings_a_plugins_values_back() {
    let Ok(plugin) = std::env::var("KENKU_TEST_VST") else {
        eprintln!("skipping: set KENKU_TEST_VST to a VST2 .dll with parameters to run this test");
        return;
    };
    if host_binary().is_none() {
        eprintln!("skipping: build the helper first with `cargo build --bins`");
        return;
    }

    let manager = HostManager::new();
    let _io = manager
        .ensure_started(48_000, 2, 512)
        .expect("host process should start");

    // The snapshot is keyed by (path, slot), so this test overwrites whatever the
    // machine had for that pair. Remember it and put it back at the end.
    let previous = vst_state::load(&plugin, 0);

    manager.load(0, &plugin).expect("plugin should load");
    wait_loaded(&manager, 0);

    // What a preset saves: the values the knobs have right now.
    let before = manager.dump_state(0).expect("the host should dump parameters");
    if before.is_empty() {
        eprintln!("skipping: {plugin} has no parameters to save");
        manager.shutdown();
        return;
    }

    // What a preset load does: instantiate the plugin again with these values.
    let mut changed = before.clone();
    let target = if before[0] > 0.5 { 0.25 } else { 0.75 };
    changed[0] = target;
    manager
        .load_with_values(0, &plugin, changed)
        .expect("plugin should load with preset values");
    wait_loaded(&manager, 0);

    let after = manager.dump_state(0).expect("the host should dump parameters");
    assert_eq!(after.len(), before.len(), "the parameter count changed");
    assert!(
        (after[0] - target).abs() < 0.05,
        "parameter 0 came back as {} instead of {target}",
        after[0]
    );

    // `load_with_values` also writes the slot snapshot, so a restarted host (a
    // new buffer size, a crash) restores the preset instead of the defaults.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut snapshot = vst_state::load(&plugin, 0);
    while snapshot.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
        snapshot = vst_state::load(&plugin, 0);
    }
    let snapshot = snapshot.expect("the slot snapshot should be written");
    assert_eq!(snapshot.len(), after.len());
    assert!(
        (snapshot[0] - after[0]).abs() < 0.05,
        "the snapshot holds {} instead of {}",
        snapshot[0],
        after[0]
    );

    manager.shutdown();

    // Leave the machine the way it was found.
    match previous {
        Some(values) => {
            let _ = vst_state::save(&plugin, 0, &values);
        }
        None => {
            let _ = vst_state::forget(&plugin, 0);
        }
    }
}
