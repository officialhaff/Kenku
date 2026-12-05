//! Remembers the parameter values of a VST2 plugin between sessions.
//!
//! The host process has to re-create a plugin instance whenever the plugin moves
//! to another slot (or is replaced), and a fresh instance always starts with its
//! defaults. The values the plugin exposes through the VST2 parameter API are the
//! state that matters, so they are written to
//! `%LOCALAPPDATA%\kenku\vst-state\<hash>-<slot>.params` and applied again right
//! after the new instance is created.
//!
//! The key is the plugin **path and the slot**: the same .dll loaded into two
//! slots keeps two independent sets of settings. A move therefore copies the
//! snapshot from the source slot into the target one (see `HostManager::move_slot`
//! and `SlotStateRef`).
//!
//! Layout (little endian): `KPRM1\0`, `u32` count, `f32` values.

use std::fs;
use std::path::PathBuf;

const MAGIC: &[u8; 6] = b"KPRM1\0";
/// A guard against reading a corrupt file into a huge allocation.
const MAX_VALUES: usize = 1 << 16;

/// Directory that holds one file per known plugin, created on demand.
pub fn state_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    Some(base.join("kenku").join("vst-state"))
}

/// File that belongs to `plugin_path` in `slot` (paths are case-insensitive, like
/// Windows itself).
pub fn state_path(plugin_path: &str, slot: usize) -> Option<PathBuf> {
    let dir = state_dir()?;
    Some(dir.join(file_name(plugin_path, slot)))
}

/// Writes the parameter values of the plugin at `plugin_path` in `slot`.
pub fn save(plugin_path: &str, slot: usize, values: &[f32]) -> Result<PathBuf, String> {
    let dir = state_dir().ok_or_else(|| "no application data directory is available".to_string())?;
    save_in(&dir, plugin_path, slot, values)
}

/// Reads the parameter values back. `None` when nothing was saved yet or the
/// file cannot be trusted (a plugin update may change the parameter count).
pub fn load(plugin_path: &str, slot: usize) -> Option<Vec<f32>> {
    load_in(&state_dir()?, plugin_path, slot)
}

/// Forgets the saved state of a plugin in one slot.
pub fn forget(plugin_path: &str, slot: usize) -> bool {
    state_path(plugin_path, slot)
        .map(|path| fs::remove_file(path).is_ok())
        .unwrap_or(false)
}

fn save_in(
    dir: &std::path::Path,
    plugin_path: &str,
    slot: usize,
    values: &[f32],
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let path = dir.join(file_name(plugin_path, slot));

    let mut bytes = Vec::with_capacity(MAGIC.len() + 4 + values.len() * 4);
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for value in values {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    fs::write(&path, &bytes).map_err(|err| format!("{}: {err}", path.display()))?;
    Ok(path)
}

fn load_in(dir: &std::path::Path, plugin_path: &str, slot: usize) -> Option<Vec<f32>> {
    parse(&fs::read(dir.join(file_name(plugin_path, slot))).ok()?)
}

/// One file per (plugin, slot) pair: the same .dll in two slots keeps two sets of
/// settings, which is what makes "move" a copy rather than a shared state.
fn file_name(plugin_path: &str, slot: usize) -> String {
    format!(
        "{:016x}-{slot}.params",
        fnv1a(plugin_path.to_lowercase().as_bytes())
    )
}

fn parse(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.len() < MAGIC.len() + 4 || &bytes[..MAGIC.len()] != MAGIC {
        return None;
    }
    let mut count = [0u8; 4];
    count.copy_from_slice(&bytes[MAGIC.len()..MAGIC.len() + 4]);
    let count = u32::from_le_bytes(count) as usize;
    if count > MAX_VALUES {
        return None;
    }
    let body = &bytes[MAGIC.len() + 4..];
    if body.len() < count * 4 {
        return None;
    }
    Some(
        body[..count * 4]
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
            .collect(),
    )
}

/// FNV-1a: tiny, dependency-free, and stable across runs - all a file name needs.
/// Shared with `preset.rs`, which keys preset files the same way.
pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_values() {
        let values: Vec<f32> = vec![0.0, 0.25, 0.5, 1.0, -3.75];
        let bytes = {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(MAGIC);
            bytes.extend_from_slice(&(values.len() as u32).to_le_bytes());
            for value in &values {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
            bytes
        };
        assert_eq!(parse(&bytes), Some(values));
    }

    #[test]
    fn rejects_a_foreign_or_truncated_file() {
        assert_eq!(parse(b"nope"), None);
        assert_eq!(parse(b"KPRM1\0\x02\0\0\0\x00\x00"), None, "short body");
        let mut wrong = Vec::from(*MAGIC);
        wrong.extend_from_slice(&9_999u32.to_le_bytes());
        assert_eq!(parse(&wrong), None, "absurd count");
    }

    #[test]
    fn keys_are_stable_and_path_specific() {
        let a = fnv1a(b"c:\\vst\\fabfilter micro.dll");
        let b = fnv1a(b"c:\\vst\\fabfilter micro.dll");
        let c = fnv1a(b"c:\\vst\\tdr nova.dll");
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn saves_loads_and_forgets_a_plugin() {
        let dir = std::env::temp_dir().join(format!("kenku-state-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let plugin = "C:\\VST\\Test Plugin.dll";
        assert_eq!(load_in(&dir, plugin, 0), None, "nothing saved yet");

        let path = save_in(&dir, plugin, 0, &[0.1, 0.9]).expect("state written");
        assert_eq!(load_in(&dir, plugin, 0), Some(vec![0.1, 0.9]));
        assert_eq!(path.parent(), Some(dir.as_path()));

        // Windows paths are case-insensitive, so the state has to follow.
        assert_eq!(
            load_in(&dir, "c:\\vst\\test plugin.DLL", 0),
            Some(vec![0.1, 0.9])
        );

        // Another plugin gets its own file.
        assert_eq!(load_in(&dir, "C:\\VST\\Other.dll", 0), None);
        save_in(&dir, "C:\\VST\\Other.dll", 0, &[1.0]).expect("second state written");
        assert_eq!(load_in(&dir, plugin, 0), Some(vec![0.1, 0.9]));
        assert_eq!(load_in(&dir, "C:\\VST\\Other.dll", 0), Some(vec![1.0]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same .dll in two slots keeps two independent sets of settings.
    #[test]
    fn slots_do_not_share_a_plugin_state() {
        let dir = std::env::temp_dir().join(format!("kenku-state-slots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let plugin = "C:\\VST\\Shared.dll";
        save_in(&dir, plugin, 0, &[0.25]).expect("slot 0 written");
        save_in(&dir, plugin, 7, &[0.75]).expect("slot 7 written");

        assert_eq!(load_in(&dir, plugin, 0), Some(vec![0.25]));
        assert_eq!(load_in(&dir, plugin, 7), Some(vec![0.75]));
        assert_eq!(load_in(&dir, plugin, 1), None, "slot 1 was never used");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
