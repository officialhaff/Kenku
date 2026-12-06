//! The scanned sound library: a flat, sorted list of files with stable ids.
//!
//! Scanning is deliberately dumb - it lists files with a known audio extension
//! and lets the decoder decide whether a file is really playable. Decoding during
//! the scan would make a 5 000-file folder take minutes; the panel decodes a sound
//! the first time it is triggered instead (`Soundboard::play`).

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Extensions handed to the decoder. `symphonia` probes the real format, so a
/// `.wav` that is really an mp3 still plays; this list only keeps the walk from
/// picking up videos, cover art and `.txt` notes.
const AUDIO_EXTENSIONS: [&str; 10] = [
    "mp3", "wav", "flac", "ogg", "oga", "m4a", "mp4", "aac", "aif", "aiff",
];

/// Deep enough for any sane library, shallow enough that a junction loop (which
/// is skipped anyway) could never run away.
const MAX_DEPTH: usize = 12;

#[derive(Debug, Clone, Serialize)]
pub struct SoundEntry {
    /// Index into the current library - what the UI passes back to `play`.
    pub id: u32,
    /// File name without the extension: what the tile shows.
    pub name: String,
    pub path: String,
    /// Folder relative to the scanned root, so the UI can group or filter.
    pub folder: String,
}

/// Walks `root` and returns everything that looks like a sound, sorted by folder
/// and name.
///
/// Errors are per entry, never fatal: a folder the user cannot read (system
/// folders, a disconnected network drive) is skipped, and the rest still works.
pub fn scan(root: &Path) -> Result<Vec<SoundEntry>, String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }

    let mut found: Vec<(String, String, PathBuf)> = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // `symlink_metadata` does not follow the link, so a junction to
            // AppData cannot make the walk loop forever.
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push((path, depth + 1));
                continue;
            }
            if !meta.is_file() || !has_audio_extension(&path) {
                continue;
            }
            let Some(stem) = path.file_stem().map(|stem| stem.to_string_lossy().into_owned())
            else {
                continue;
            };
            let folder = path
                .parent()
                .and_then(|parent| parent.strip_prefix(root).ok())
                .map(|parent| parent.to_string_lossy().into_owned())
                .unwrap_or_default();
            found.push((folder, stem, path));
        }
    }

    // Case-insensitive and locale-independent, with the path as a tie-breaker so
    // the order never depends on the file system.
    found.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
            .then_with(|| a.2.cmp(&b.2))
    });

    Ok(found
        .into_iter()
        .enumerate()
        .map(|(index, (folder, name, path))| SoundEntry {
            id: index as u32,
            name,
            path: path.to_string_lossy().into_owned(),
            folder,
        })
        .collect())
}

fn has_audio_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_match_is_case_insensitive() {
        assert!(has_audio_extension(Path::new("C:\\sounds\\Meme.MP3")));
        assert!(has_audio_extension(Path::new("C:\\sounds\\meme.wav")));
        assert!(!has_audio_extension(Path::new("C:\\sounds\\notes.txt")));
        assert!(!has_audio_extension(Path::new("C:\\sounds\\no-extension")));
    }

    /// Scans a temporary folder: nested sounds are found, ids are dense and the
    /// list is sorted by folder first.
    #[test]
    fn scan_finds_nested_sounds_and_numbers_them() {
        let root = std::env::temp_dir().join(format!("kenku-scan-{}", std::process::id()));
        let nested = root.join("memes");
        std::fs::create_dir_all(&nested).expect("create temp dirs");
        std::fs::write(root.join("b.wav"), b"x").expect("write file");
        std::fs::write(nested.join("a.mp3"), b"x").expect("write file");
        std::fs::write(nested.join("notes.txt"), b"x").expect("write file");

        let entries = scan(&root).expect("scan");

        std::fs::remove_dir_all(&root).ok();

        assert_eq!(entries.len(), 2, "the .txt file is not a sound");
        assert_eq!(entries[0].name, "b");
        assert_eq!(entries[1].name, "a");
        assert_eq!(entries[1].folder, "memes");
        assert_eq!(
            entries.iter().map(|entry| entry.id).collect::<Vec<_>>(),
            vec![0, 1]
        );
    }
}
