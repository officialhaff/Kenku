//! The panel's own settings - the part that is *not* the routing contract.
//!
//! `routing.json` belongs to the DSP window (which cable, which monitor, which
//! microphone) and is only read here. This file is the panel's own state: the three
//! volumes, the passthrough switch and the last scanned folder. Small plain JSON in
//! `%LOCALAPPDATA%\kenku`, next to the presets - the same place and the same shape
//! every other setting in the project uses.

use std::path::PathBuf;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Monitor device the panel plays sounds to (empty = do not monitor).
    pub monitor: String,
    /// Level of the sounds on the cable - what the other application hears.
    pub master: f32,
    /// Headphone level of the monitor - what only the user hears.
    pub monitor_gain: f32,
    /// Passthrough microphone (empty = system default) and its level.
    pub mic: String,
    pub mic_gain: f32,
    pub passthrough: bool,
    /// Last scanned folder, so the panel comes back where it was left.
    pub folder: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            monitor: String::new(),
            // A sound panel that comes in at unity is a good way to blow the
            // cable's headroom out on the first meme; -6 dB is a sane start.
            master: 0.5,
            // The headphones start at the same level, but they are a *separate*
            // knob: pushing the cable to 100 % no longer makes the user's ears pay
            // for it.
            monitor_gain: 0.5,
            mic: String::new(),
            mic_gain: 1.0,
            passthrough: false,
            folder: String::new(),
        }
    }
}

impl Settings {
    /// Reads the file; anything missing or broken falls back to the defaults - a
    /// corrupt settings file must never stop the panel.
    pub fn load() -> Settings {
        let Some(path) = path() else {
            return Settings::default();
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Settings::default();
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Settings are a convenience: a failed write is ignored on purpose.
    pub fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(&path, text);
        }
    }
}

/// `%LOCALAPPDATA%\kenku\soundboard.json`.
fn path() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    Some(base.join("kenku").join("soundboard.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_fields_fall_back_to_the_defaults() {
        // An older or hand-edited file may lack the fields added later.
        let parsed: Settings = serde_json::from_str(r#"{"master": 0.8}"#).expect("parse");
        assert_eq!(parsed.master, 0.8);
        assert_eq!(parsed.monitor_gain, Settings::default().monitor_gain);
        assert!(!parsed.passthrough);
    }

    #[test]
    fn round_trips_through_json() {
        let settings = Settings {
            monitor: "Динамики".to_string(),
            master: 1.5,
            monitor_gain: 0.25,
            mic: "Микрофон".to_string(),
            mic_gain: 0.75,
            passthrough: true,
            folder: r"C:\sounds".to_string(),
        };
        let text = serde_json::to_string(&settings).expect("serialize");
        let back: Settings = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back.master, 1.5);
        assert_eq!(back.monitor_gain, 0.25);
        assert_eq!(back.monitor, "Динамики");
        assert!(back.passthrough);
    }
}
