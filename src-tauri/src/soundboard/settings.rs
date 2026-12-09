//! The panel's own settings - the part that is *not* the routing contract.
//!
//! `routing.json` belongs to the DSP window (which cable, which monitor, which
//! microphone) and is only read here. This file is the panel's own state: the three
//! volumes, the passthrough switch and the last scanned folder. Small plain JSON in
//! `%LOCALAPPDATA%\kenku`, next to the presets - the same place and the same shape
//! every other setting in the project uses.

use std::path::PathBuf;

/// One library entry as it is stored on disk.
///
/// The file used to be a plain array of paths, so `#[serde(untagged)]` keeps those
/// files readable: a library created before hotkeys existed still loads, and a file
/// written today uses the object form (`{ "path": ..., "hotkey": ... }`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(untagged)]
pub enum StoredSound {
    /// Old shape: just the path.
    Path(String),
    /// Current shape: the path plus the hotkey bound to it.
    Slot {
        path: String,
        #[serde(default)]
        hotkey: Option<String>,
    },
}

impl StoredSound {
    pub fn new(path: String, hotkey: Option<String>) -> Self {
        StoredSound::Slot { path, hotkey }
    }

    pub fn path(&self) -> &str {
        match self {
            StoredSound::Path(path) => path,
            StoredSound::Slot { path, .. } => path,
        }
    }

    pub fn hotkey(&self) -> Option<&str> {
        match self {
            StoredSound::Path(_) => None,
            StoredSound::Slot { hotkey, .. } => hotkey.as_deref(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Virtual output the sounds are written to.
    ///
    /// `None` means the panel has never been told: it is seeded **once** from the
    /// DSP window's `routing.json` and belongs to the panel from then on, so the
    /// two windows can be pointed at different cables without one hiding the
    /// other's choice. `Some("")` means "automatic" - the panel picks a virtual
    /// cable itself (`Soundboard::open`), which is why a fresh install makes
    /// sound even when the DSP window has never been configured.
    pub cable: Option<String>,
    /// Monitor device the panel plays sounds to (empty = do not monitor).
    pub monitor: String,
    /// Level of the sounds on the cable - what the other application hears.
    pub master: f32,
    /// Headphone level of the monitor - what only the user hears.
    pub monitor_gain: f32,
    /// Passthrough microphone (empty = system default) and its level.
    pub mic: String,
    pub mic_gain: f32,
    /// Microphone trim in dB: the "Mic gain" slider, the answer to a microphone that
    /// is too quiet (`-24..=+24`; the same range the DSP chain's `Gain` effect
    /// offers). Separate from `mic_gain`, which is the mix level.
    pub mic_boost: f32,
    /// Which of that microphone's channels feed the cable: `stereo` (the raw
    /// mapping), `left`, `right` or `mix`. Stored as text so an unknown value from
    /// an older or hand-edited file cannot fail the parse - `InputChannelMode::parse`
    /// falls back to `stereo`.
    pub mic_channels: String,
    pub passthrough: bool,
    /// Last folder the user scanned, so the path field comes back filled.
    pub folder: String,
    /// The library itself: absolute paths in the order the user added them, each
    /// with the hotkey bound to it. This is the list the panel shows and the one the
    /// hotkeys are registered from.
    pub sounds: Vec<StoredSound>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            cable: None,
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
            // 0 dB: a file written by an older build, and a fresh install, keep the
            // voice exactly as it was - the trim is opt-in.
            mic_boost: 0.0,
            mic_channels: "stereo".to_string(),
            passthrough: false,
            folder: String::new(),
            sounds: Vec::new(),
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
    ///
    /// Written atomically - the panel and a second instance can save at the same
    /// time (SECURITY-AUDIT.md, S-12).
    pub fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            crate::app_settings::write_atomic(&path, &text);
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
        assert_eq!(parsed.mic_channels, "stereo", "a new field defaults to stereo");
        assert_eq!(parsed.mic_boost, 0.0, "no trim saved means an untouched voice");
        assert!(!parsed.passthrough);
        // No cable saved yet: the panel may still take the DSP window's one.
        assert_eq!(parsed.cable, None);
    }

    #[test]
    fn round_trips_through_json() {
        let settings = Settings {
            cable: Some("CABLE Input (VB-Audio Virtual Cable)".to_string()),
            monitor: "Динамики".to_string(),
            master: 1.5,
            monitor_gain: 0.25,
            mic: "Микрофон".to_string(),
            mic_gain: 0.75,
            mic_boost: 12.0,
            mic_channels: "left".to_string(),
            passthrough: true,
            folder: r"C:\sounds".to_string(),
            sounds: vec![
                StoredSound::new(
                    r"C:\sounds\airhorn.mp3".to_string(),
                    Some("Ctrl+Shift+1".to_string()),
                ),
                StoredSound::new(r"C:\sounds\bruh.wav".to_string(), None),
            ],
        };
        let text = serde_json::to_string(&settings).expect("serialize");
        let back: Settings = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back.master, 1.5);
        assert_eq!(back.monitor_gain, 0.25);
        assert_eq!(back.monitor, "Динамики");
        assert_eq!(
            back.cable.as_deref(),
            Some("CABLE Input (VB-Audio Virtual Cable)"),
            "the panel's own cable survives a restart"
        );
        assert_eq!(back.mic_channels, "left");
        assert_eq!(back.mic_boost, 12.0, "the mic trim survives a restart");
        assert!(back.passthrough);
        assert_eq!(back.sounds.len(), 2, "the library is part of the settings");
        assert_eq!(back.sounds[0].path(), r"C:\sounds\airhorn.mp3");
        assert_eq!(back.sounds[0].hotkey(), Some("Ctrl+Shift+1"));
        assert_eq!(back.sounds[1].hotkey(), None);
    }

    /// A library written before hotkeys existed is a plain array of paths, and it
    /// still has to load (the panel would otherwise look like it lost everything).
    #[test]
    fn a_library_from_before_hotkeys_still_loads() {
        let parsed: Settings =
            serde_json::from_str(r#"{"sounds": ["C:\\sounds\\a.mp3"]}"#).expect("parse");
        assert_eq!(parsed.sounds.len(), 1);
        assert_eq!(parsed.sounds[0].path(), r"C:\sounds\a.mp3");
        assert_eq!(parsed.sounds[0].hotkey(), None);
    }
}
