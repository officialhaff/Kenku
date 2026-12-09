//! Device routing shared by the voice changer and the sound panel.
//!
//! The soundboard is a **separate process**, so "which cable / which monitor"
//! cannot live only in the DSP window's `localStorage` any more: that window
//! writes this file whenever the routing changes, and the soundboard reads it when
//! it starts - but only to *seed* a panel that has never picked its own devices.
//! After that the panel's own `soundboard.json` is the truth, so the two windows can
//! be pointed at different cables and neither one hides the other's choice. That
//! one-way copy is the whole contract between the two programs - everything else
//! (volumes, hotkeys, library) belongs to the soundboard.
//!
//! The module is dependency-free apart from `serde` on purpose: both binaries
//! include the very same file through `#[path]`, so they can never disagree
//! about the field names.

use std::path::PathBuf;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Routing {
    /// Microphone the voice is taken from. Unused by the soundboard.
    pub input: String,
    /// Local monitor (headphones / speakers). The soundboard plays sounds there
    /// only if the user asks for it.
    pub monitor: String,
    /// Virtual cable the processed voice is written to - and the output a sound
    /// panel that has never picked its own one starts on.
    pub cable: String,
    /// "Hear myself". The soundboard deliberately ignores it: it has its own
    /// monitor switch, otherwise muting the voice would also silence the sounds.
    pub monitor_on: bool,
}

impl Routing {
    /// Reads the file, falling back to "everything default" when it is missing
    /// or unreadable - a broken routing file must not stop the panel.
    pub fn load() -> Routing {
        let Some(path) = path() else {
            return Routing::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Routing::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = path().ok_or_else(|| "no %LOCALAPPDATA% directory".to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        // Both windows may write this file; a torn write would leave neither with a
        // usable routing (SECURITY-AUDIT.md, S-12).
        crate::app_settings::write_atomic(&path, &text);
        Ok(())
    }
}

/// `%LOCALAPPDATA%\kenku\routing.json`, next to the presets and the VST state.
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    Some(base.join("kenku").join("routing.json"))
}
