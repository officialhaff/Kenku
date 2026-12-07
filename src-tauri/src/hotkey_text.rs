//! Hotkeys as text: parsing `"Ctrl+Shift+1"` and printing it back.
//!
//! Kept apart from `soundboard/hotkeys.rs` (which registers the combinations with
//! Win32) because *every* window needs the text rules: the settings popup validates
//! a binding before it is stored, and the sound panel registers it. Pure string and
//! number logic, no `windows` crate, so it is testable anywhere and both processes
//! can share one definition of what a legal combination is.
//!
//! The rules are deliberately narrow, and the error text is what the UI shows:
//! a bare letter or digit would be swallowed in every other application, `Escape`
//! belongs to the panel, and an unknown name is a typo rather than a key.

/// Modifier bits (`MOD_ALT` and friends). `MOD_NOREPEAT` is always set, so holding
/// a key down does not machine-gun the sound.
const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// Combinations the app needs for itself. `RegisterHotKey` would accept them, but
/// the window's own title bar relies on them: `Win+Z` opens the Windows 11 Snap
/// Layouts flyout (`src-tauri/src/titlebar.rs`), so a sound bound to it would steal
/// the shortcut - the flyout would play the sound instead of offering the layouts.
const RESERVED: [(u32, u32); 1] = [(MOD_WIN, 0x5A)];

/// A parsed combination: modifier bits plus a virtual key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    /// `MOD_*` bits, always including [`MOD_NOREPEAT`].
    pub mods: u32,
    pub vk: u32,
}

impl Hotkey {
    /// Canonical text: `Ctrl+Alt+Shift+Win+Key`, in that order.
    pub fn text(&self) -> String {
        format(self.mods_bits(), self.vk)
    }

    /// The four modifier bits without `MOD_NOREPEAT`.
    pub fn mods_bits(&self) -> u32 {
        self.mods & (MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN)
    }
}

/// Modifier bits, in the order they are printed.
const MODIFIERS: [(u32, &str); 4] = [
    (MOD_CONTROL, "Ctrl"),
    (MOD_ALT, "Alt"),
    (MOD_SHIFT, "Shift"),
    (MOD_WIN, "Win"),
];

/// The virtual key for a name, plus whether it may be used **without** a modifier.
///
/// Bare letters and digits are refused on purpose: a globally registered `1` or `Q`
/// would be swallowed in every other application. Function keys and the numpad are
/// safe to take bare - nobody types with them.
fn key_of(name: &str) -> Option<(u32, bool)> {
    let lower = name.to_ascii_lowercase();

    if lower.len() == 1 {
        let ch = lower.chars().next()?;
        if ch.is_ascii_alphabetic() {
            // VK codes for A-Z are their uppercase ASCII values.
            return Some((ch.to_ascii_uppercase() as u32, false));
        }
        if ch.is_ascii_digit() {
            return Some((ch as u32, false));
        }
    }

    if let Some(rest) = lower.strip_prefix('f') {
        if let Ok(number) = rest.parse::<u32>() {
            if (1..=24).contains(&number) {
                return Some((0x70 + number - 1, true));
            }
        }
    }

    if let Some(rest) = lower.strip_prefix("numpad") {
        if let Ok(number) = rest.parse::<u32>() {
            if number <= 9 {
                return Some((0x60 + number, true));
            }
        }
        return match rest {
            "add" => Some((0x6B, true)),
            "sub" | "subtract" => Some((0x6D, true)),
            "mul" | "multiply" => Some((0x6A, true)),
            "div" | "divide" => Some((0x6F, true)),
            "decimal" | "." => Some((0x6E, true)),
            _ => None,
        };
    }

    let named = match lower.as_str() {
        "space" => (0x20, false),
        "enter" | "return" => (0x0D, false),
        "tab" => (0x09, false),
        "backspace" => (0x08, false),
        "insert" => (0x2D, false),
        "delete" | "del" => (0x2E, false),
        "home" => (0x24, false),
        "end" => (0x23, false),
        "pageup" | "pgup" => (0x21, false),
        "pagedown" | "pgdn" => (0x22, false),
        "left" => (0x25, false),
        "up" => (0x26, false),
        "right" => (0x27, false),
        "down" => (0x28, false),
        ";" => (0xBA, false),
        "=" => (0xBB, false),
        "," => (0xBC, false),
        "-" => (0xBD, false),
        "." => (0xBE, false),
        "/" => (0xBF, false),
        "`" => (0xC0, false),
        "[" => (0xDB, false),
        "\\" => (0xDC, false),
        "]" => (0xDD, false),
        "'" => (0xDE, false),
        _ => return None,
    };
    Some(named)
}

