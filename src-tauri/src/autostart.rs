//! Starting Kenku together with Windows.
//!
//! Windows has one blessed place for "run this when the user signs in": the
//! per-user Run key, `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. A value
//! there is the whole feature - Explorer starts every entry when the session
//! begins, and Task Manager's Startup tab lists (and can disable) the same value.
//!
//! The registry is the source of truth, not `settings.json`: the entry can be
//! flipped from Task Manager or another tool, and the tray's tick and the settings
//! switch both have to agree with what Windows will actually do. Both read this
//! module, so they can never disagree with each other.
//!
//! `kenku.exe` is what gets registered, never the panel: starting the main program
//! already brings the panel up and leaves the DSP window in the tray - exactly what
//! a normal start does, so no special "startup" mode is needed.

use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};

/// The per-user Run key Explorer reads at sign-in.
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Value name inside that key. Windows shows it in the Startup tab.
const VALUE_NAME: &str = "Kenku";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The program to start: the main `kenku.exe`.
///
/// From the DSP process the current executable already is it. From the panel
/// process (`kenku-soundboard.exe`) the main program is the sibling that `ipc`
/// finds next to it, so enabling autostart from the panel's settings starts the
/// whole product rather than just the panel.
fn main_exe() -> Option<PathBuf> {
    let current = std::env::current_exe().ok()?;
    let is_main = current
        .file_name()
        .map(|name| name.to_string_lossy().eq_ignore_ascii_case("kenku.exe"))
        .unwrap_or(false);
    if is_main {
        return Some(current);
    }
    crate::ipc::sibling_binary("kenku.exe")
}

/// The Run value's text: the quoted path of `kenku.exe` (quoted so a folder with
/// spaces in its name still parses as one program).
fn command_line() -> Result<String, String> {
    let exe = main_exe().ok_or_else(|| "kenku.exe was not found next to this program".to_string())?;
    Ok(format!("\"{}\"", exe.display()))
}

/// True when `exe` sits in a folder that any process of this user can write to.
///
/// The startup entry is a "run this at every logon" instruction, so pointing it at
/// something like `Downloads` or `Desktop` turns every process able to write there
/// into a logon-time code execution (`SECURITY-AUDIT.md`, S-18). The entry still
/// works - the user asked for it - but the UI is told to warn.
fn is_user_writable(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else {
        return false;
    };
    let dir = dir.to_string_lossy().to_ascii_lowercase();
    let mut risky: Vec<String> = vec![std::env::temp_dir().to_string_lossy().to_ascii_lowercase()];
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let home = PathBuf::from(home).to_string_lossy().to_ascii_lowercase();
        for name in [
            "\\downloads",
            "\\desktop",
            "\\documents",
            "\\appdata\\local\\temp",
            "\\appdata\\roaming",
        ] {
            risky.push(format!("{home}{name}"));
        }
    }
    risky
        .iter()
        .any(|root| dir == *root || dir.starts_with(&format!("{root}\\")))
}

/// `Some("user-writable")` when the folder the app would start from is one that
/// other programs of this user can write to. The UI turns the code into a
/// sentence in the current language.
pub fn risk() -> Option<&'static str> {
    let exe = main_exe()?;
    is_user_writable(&exe).then_some("user-writable")
}

/// True when the Run entry exists and points at this installation.
///
/// Checking the path as well as the presence means a stale entry left behind by a
/// moved or reinstalled program reads as "off", so the switch offers to fix it.
pub fn is_enabled() -> bool {
    let Ok(expected) = command_line() else {
        return false;
    };
    matches!(read_value(), Some(value) if value.eq_ignore_ascii_case(&expected))
}

/// Adds or removes the Run entry. The caller decides what to do with the error;
/// the tray and the popup both surface it and then re-read the real state.
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    if enabled {
        write_value(&command_line()?)
    } else {
        delete_value()
    }
}

/// Reads the value back as text, `None` when it is absent or unreadable.
fn read_value() -> Option<String> {
    unsafe {
        let subkey = wide(RUN_KEY);
        let mut key = HKEY::default();
        check(RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        ))
        .ok()?;

        let name = wide(VALUE_NAME);
        // A NULL data pointer with a size pointer asks Windows for the length.
        let mut size = 0u32;
        let status =
            RegQueryValueExW(key, PCWSTR(name.as_ptr()), None, None, None, Some(&mut size));
        if status != ERROR_SUCCESS || size == 0 {
            let _ = RegCloseKey(key);
            return None;
        }

        let mut buffer = vec![0u8; size as usize];
        let mut read = size;
        let status = RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            None,
            Some(buffer.as_mut_ptr()),
            Some(&mut read),
        );
        let _ = RegCloseKey(key);
        if status != ERROR_SUCCESS {
            return None;
        }

        buffer.truncate(read as usize);
        Some(decode_reg_sz(&buffer))
    }
}

/// Decodes a `REG_SZ` payload: UTF-16LE with a single terminating NUL unit.
///
/// The NUL is dropped as a *unit* (`u16`), never as raw zero *bytes*: an ASCII
/// character is `xx 00`, so trimming trailing zero bytes would eat the high byte
/// of the last character and the string would silently lose it - which is exactly
/// why the startup entry read back one character short and the toggle never stuck.
fn decode_reg_sz(bytes: &[u8]) -> String {
    let mut units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    if units.last() == Some(&0) {
        units.pop();
    }
    String::from_utf16_lossy(&units)
}

/// Writes (or overwrites) the Run value.
fn write_value(command: &str) -> Result<(), String> {
    unsafe {
        let subkey = wide(RUN_KEY);
        let mut key = HKEY::default();
        check(RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_WRITE,
            &mut key,
        ))?;

        let name = wide(VALUE_NAME);
        let data: Vec<u16> = command.encode_utf16().chain(std::iter::once(0)).collect();
        // REG_SZ is the UTF-16 bytes, terminating NUL included.
        let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
        let status = RegSetValueExW(key, PCWSTR(name.as_ptr()), None, REG_SZ, Some(bytes));
        let _ = RegCloseKey(key);
        check(status)
    }
}

/// Removes the Run value. A value that was already gone is the wanted state.
fn delete_value() -> Result<(), String> {
    unsafe {
        let subkey = wide(RUN_KEY);
        let mut key = HKEY::default();
        check(RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_WRITE,
            &mut key,
        ))?;

        let name = wide(VALUE_NAME);
        let status = RegDeleteValueW(key, PCWSTR(name.as_ptr()));
        let _ = RegCloseKey(key);
        if status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            check(status)
        }
    }
}

/// Turns a raw Win32 status into `Result`; the code stays in the message because
/// a refused write (a locked-down registry, say) is otherwise indistinguishable
/// from a bug.
fn check(status: WIN32_ERROR) -> Result<(), String> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("Windows refused the startup entry (error {status})"))
    }
}

#[cfg(test)]
mod tests {
    use super::decode_reg_sz;

    /// A `REG_SZ` payload exactly as Windows stores it: UTF-16LE plus one NUL.
    fn encode(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    #[test]
    fn reg_sz_keeps_the_last_character() {
        // ASCII is `xx 00` per unit; the closing quote is what the old "trim
        // trailing zero bytes" loop used to eat.
        let text = "\"C:\\Program Files\\Kenku\\kenku.exe\"";
        assert_eq!(decode_reg_sz(&encode(text)), text);
    }

    #[test]
    fn reg_sz_without_a_terminator_still_decodes() {
        let bytes: Vec<u8> = "Kenku".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_reg_sz(&bytes), "Kenku");
    }
}
