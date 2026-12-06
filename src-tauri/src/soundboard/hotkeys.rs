//! Global hotkeys for the sound panel.
//!
//! The panel is the only process that can play sounds, so the hotkeys live here -
//! and they are registered with `RegisterHotKey`, not with a `WH_KEYBOARD_LL`
//! hook: a keyboard hook is input interception (antivirus and anti-cheat notice it,
//! and a hung process can eat every keystroke), while a registered hotkey is a
//! documented feature the system delivers on its own.
//!
//! `RegisterHotKey` belongs to the thread that called it: `WM_HOTKEY` is posted to
//! that thread's message queue. So registration runs on a dedicated thread with its
//! own message loop, the caller talks to it through a channel plus
//! `PostThreadMessageW` (the only way to wake a thread parked in `GetMessage`), and
//! the sound ids come back through another channel. Nothing here knows about Tauri
//! or about the player - that makes it testable and keeps the audio path untouched.
//!
//! The bindings themselves are plain strings (`"Ctrl+Shift+1"`), parsed by [`parse`]
//! and printed by [`format`]: readable in `soundboard.json`, independent of the
//! keyboard layout (virtual key codes, not characters), and easy to unit test.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parking_lot::Mutex;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY, WM_QUIT,
};

/// Asked of the hotkey thread: "re-register everything from the shared slot".
const WM_APPLY: u32 = WM_APP + 1;
/// Asked of the hotkey thread: "unregister everything and exit".
const WM_STOP: u32 = WM_APP + 2;

/// A parsed combination: modifier bits plus a virtual key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    /// `MOD_*` bits, always including [`MOD_NOREPEAT`] so holding the key does not
    /// machine-gun the sound.
    pub mods: u32,
    pub vk: u32,
}

impl Hotkey {
    /// Canonical text: `Ctrl+Alt+Shift+Win+Key`, in that order.
    pub fn text(&self) -> String {
        format(self.mods_bits(), self.vk)
    }

    /// The four modifier bits without `MOD_NOREPEAT`.
    fn mods_bits(&self) -> u32 {
        self.mods & (MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_WIN.0)
    }
}

/// Modifier bits, in the order they are printed.
const MODIFIERS: [(u32, &str); 4] = [
    (MOD_CONTROL.0, "Ctrl"),
    (MOD_ALT.0, "Alt"),
    (MOD_SHIFT.0, "Shift"),
    (MOD_WIN.0, "Win"),
];

/// The virtual key for a name, plus whether it may be used **without** a modifier.
///
/// Bare letters and digits are refused on purpose: a globally registered `1` or
/// `Q` would be swallowed in every other application. Function keys and the numpad
/// are safe to take bare - nobody types with them.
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
///
/// The rules are deliberately narrow, and the error text is what the popup shows:
/// a bare letter or digit would be swallowed in every other application, `Escape`
/// belongs to the panel, and an unknown name is a typo rather than a key.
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
                mods |= MOD_CONTROL.0;
                continue;
            }
            "alt" => {
                mods |= MOD_ALT.0;
                continue;
            }
            "shift" => {
                mods |= MOD_SHIFT.0;
                continue;
            }
            "win" | "super" | "meta" => {
                mods |= MOD_WIN.0;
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
        return Err("Escape stops the panel, it cannot be a hotkey".to_string());
    }
    if mods == 0 && !bare_allowed {
        return Err(
            "add Ctrl, Alt or Shift - a bare key would stop working in every other app".to_string(),
        );
    }
    // `MOD_NOREPEAT`: holding the key down must not machine-gun the sound.
    Ok(Hotkey {
        mods: mods | MOD_NOREPEAT.0,
        vk,
    })
}

/// One "apply this set" request on its way to the hotkey thread.
struct Pending {
    bindings: Vec<(u32, Hotkey)>,
    /// The thread answers with one message per binding the system refused.
    reply: Sender<Vec<String>>,
}

/// Owns the hotkey thread. Dropping it unregisters everything and joins.
///
/// The process keeps the hotkeys while the window is hidden (closing the panel only
/// hides it), which is what a soundboard needs: the hotkey works from a game, from
/// Discord, from anywhere - no window focus involved.
pub struct Service {
    thread_id: u32,
    shared: Arc<Mutex<Option<Pending>>>,
    thread: Option<JoinHandle<()>>,
}