/// The printable name of a virtual key code.
fn key_name(vk: u32) -> Option<String> {
    match vk {
        0x41..=0x5A => Some(char::from(vk as u8).to_string()),
        0x30..=0x39 => Some(char::from(vk as u8).to_string()),
        0x70..=0x87 => Some(format!("F{}", vk - 0x70 + 1)),
        0x60..=0x69 => Some(format!("Numpad{}", vk - 0x60)),
        0x6B => Some("NumpadAdd".to_string()),
        0x6D => Some("NumpadSub".to_string()),
        0x6A => Some("NumpadMul".to_string()),
        0x6F => Some("NumpadDiv".to_string()),
        0x6E => Some("NumpadDecimal".to_string()),
        0x20 => Some("Space".to_string()),
        0x0D => Some("Enter".to_string()),
        0x09 => Some("Tab".to_string()),
        0x08 => Some("Backspace".to_string()),
        0x2D => Some("Insert".to_string()),
        0x2E => Some("Delete".to_string()),
        0x24 => Some("Home".to_string()),
        0x23 => Some("End".to_string()),
        0x21 => Some("PageUp".to_string()),
        0x22 => Some("PageDown".to_string()),
        0x25 => Some("Left".to_string()),
        0x26 => Some("Up".to_string()),
        0x27 => Some("Right".to_string()),
        0x28 => Some("Down".to_string()),
        0xBA => Some(";".to_string()),
        0xBB => Some("=".to_string()),
        0xBC => Some(",".to_string()),
        0xBD => Some("-".to_string()),
        0xBE => Some(".".to_string()),
        0xBF => Some("/".to_string()),
        0xC0 => Some("`".to_string()),
        0xDB => Some("[".to_string()),
        0xDC => Some("\\".to_string()),
        0xDD => Some("]".to_string()),
        0xDE => Some("'".to_string()),
        _ => None,
    }
}

/// Canonical text for a combination - also what is stored on disk, so two spellings
/// of the same hotkey cannot end up bound twice.
pub fn format(mods: u32, vk: u32) -> String {
    let mut text = String::new();
    for (bit, name) in MODIFIERS {
        if mods & bit != 0 {
            text.push_str(name);
            text.push('+');
        }
    }
    text.push_str(&key_name(vk).unwrap_or_else(|| format!("0x{vk:X}")));
    text
}

/// Parses `"Ctrl+Shift+1"` (any case, any modifier order) into a registration.
pub fn parse(text: &str) -> Result<Hotkey, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("empty combination".to_string());
    }

    let mut mods = 0u32;
    let mut key: Option<(u32, bool)> = None;
    for part in text.split('+') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => {
                mods |= MOD_CONTROL;
                continue;
            }
            "alt" => {
                mods |= MOD_ALT;
                continue;
            }
            "shift" => {
                mods |= MOD_SHIFT;
                continue;
            }
            "win" | "super" | "meta" => {
                mods |= MOD_WIN;
                continue;
            }
            _ => {}
        }
        if key.is_some() {
            return Err(format!("more than one key in \"{text}\""));
        }
        key = Some(key_of(part).ok_or_else(|| format!("unknown key \"{part}\""))?);
    }

    let Some((vk, bare_allowed)) = key else {
        return Err("no key in the combination".to_string());
    };
    if vk == 0x1B {
        return Err("Escape stops playback, it cannot be a hotkey".to_string());
    }
    let mods_bits = mods & (MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_WIN);
    if RESERVED.contains(&(mods_bits, vk)) {
        return Err(
            "Win+Z opens the Snap Layouts flyout on Windows 11, it cannot be a hotkey".to_string(),
        );
    }
    if mods == 0 && !bare_allowed {
        return Err(
            "add Ctrl, Alt or Shift - a bare key would stop working in every other app".to_string(),
        );
    }
    Ok(Hotkey {
        mods: mods | MOD_NOREPEAT,
        vk,
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_in_any_order_and_case() {
        let hotkey = parse("shift+CTRL+1").expect("parse");
        assert_eq!(hotkey.vk, 0x31, "digit 1");
        assert_eq!(hotkey.text(), "Ctrl+Shift+1");
        assert!(hotkey.mods & MOD_NOREPEAT != 0, "no auto-repeat");
    }

    #[test]
    fn function_keys_and_numpad_work_without_modifiers() {
        assert_eq!(parse("F9").expect("parse").text(), "F9");
        assert_eq!(parse("numpad5").expect("parse").text(), "Numpad5");
    }

    #[test]
    fn bare_letters_and_digits_are_refused() {
        let err = parse("1").expect_err("a bare digit must be refused");
        assert!(err.contains("Ctrl"), "{err}");
        assert!(parse("q").is_err());
    }

    #[test]
    fn escape_and_typos_are_refused() {
        assert!(parse("Ctrl+Escape").is_err());
        assert!(parse("Ctrl+Banana").unwrap_err().contains("Banana"));
        assert!(parse("Ctrl+").is_err());
        assert!(parse("Ctrl+A+B").is_err());
    }

    #[test]
    fn win_z_is_reserved_for_the_title_bar() {
        let err = parse("Win+Z").expect_err("Win+Z belongs to the Snap Layouts flyout");
        assert!(err.contains("Snap"), "{err}");
        // Only that exact combination: other modifiers on Z are still free.
        assert!(parse("Ctrl+Win+Z").is_ok());
        assert!(parse("Win+Shift+Z").is_ok());
        assert!(parse("Win+A").is_ok());
    }

    #[test]
    fn format_and_parse_round_trip() {
        for text in [
            "Ctrl+Alt+Shift+Win+F24",
            "Ctrl+;",
            "Shift+Left",
            "Alt+NumpadAdd",
        ] {
            let hotkey = parse(text).unwrap_or_else(|err| panic!("{text}: {err}"));
            assert_eq!(hotkey.text(), text);
        }
    }
}

