//! Which plugins the user has explicitly loaded.
//!
//! A preset is a JSON file anybody can write - a download, another program of the
//! same user - and it carries absolute DLL paths. Loading those paths blindly
//! means "download a preset, click it, run code" (`SECURITY-AUDIT.md`, S-2). So a
//! plugin is only ever restored from a preset after the user has picked it once in
//! the plugin list: that explicit click is what puts it in here.
//!
//! The list lives in `%LOCALAPPDATA%\kenku\trusted-plugins.json`, next to the
//! presets it protects.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;

/// One file for the whole application.
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    Some(base.join("kenku").join("trusted-plugins.json"))
}

/// The key a plugin is remembered under: canonical path, case-insensitive.
///
/// Windows is case-insensitive, so `C:\VST\A.DLL` and `c:\vst\a.dll` are the same
/// plugin and must not be trusted twice. `canonicalize` also resolves `..` and
/// symlinks, so a preset cannot slip past with a differently spelled path.
pub fn key(plugin: &str) -> Option<String> {
    let canonical = std::fs::canonicalize(Path::new(plugin)).ok()?;
    Some(canonical.to_string_lossy().to_lowercase())
}

/// The set of plugins the user has picked themselves.
#[derive(Default)]
pub struct Trust {
    known: Mutex<BTreeSet<String>>,
}

impl Trust {
    /// Reads the file; a missing or broken one simply trusts nothing.
    pub fn load() -> Self {
        let mut known = BTreeSet::new();
        if let Some(path) = path() {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(list) = serde_json::from_str::<BTreeSet<String>>(&text) {
                    known = list;
                }
            }
        }
        Self {
            known: Mutex::new(known),
        }
    }

    /// True when this exact file has been loaded by the user before.
    pub fn is_trusted(&self, plugin: &str) -> bool {
        key(plugin)
            .map(|key| self.known.lock().contains(&key))
            .unwrap_or(false)
    }

    /// Remembers a plugin the user picked in the plugin list.
    ///
    /// Returns `true` when this call added something (and therefore saved).
    pub fn trust(&self, plugin: &str) -> bool {
        let Some(key) = key(plugin) else {
            return false;
        };
        let inserted = self.known.lock().insert(key);
        if inserted {
            self.save();
        }
        inserted
    }

    /// How many plugins are remembered (for the About tab and for tests).
    pub fn len(&self) -> usize {
        self.known.lock().len()
    }

    fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let list = self.known.lock().clone();
        if let Ok(text) = serde_json::to_string_pretty(&list) {
            crate::app_settings::write_atomic(&path, &text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key is the canonical path, so two spellings of one file map to one
    /// entry - and a file that does not exist has no key at all.
    #[test]
    fn keys_are_canonical_and_case_insensitive() {
        let exe = std::env::current_exe().expect("current exe");
        let lower = key(&exe.to_string_lossy()).expect("key");
        let upper = key(&exe.to_string_lossy().to_uppercase()).expect("key");
        assert_eq!(lower, upper);
        assert!(lower.ends_with(".exe"));
        assert_eq!(key("Z:\\nope\\nope.dll"), None, "missing file has no key");
    }
}
