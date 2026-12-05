//! Minimal PE (Windows `.dll`) export reader.
//!
//! The plugin scanner used to call `LoadLibrary` on every DLL only to look for
//! the VST2 entry point. That runs foreign `DllMain` code inside our process:
//! slow (hundreds of milliseconds per plugin, and every dependency gets loaded
//! too) and occasionally catastrophic - some plugin shells show dialogs or hang
//! when loaded outside a DAW.
//!
//! Reading the export table directly cannot execute anything. Only the parts of
//! the PE format that matter are parsed, offsets are bounds checked, and the
//! lookup stops as soon as the wanted name is found, so a folder of plugins is
//! scanned in milliseconds.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Names a VST2 plugin may export as its entry point.
const ENTRY_POINTS: [&str; 2] = ["VSTPluginMain", "main"];
const MAX_EXPORTS: u32 = 16_384;
const MAX_NAME_LEN: usize = 64;
/// Guard against absurd export tables (also bounds the bulk read below).
const MAX_POINTERS_READ: usize = 256 * 1024;

/// True when `path` is a PE image that exports a VST2 entry point.
pub fn exports_vst2_entry_point(path: &Path) -> bool {
    // Anything unexpected (not a DLL, truncated file, permissions) is "not a
    // plugin" rather than an error the UI has to deal with.
    find_export(path, &ENTRY_POINTS).is_some()
}

/// Looks for one of `wanted` in the export name table and returns the match.
fn find_export(path: &Path, wanted: &[&str]) -> Option<String> {
    let mut file = File::open(path).ok()?;

    // --- DOS header ------------------------------------------------------
    let mut dos = [0u8; 0x40];
    file.read_exact(&mut dos).ok()?;
    if &dos[0..2] != b"MZ" {
        return None;
    }
    let pe_offset = u32::from_le_bytes(dos[0x3C..0x40].try_into().ok()?) as u64;

    // --- PE signature + COFF header --------------------------------------
    let mut header = [0u8; 24];
    read_at(&mut file, pe_offset, &mut header)?;
    if &header[0..4] != b"PE\0\0" {
        return None;
    }
    let section_count = u16::from_le_bytes(header[6..8].try_into().ok()?) as u64;
    let optional_size = u16::from_le_bytes(header[20..22].try_into().ok()?) as u64;
    let optional_offset = pe_offset + 24;

    // --- Optional header: which flavour, and where are the data dirs? -----
    let mut magic = [0u8; 2];
    read_at(&mut file, optional_offset, &mut magic)?;
    let directories_offset = match u16::from_le_bytes(magic) {
        0x10B => optional_offset + 96,  // PE32
        0x20B => optional_offset + 112, // PE32+
        _ => return None,
    };

    let mut export_dir = [0u8; 8];
    read_at(&mut file, directories_offset, &mut export_dir)?;
    let export_rva = u32::from_le_bytes(export_dir[0..4].try_into().ok()?);
    if export_rva == 0 {
        return None;
    }

    // --- Section table: RVA -> file offset -------------------------------
    //
    // The export directory and the strings it points at do not have to live in
    // the same section (protected/wrapped plugins are laid out like that), so
    // every lookup goes through the full table.
    let sections_offset = optional_offset + optional_size;
    let mut sections = Vec::with_capacity(section_count as usize);
    for index in 0..section_count {
        let mut section = [0u8; 40];
        read_at(&mut file, sections_offset + index * 40, &mut section)?;
        let virtual_size = u32::from_le_bytes(section[8..12].try_into().ok()?);
        let virtual_address = u32::from_le_bytes(section[12..16].try_into().ok()?);
        let raw_size = u32::from_le_bytes(section[16..20].try_into().ok()?);
        let raw_pointer = u32::from_le_bytes(section[20..24].try_into().ok()?);
        // Only bytes that exist in the file are addressable.
        let size = virtual_size.min(raw_size) as u64;
        if size > 0 {
            sections.push((virtual_address as u64, size, raw_pointer as u64));
        }
    }
    let to_offset = |rva: u64| -> Option<u64> {
        sections.iter().find_map(|&(address, size, raw)| {
            (address <= rva && rva < address + size).then(|| raw + (rva - address))
        })
    };

    // --- Export directory ------------------------------------------------
    let directory_offset = to_offset(export_rva as u64)?;
    let mut directory = [0u8; 40];
    read_at(&mut file, directory_offset, &mut directory)?;
    let name_count = u32::from_le_bytes(directory[24..28].try_into().ok()?).min(MAX_EXPORTS);
    let names_rva = u32::from_le_bytes(directory[32..36].try_into().ok()?) as u64;
    if name_count == 0 || names_rva == 0 {
        return None;
    }

    // --- Export name pointers, read in one go ----------------------------
    let names_offset = to_offset(names_rva)?;
    let pointer_bytes = (name_count as usize * 4).min(MAX_POINTERS_READ);
    let mut pointers = vec![0u8; pointer_bytes];
    read_at(&mut file, names_offset, &mut pointers)?;

    for chunk in pointers.chunks_exact(4) {
        let name_rva = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as u64;
        let Some(name_offset) = to_offset(name_rva) else {
            continue;
        };
        let mut buffer = [0u8; MAX_NAME_LEN];
        let Some(len) = read_some_at(&mut file, name_offset, &mut buffer) else {
            continue;
        };
        let end = buffer[..len]
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(len);
        if end == 0 {
            continue;
        }
        if let Ok(name) = std::str::from_utf8(&buffer[..end]) {
            if wanted.contains(&name) {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn read_at(file: &mut File, offset: u64, buffer: &mut [u8]) -> Option<()> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(buffer).ok()
}

/// Reads up to `buffer.len()` bytes (export names are short and the section may
/// end right after one).
fn read_some_at(file: &mut File, offset: u64, buffer: &mut [u8]) -> Option<usize> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(_) => break,
        }
    }
    (filled > 0).then_some(filled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_pe_files() {
        let path = std::env::temp_dir().join("kenku-not-a-dll.txt");
        std::fs::write(&path, b"hello, this is not a DLL at all").unwrap();
        assert!(!exports_vst2_entry_point(&path));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn rejects_missing_files() {
        assert!(!exports_vst2_entry_point(Path::new("Z:\\nope\\nope.dll")));
    }

    #[test]
    fn parses_a_real_windows_dll() {
        // `kernel32.dll` is a valid PE image without a VST entry point; the
        // point of the test is that the parser walks it without panicking.
        let path = Path::new("C:\\Windows\\System32\\kernel32.dll");
        if !path.exists() {
            eprintln!("skipping: no kernel32.dll");
            return;
        }
        assert!(!exports_vst2_entry_point(path));
    }

    #[test]
    fn finds_a_real_plugin_when_one_is_available() {
        let folder = std::env::var("KENKU_TEST_VST").unwrap_or_default();
        if folder.is_empty() || !Path::new(&folder).exists() {
            eprintln!("skipping: set KENKU_TEST_VST to a real VST2 dll");
            return;
        }
        assert!(exports_vst2_entry_point(Path::new(&folder)));
    }
}
