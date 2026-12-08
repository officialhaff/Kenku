//! The sound library: a list of files the user picked, with display data.
//!
//! Nothing is scanned into the library automatically (that is how a soundboard
//! like Soundpad behaves): the user adds individual files, or points the panel at a
//! folder and takes everything in it. Either way the result is a plain list of
//! paths that lives in `soundboard.json`, survives a restart, and is exactly the
//! list hotkeys will be bound to later.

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
    /// Combination bound to this sound (`"Ctrl+Shift+1"`), shown on the tile.
    pub hotkey: Option<String>,
}

/// Display data for one file. The caller decides the id, because the id is the
/// position in *its* list.
pub fn entry(id: u32, path: &Path, hotkey: Option<String>) -> SoundEntry {
    let name = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    let folder = path
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    SoundEntry {
        id,
        name,
        path: path.to_string_lossy().into_owned(),
        folder,
        hotkey,
    }
}

/// True when `path` looks like a sound we are willing to hand to the decoder.
pub fn is_audio(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| {
            AUDIO_EXTENSIONS
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
        .unwrap_or(false)
}

/// True when `path` lives on a local disk.
///
/// A UNC path (`\\server\share\a.mp3`) makes Windows authenticate against that
/// server the moment the file is touched - the NTLM hash goes on the wire - and
/// playing a sound is exactly such a touch (`SECURITY-AUDIT.md`, S-5). Mapped
/// drives (`Z:\...`) stay allowed: they are ordinary disk paths.
pub fn is_local(path: &Path) -> bool {
    match path.components().next() {
        Some(std::path::Component::Prefix(prefix)) => {
            matches!(prefix.kind(), std::path::Prefix::Disk(_))
        }
        // A relative path carries no prefix; it is resolved against the current
        // directory, which is local enough for the callers here.
        _ => true,
    }
}

/// Every sound under `root`, sorted by folder and name.
///
/// Errors are per entry, never fatal: a folder the user cannot read (system
/// folders, a disconnected network drive) is skipped, and the rest still works.
pub fn scan(root: &Path) -> Result<Vec<PathBuf>, String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    if !is_local(root) {
        return Err(format!(
            "{}: network folders are not supported - copy the sounds to a local disk",
            root.display()
        ));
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
            if !meta.is_file() || !is_audio(&path) {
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

    Ok(found.into_iter().map(|(_, _, path)| path).collect())
}

/// Appends the paths that are not in the list yet.
///
/// Windows paths are case-insensitive, so the comparison is too - otherwise
/// `C:\Sounds\a.mp3` and `c:\sounds\A.MP3` would both be added and the same file
/// would show up twice. Returns how many were added.
pub fn merge(existing: &mut Vec<String>, incoming: impl IntoIterator<Item = String>) -> usize {
    let mut known: Vec<String> = existing.iter().map(|path| path.to_lowercase()).collect();
    let mut added = 0;
    for path in incoming {
        let key = path.to_lowercase();
        if known.iter().any(|known_path| *known_path == key) {
            continue;
        }
        known.push(key);
        existing.push(path);
        added += 1;
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_match_is_case_insensitive() {
        assert!(is_audio(Path::new("C:\\sounds\\Meme.MP3")));
        assert!(is_audio(Path::new("C:\\sounds\\meme.wav")));
        assert!(!is_audio(Path::new("C:\\sounds\\notes.txt")));
        assert!(!is_audio(Path::new("C:\\sounds\\no-extension")));
    }

    #[test]
    fn entry_shows_the_file_and_its_folder() {
        let entry = entry(4, Path::new(r"C:\sounds\memes\airhorn.mp3"), None);
        assert_eq!(entry.id, 4);
        assert_eq!(entry.name, "airhorn");
        assert_eq!(entry.folder, "memes");
        assert_eq!(entry.path, r"C:\sounds\memes\airhorn.mp3");
        assert_eq!(entry.hotkey, None);
    }

    #[test]
    fn merge_skips_duplicates_regardless_of_case() {
        let mut list = vec![r"C:\Sounds\Airhorn.mp3".to_string()];
        let added = merge(
            &mut list,
            vec![
                // The same file spelled differently: it must not be added again.
                r"c:\sounds\AIRHORN.MP3".to_string(),
                r"C:\Sounds\Bruh.wav".to_string(),
            ],
        );
        assert_eq!(added, 1);
        assert_eq!(list.len(), 2);
        assert_eq!(list[1], r"C:\Sounds\Bruh.wav");
    }

    /// Scans a temporary folder: nested sounds are found, `.txt` is not, and the
    /// result is sorted by folder first.
    #[test]
    fn scan_finds_nested_sounds() {
        let root = std::env::temp_dir().join(format!("kenku-scan-{}", std::process::id()));
        let nested = root.join("memes");
        std::fs::create_dir_all(&nested).expect("create temp dirs");
        std::fs::write(root.join("b.wav"), b"x").expect("write file");
        std::fs::write(nested.join("a.mp3"), b"x").expect("write file");
        std::fs::write(nested.join("notes.txt"), b"x").expect("write file");

        let paths = scan(&root).expect("scan");

        std::fs::remove_dir_all(&root).ok();

        assert_eq!(paths.len(), 2, "the .txt file is not a sound");
        assert!(paths[0].ends_with("b.wav"));
        assert!(paths[1].ends_with("a.mp3"));
    }
}
