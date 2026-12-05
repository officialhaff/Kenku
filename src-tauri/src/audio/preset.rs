//! User presets: a named snapshot of the voice settings and the plugin rack.
//!
//! A preset remembers what the app would otherwise only know per slot: the
//! pitch/noise-reduction settings and, for every occupied slot, the plugin path
//! together with its parameter values (the normalized `f32`s of the VST2
//! parameter API - the same numbers `vst_state` stores per slot). Loading a
//! preset re-creates the chain, so a chain can be recalled after a restart.
//!
//! One JSON file per preset lives in `%LOCALAPPDATA%\kenku\presets`. The file
//! name is a sanitized form of the preset name plus a short hash of it, so a
//! name may contain anything (spaces, slashes, emoji) without ever escaping the
//! folder - the real name is stored *inside* the file. Saving a name that
//! already exists updates that preset, and deleting a preset deletes its file.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use super::vst_state::fnv1a;

/// Layout version of the JSON file, so a future format can migrate older files.
pub const PRESET_VERSION: u32 = 1;
/// Longest preset name accepted; the UI limits its input to the same number.
pub const MAX_NAME_CHARS: usize = 64;
/// A preset is a small JSON file; anything bigger is not one of ours.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;

/// One occupied slot of the rack: which plugin sits where, and with what values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PresetSlot {
    pub slot: usize,
    /// Display name the host reported ("ValhallaSupermassive").
    #[serde(default)]
    pub name: String,
    /// Absolute path of the `.dll`; without it the slot cannot be restored.
    pub path: String,
    /// Normalized parameter values in parameter-index order.
    #[serde(default)]
    pub params: Vec<f32>,
}

/// A whole voice setup: the built-in effects plus the plugin rack.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preset {
    #[serde(default = "default_version")]
    pub version: u32,
    pub name: String,
    #[serde(default)]
    pub pitch_enabled: bool,
    #[serde(default)]
    pub pitch_semitones: f32,
    #[serde(default)]
    pub denoise_enabled: bool,
    #[serde(default)]
    pub denoise_intensity: f32,
    #[serde(default)]
    pub slots: Vec<PresetSlot>,
}

fn default_version() -> u32 {
    PRESET_VERSION
}

/// What the UI needs to draw the preset list - the parameter values stay on disk
/// until the preset is actually loaded.
#[derive(Debug, Clone, Serialize)]
pub struct PresetSummary {
    pub name: String,
    pub slot_count: usize,
    /// Plugin names, in slot order (used for the row's tooltip).
    pub plugins: Vec<String>,
    /// Last write time in milliseconds since the UNIX epoch (0 when unknown).
    pub modified: u64,
}

/// Directory that holds one file per preset, created on demand.
pub fn presets_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
    Some(base.join("kenku").join("presets"))
}

/// Lists every readable preset, sorted by name (case-insensitive).
pub fn list() -> Vec<PresetSummary> {
    match presets_dir() {
        Some(dir) => list_in(&dir),
        None => Vec::new(),
    }
}

/// Writes `preset`, replacing a preset with the same name (any capitalisation).
pub fn save(preset: &Preset) -> Result<PresetSummary, String> {
    let dir =
        presets_dir().ok_or_else(|| "no application data directory is available".to_string())?;
    save_in(&dir, preset)
}

/// Reads the preset called `name` back (case-insensitive).
pub fn load(name: &str) -> Result<Preset, String> {
    let dir =
        presets_dir().ok_or_else(|| "no application data directory is available".to_string())?;
    load_in(&dir, name)
}

/// Deletes the preset called `name` and with it its file on disk.
pub fn delete(name: &str) -> Result<(), String> {
    let dir =
        presets_dir().ok_or_else(|| "no application data directory is available".to_string())?;
    delete_in(&dir, name)
}

fn list_in(dir: &Path) -> Vec<PresetSummary> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut presets: Vec<PresetSummary> = entries
        .flatten()
        .filter(|entry| is_preset_file(&entry.path()))
        .filter_map(|entry| {
            let (preset, modified) = read_preset(&entry.path())?;
            Some(summary(&preset, modified))
        })
        .collect();
    presets.sort_by_key(|preset| preset.name.to_lowercase());
    presets
}

