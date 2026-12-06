//! Global hotkeys for the sound panel.
//!
//! The panel is the only process that can play sounds, so the hotkeys are
//! registered here - with `RegisterHotKey`, not with a `WH_KEYBOARD_LL` hook: a
//! keyboard hook is input interception (antivirus and anti-cheat notice it, and a
//! hung process can eat every keystroke), while a registered hotkey is a documented
//! feature the system delivers on its own.
//!
//! `RegisterHotKey` belongs to the thread that called it: `WM_HOTKEY` is posted to
//! that thread's message queue. So registration runs on a dedicated thread with its
//! own message loop, the caller talks to it through a channel plus
//! `PostThreadMessageW` (the only way to wake a thread parked in `GetMessage`), and
//! the ids come back through another channel. Nothing here knows about Tauri or about
//! the player - that makes it testable and keeps the audio path untouched.
//!
//! The text side of a combination (`"Ctrl+Shift+1"` -> [`Hotkey`]) lives in
//! `hotkey_text.rs`, because the settings popup validates bindings in both windows.

use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use parking_lot::Mutex;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY, WM_QUIT,
};

pub use crate::hotkey_text::{parse, Hotkey};

/// Asked of the hotkey thread: "re-register everything from the shared slot".
const WM_APPLY: u32 = WM_APP + 1;
/// Asked of the hotkey thread: "unregister everything and exit".
const WM_STOP: u32 = WM_APP + 2;

/// Ids at or above this are *actions*, not sounds: one registration table carries
/// both, so "sound #3" and "toggle the transport" cannot collide.
pub const ACTION_BASE: u32 = 1_000_000;

/// Action bindings the settings popup offers. These strings are what
/// `settings.json` stores, so they must stay stable.
pub const ACTION_TOGGLE_TRACK: &str = "toggle_track";

/// Registration id for an action name, or `None` for an unknown one (a settings
/// file written by a newer version, or a typo).
pub fn action_id(action: &str) -> Option<u32> {
    match action {
        ACTION_TOGGLE_TRACK => Some(ACTION_BASE),
        _ => None,
    }
}

/// The action a registration id stands for (`None` for sound ids).
pub fn action_name(id: u32) -> Option<&'static str> {
    match id {
        ACTION_BASE => Some(ACTION_TOGGLE_TRACK),
        _ => None,
    }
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

    #[test]
    fn action_ids_sit_above_the_sound_range() {
        assert_eq!(action_id(ACTION_TOGGLE_TRACK), Some(ACTION_BASE));
        assert_eq!(action_name(ACTION_BASE), Some(ACTION_TOGGLE_TRACK));
        assert_eq!(action_id("nope"), None);
        assert_eq!(action_name(0), None, "sound ids are not actions");
    }
}