impl Service {
    /// Starts the message-loop thread; the returned receiver yields the sound id of
    /// every hotkey press, in order.
    pub fn start() -> Result<(Service, Receiver<u32>), String> {
        let shared: Arc<Mutex<Option<Pending>>> = Arc::new(Mutex::new(None));
        let (event_tx, event_rx) = mpsc::channel::<u32>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let thread_shared = Arc::clone(&shared);
        let thread = thread::spawn(move || run(thread_shared, event_tx, ready_tx));
        let thread_id = ready_rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "the hotkey thread did not start".to_string())??;
        Ok((
            Service {
                thread_id,
                shared,
                thread: Some(thread),
            },
            event_rx,
        ))
    }

    /// Re-registers everything and reports what the system refused (a combination
    /// another program already owns, or one Windows reserves).
    pub fn apply(&self, bindings: Vec<(u32, Hotkey)>) -> Vec<String> {
        let (reply, answer) = mpsc::channel();
        let pending = Pending { bindings, reply };
        if let Some(previous) = self.shared.lock().replace(pending) {
            // Two applies in a row: answer the first instead of dropping it.
            let _ = previous
                .reply
                .send(vec!["superseded by a newer change".to_string()]);
        }
        if unsafe { PostThreadMessageW(self.thread_id, WM_APPLY, WPARAM(0), LPARAM(0)) }.is_err() {
            return vec!["the hotkey thread is gone".to_string()];
        }
        answer
            .recv_timeout(Duration::from_millis(500))
            .unwrap_or_else(|_| vec!["the hotkey thread did not answer".to_string()])
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.thread_id, WM_STOP, WPARAM(0), LPARAM(0)) }.ok();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(
    shared: Arc<Mutex<Option<Pending>>>,
    events: Sender<u32>,
    ready: Sender<Result<u32, String>>,
) {
    // A thread has no message queue until one is looked at, and
    // `PostThreadMessageW` needs it to exist before the first `apply`.
    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }
    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = ready.send(Ok(thread_id));

    let mut registered: HashMap<i32, Hotkey> = HashMap::new();
    loop {
        let received = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        // 0 is WM_QUIT and -1 is an error: both end the loop.
        if !received.as_bool() || msg.message == WM_QUIT {
            break;
        }
        match msg.message {
            WM_HOTKEY => {
                // `wParam` carries the id the binding was registered with.
                let _ = events.send(msg.wParam.0 as u32);
            }
            WM_APPLY => {
                if let Some(pending) = shared.lock().take() {
                    let errors = register_all(&mut registered, &pending.bindings);
                    let _ = pending.reply.send(errors);
                }
            }
            WM_STOP => break,
            _ => {}
        }
    }
    unregister_all(&mut registered);
}

fn register_all(registered: &mut HashMap<i32, Hotkey>, bindings: &[(u32, Hotkey)]) -> Vec<String> {
    unregister_all(registered);
    let mut errors = Vec::new();
    for (id, hotkey) in bindings {
        let done =
            unsafe { RegisterHotKey(None, *id as i32, HOT_KEY_MODIFIERS(hotkey.mods), hotkey.vk) };
        match done {
            Ok(()) => {
                registered.insert(*id as i32, *hotkey);
            }
            Err(err) => errors.push(format!("{} is unavailable ({err})", hotkey.text())),
        }
    }
    errors
}

fn unregister_all(registered: &mut HashMap<i32, Hotkey>) {
    for id in registered.keys() {
        unsafe { UnregisterHotKey(None, *id) }.ok();
    }
    registered.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modifiers_in_any_order_and_case() {
        let hotkey = parse("shift+CTRL+1").expect("parse");
        assert_eq!(hotkey.vk, 0x31, "digit 1");
        assert_eq!(hotkey.text(), "Ctrl+Shift+1");
        assert!(hotkey.mods & MOD_NOREPEAT.0 != 0, "no auto-repeat");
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
    fn format_and_parse_round_trip() {
        for text in ["Ctrl+Alt+Shift+Win+F24", "Ctrl+;", "Shift+Left", "Alt+NumpadAdd"] {
            let hotkey = parse(text).unwrap_or_else(|err| panic!("{text}: {err}"));
            assert_eq!(hotkey.text(), text);
        }
    }

    /// The whole Win32 path without a window: register a combination on the service
    /// thread, then prove a second registration of the same one is refused - that is
    /// exactly the "Discord already owns this key" case the popup reports.
    /// The combination is obscure on purpose so a running app rarely holds it.
    #[test]
    fn a_taken_combination_is_reported() {
        let (first, _events) = Service::start().expect("start");
        let combo = parse("Ctrl+Alt+Shift+F24").expect("parse");
        assert_eq!(
            first.apply(vec![(1, combo)]),
            Vec::<String>::new(),
            "the first registration succeeds"
        );

        let (second, _) = Service::start().expect("start");
        let errors = second.apply(vec![(2, combo)]);
        assert_eq!(errors.len(), 1, "the second registration is refused");
        assert!(errors[0].contains("Ctrl+Alt+Shift+F24"), "{errors:?}");

        drop(second);
        // The first service still owns it: unregistering the second must not have
        // stolen the binding.
        assert_eq!(first.apply(vec![(1, combo)]), Vec::<String>::new());
    }
}