fn save_in(dir: &Path, preset: &Preset) -> Result<PresetSummary, String> {
    let name = normalize_name(&preset.name)?;
    // Saving an existing name updates that preset instead of leaving a second
    // file behind that differs only in capitalisation.
    let path = find_file(dir, &name).unwrap_or_else(|| dir.join(file_name(&name)));

    let mut stored = preset.clone();
    stored.name = name;
    stored.version = PRESET_VERSION;

    fs::create_dir_all(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    let json = serde_json::to_vec_pretty(&stored)
        .map_err(|err| format!("preset could not be encoded: {err}"))?;
    // Write next to the target and rename: a crash mid-save cannot leave a
    // truncated preset behind.
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, &json).map_err(|err| format!("{}: {err}", temp.display()))?;
    fs::rename(&temp, &path).map_err(|err| format!("{}: {err}", path.display()))?;

    Ok(summary(&stored, modified_ms(&path)))
}

fn load_in(dir: &Path, name: &str) -> Result<Preset, String> {
    let path = find_file(dir, name).ok_or_else(|| format!("no preset named \"{}\"", name.trim()))?;
    read_preset(&path)
        .map(|(preset, _)| preset)
        .ok_or_else(|| format!("{} is not a readable preset", path.display()))
}

fn delete_in(dir: &Path, name: &str) -> Result<(), String> {
    let path = find_file(dir, name).ok_or_else(|| format!("no preset named \"{}\"", name.trim()))?;
    fs::remove_file(&path).map_err(|err| format!("{}: {err}", path.display()))
}

fn summary(preset: &Preset, modified: u64) -> PresetSummary {
    let mut plugins: Vec<String> = preset
        .slots
        .iter()
        .map(|slot| {
            if slot.name.trim().is_empty() {
                file_stem_of(&slot.path)
            } else {
                slot.name.clone()
            }
        })
        .collect();
    plugins.sort();
    PresetSummary {
        name: preset.name.clone(),
        slot_count: preset.slots.len(),
        plugins,
        modified,
    }
}

/// Finds the file of the preset called `name`. The name inside the file is what
/// counts, so a renamed folder or a preset written by hand still opens.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let wanted = name.trim().to_lowercase();
    if wanted.is_empty() {
        return None;
    }
    let entries = fs::read_dir(dir).ok()?;
    let mut fallback = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_preset_file(&path) {
            continue;
        }
        match read_preset(&path) {
            Some((preset, _)) if preset.name.trim().to_lowercase() == wanted => return Some(path),
            // A half-written or foreign file: keep it as a last resort so the
            // deterministic name still resolves.
            None if path == dir.join(file_name(name)) => fallback = Some(path),
            _ => {}
        }
    }
    fallback
}

fn read_preset(path: &Path) -> Option<(Preset, u64)> {
    if fs::metadata(path).ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let preset: Preset = serde_json::from_slice(&bytes).ok()?;
    if preset.name.trim().is_empty() {
        return None;
    }
    Some((preset, modified_ms(path)))
}

fn is_preset_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

fn modified_ms(path: &Path) -> u64 {
    fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|age| age.as_millis() as u64)
        .unwrap_or(0)
}

/// Trims the name and rejects what cannot be a preset (empty / absurdly long).
fn normalize_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("a preset needs a name".to_string());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!(
            "the name may be at most {MAX_NAME_CHARS} characters long"
        ));
    }
    if name.chars().any(char::is_control) {
        return Err("the name may not contain control characters".to_string());
    }
    Ok(name.to_string())
}

/// Readable file name: a sanitized prefix plus a hash of the (lowercased) name,
/// so two presets can never fight over the same file.
fn file_name(name: &str) -> String {
    let mut stem = String::new();
    for ch in name.trim().chars().take(48) {
        let keep = ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '(' | ')' | '+' | '&');
        stem.push(if keep { ch } else { '_' });
    }
    let stem = stem.trim_matches(|ch: char| ch == ' ' || ch == '.');
    let stem = if stem.is_empty() { "preset" } else { stem };
    format!(
        "{stem}-{:08x}.json",
        (fnv1a(name.trim().to_lowercase().as_bytes()) & 0xffff_ffff) as u32
    )
}

fn file_stem_of(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kenku-preset-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn sample(name: &str) -> Preset {
        Preset {
            version: PRESET_VERSION,
            name: name.to_string(),
            pitch_enabled: true,
            pitch_semitones: -4.0,
            denoise_enabled: true,
            denoise_intensity: 0.35,
            slots: vec![
                PresetSlot {
                    slot: 0,
                    name: "ValhallaSupermassive".to_string(),
                    path: r"C:\VST\ValhallaSupermassive.dll".to_string(),
                    params: vec![0.1, 0.9],
                },
                PresetSlot {
                    slot: 3,
                    name: "TDR Nova".to_string(),
                    path: r"C:\VST\TDR Nova.dll".to_string(),
                    params: vec![0.5],
                },
            ],
        }
    }

    #[test]
    fn saves_lists_loads_and_deletes_a_preset() {
        let dir = temp_dir("roundtrip");

        let summary = save_in(&dir, &sample("Demon")).expect("preset written");
        assert_eq!(summary.name, "Demon");
        assert_eq!(summary.slot_count, 2);
        assert_eq!(
            summary.plugins,
            vec!["TDR Nova".to_string(), "ValhallaSupermassive".to_string()],
            "plugin names are sorted for the tooltip"
        );

        let listed = list_in(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Demon");

        let loaded = load_in(&dir, "Demon").expect("preset read back");
        assert_eq!(loaded.slots.len(), 2);
        assert_eq!(loaded.slots[1].path, r"C:\VST\TDR Nova.dll");
        assert_eq!(loaded.slots[0].params, vec![0.1, 0.9]);
        assert!(loaded.pitch_enabled);
        assert_eq!(loaded.pitch_semitones, -4.0);
        assert_eq!(loaded.denoise_intensity, 0.35);

        delete_in(&dir, "Demon").expect("preset deleted");
        assert!(list_in(&dir).is_empty());
        assert!(load_in(&dir, "Demon").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    /// Saving a name that already exists updates that preset - and its file -
    /// instead of leaving a duplicate behind.
    #[test]
    fn saving_the_same_name_updates_the_preset() {
        let dir = temp_dir("update");

        save_in(&dir, &sample("Demon")).expect("first save");
        let mut changed = sample("demon");
        changed.slots.truncate(1);
        let summary = save_in(&dir, &changed).expect("second save");

        assert_eq!(summary.name, "demon", "the new spelling wins");
        assert_eq!(list_in(&dir).len(), 1, "one file, not two");
        assert_eq!(load_in(&dir, "DEMON").expect("case-insensitive").slots.len(), 1);
        assert_eq!(
            fs::read_dir(&dir).expect("dir").flatten().count(),
            1,
            "no leftover temp or duplicate file"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Anything a user may type ends up in one file inside the folder.
    #[test]
    fn awkward_names_stay_inside_the_folder() {
        let dir = temp_dir("names");
        let name = r"../../My / weird: name ?*#1";
        save_in(&dir, &sample(name)).expect("preset written");

        let entries: Vec<PathBuf> = fs::read_dir(&dir)
            .expect("dir")
            .flatten()
            .map(|entry| entry.path())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].parent(), Some(dir.as_path()));
        assert_eq!(
            load_in(&dir, name.trim()).expect("read back").name,
            name.trim()
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_preset_needs_a_name() {
        let dir = temp_dir("noname");
        let mut nameless = sample("   ");
        assert!(save_in(&dir, &nameless).is_err());
        nameless.name = "x".repeat(MAX_NAME_CHARS + 1);
        assert!(save_in(&dir, &nameless).is_err());
        assert!(load_in(&dir, "nothing").is_err());
        assert!(delete_in(&dir, "nothing").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_files_are_skipped() {
        let dir = temp_dir("garbage");
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join("broken.json"), b"{ not json").expect("write");
        fs::write(dir.join("notes.txt"), b"hello").expect("write");

        save_in(&dir, &sample("Good")).expect("preset written");
        let listed = list_in(&dir);
        assert_eq!(listed.len(), 1, "only the readable preset is listed");
        assert_eq!(listed[0].name, "Good");

        let _ = fs::remove_dir_all(&dir);
    }
}
