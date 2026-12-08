//! Manager for the out-of-process VST host (main-app side).
//!
//! Owns the shared-memory mapping (created here, opened by the host), spawns and
//! monitors the host process, and forwards control commands over stdin. Audio is
//! exchanged directly through the shared ring buffers.
//!
//! The host is treated as disposable: if it dies (a crashing plugin, a killed
//! process) the audio path keeps running in bypass mode and the manager can
//! respawn it and reload the plugin chain.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;

use parking_lot::Mutex;
use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
    JobObjectExtendedLimitInformation, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, SetEvent, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
};

use std::time::{Duration, Instant};

use crate::audio::pe;
use crate::audio::shared::{self, slot_no, HostCommand, HostEvent, Shared, SlotStateRef, MAX_SLOTS};

#[derive(Debug, Clone, Serialize)]
pub struct VstSlotInfo {
    pub name: Option<String>,
    /// True while the host is still instantiating the plugin.
    pub loading: bool,
    /// True while the plugin's editor window is open.
    pub editor_open: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct VstStatus {
    pub alive: bool,
    pub ready: bool,
    /// Last startup failure (for example: the helper binary was never built).
    pub error: Option<String>,
    pub slots: Vec<VstSlotInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VstPluginInfo {
    pub name: String,
    pub path: String,
}

/// Per-slot bookkeeping: the path is remembered so the chain can be restored if
/// the host process has to be restarted.
#[derive(Debug, Clone)]
struct SlotState {
    path: String,
    name: String,
    loading: bool,
    /// Monotonic id of the load/remove that produced this state. Events that
    /// carry an older id are stale and must not touch the slot.
    revision: u64,
}

/// Everything the UI needs to know about the plugin slots. One mutex for all of
/// it keeps the lock ordering trivial (the manager lock is always taken first).
struct SlotRegistry {
    slots: Vec<Option<SlotState>>,
    editors_open: Vec<bool>,
    /// Last error reported by the host process, surfaced in the UI.
    error: Option<String>,
}

impl SlotRegistry {
    fn new() -> Self {
        Self {
            slots: (0..MAX_SLOTS).map(|_| None).collect(),
            editors_open: vec![false; MAX_SLOTS],
            error: None,
        }
    }
}

/// Handles for the out-of-process VST stage, handed to the worker thread.
pub struct VstIo {
    shared: Arc<Shared>,
    alive: Arc<AtomicBool>,
    event: Arc<InputEvent>,
}

impl VstIo {
    #[inline]
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// True once the host process has opened the mapping and started its audio
    /// thread. Until then audio should bypass the plugin chain.
    pub fn is_ready(&self) -> bool {
        self.shared.is_host_ready()
    }

    /// Wakes the host process up: new input is available.
    #[inline]
    pub fn signal(&self) {
        self.event.signal();
    }

    pub fn free_input_frames(&self, channels: usize) -> usize {
        self.shared.input_free_frames(channels)
    }

    /// Frames waiting in front of the host (round-trip backlog).
    pub fn pending_input_frames(&self, channels: usize) -> usize {
        self.shared.input_pending_frames(channels)
    }

    /// Throws away everything buffered on both sides of the round trip. Called
    /// after a host restart so a new session never starts with stale audio.
    pub fn reset(&self) {
        self.shared.reset_rings();
    }

    pub fn pending_output_frames(&self, channels: usize) -> usize {
        self.shared.output_pending_frames(channels)
    }

    /// Pushes whole frames; returns the number of frames accepted.
    pub fn push_input(&self, samples: &[f32], channels: usize) -> usize {
        self.shared.push_input_frames(samples, channels)
    }

    /// Pops whole frames; returns the number of frames read.
    pub fn pop_output(&self, out: &mut [f32], channels: usize) -> usize {
        self.shared.pop_output_frames(out, channels)
    }

    pub fn dropped_samples(&self) -> (u64, u64) {
        self.shared.dropped_samples()
    }
}

/// Cross-process auto-reset event, signaled when new input is pushed.
pub struct InputEvent {
    handle: windows::Win32::Foundation::HANDLE,
}

// Safety: a Win32 event handle is usable from any thread.
unsafe impl Send for InputEvent {}
unsafe impl Sync for InputEvent {}

impl InputEvent {
    /// Creates (or opens) the auto-reset event called `name`.
    ///
    /// The name is per session (`shared::session_event_id`) and the host learns it
    /// from its environment: two launches - or two users - never share an event,
    /// so a stray process cannot wake the host or the windows of another session.
    pub fn create(name: &str) -> Option<Self> {
        unsafe {
            let name = to_wide(name);
            let handle = CreateEventW(None, false, false, PCWSTR(name.as_ptr())).ok()?;
            Some(Self { handle })
        }
    }

    pub fn signal(&self) {
        unsafe {
            let _ = SetEvent(self.handle);
        }
    }
}

impl Drop for InputEvent {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub struct HostManager {
    inner: Mutex<HostInner>,
    alive: Arc<AtomicBool>,
    /// Incremented on every spawn so a dying reader thread cannot mark a freshly
    /// started host as dead.
    generation: Arc<AtomicU64>,
    registry: Arc<Mutex<SlotRegistry>>,
    /// Callers waiting for a `DumpState` reply, keyed by the revision their
    /// request carried: the reader thread hands the values over and drops it.
    dumps: Arc<Mutex<HashMap<u64, mpsc::Sender<Vec<f32>>>>>,
    /// Source of the per-operation ids carried by `Load`/`Remove` and echoed back
    /// in the reply, so stale events cannot clobber a newer slot state.
    revision: AtomicU64,
    host_path: PathBuf,
    /// Per-session names of the shared mapping and the input event (see
    /// `shared::session_shm_id`). Fixed for the lifetime of this manager, so a
    /// host restart reuses the very same objects.
    shm_name: String,
    event_name: String,
}

struct HostInner {
    shared: Option<Arc<Shared>>,
    event: Option<Arc<InputEvent>>,
    stdin: Option<ChildStdin>,
    child: Option<Child>,
    config: Option<(u32, u32, u32)>,
    /// Why the host could not be started, if it could not be started.
    error: Option<String>,
}

impl HostInner {
    /// Writes one JSON command to the host's stdin.
    ///
    /// Kept separate from `HostManager::send` so callers that already hold the
    /// manager lock (for example when replaying the plugin chain after a
    /// restart) do not deadlock on a second lock attempt.
    fn write(&mut self, cmd: &HostCommand) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "vst host is not running".to_string())?;
        let line = serde_json::to_string(cmd).map_err(|e| e.to_string())?;
        writeln!(stdin, "{line}")
            .and_then(|_| stdin.flush())
            .map_err(|_| "vst host stopped responding".to_string())
    }
}

impl HostManager {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HostInner {
                shared: None,
                event: None,
                stdin: None,
                child: None,
                config: None,
                error: None,
            }),
            alive: Arc::new(AtomicBool::new(false)),
            generation: Arc::new(AtomicU64::new(0)),
            registry: Arc::new(Mutex::new(SlotRegistry::new())),
            dumps: Arc::new(Mutex::new(HashMap::new())),
            revision: AtomicU64::new(0),
            host_path: Self::host_path(),
            shm_name: shared::session_shm_id(),
            event_name: shared::session_event_id(),
        }
    }

    /// Id of the next load/remove operation, unique for the whole session.
    fn next_revision(&self) -> u64 {
        self.revision.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn host_path() -> PathBuf {
        let name = if cfg!(windows) {
            "kenku-vst-host.exe"
        } else {
            "kenku-vst-host"
        };

        // Release builds only ever look next to `kenku.exe`: walking up the
        // directory tree means a file planted one level above the app (a portable
        // copy in `Downloads`, say) would be executed (SECURITY-AUDIT.md, S-10).
        let next_to_exe = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join(name)));

        #[cfg(debug_assertions)]
        {
            // During `cargo test`/`cargo run --example` the app binary lives in a
            // subdirectory of `target/<profile>`, so walk up a few levels to find
            // the helper that was built next to it.
            if let Some(mut dir) = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(PathBuf::from))
            {
                for _ in 0..5 {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        return candidate;
                    }
                    match dir.parent() {
                        Some(parent) => dir = parent.to_path_buf(),
                        None => break,
                    }
                }
            }
        }

        next_to_exe.unwrap_or_else(|| PathBuf::from(name))
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Returns the PID of the host process, if it is running.
    pub fn host_pid(&self) -> Option<u32> {
        let inner = self.inner.lock();
        inner.child.as_ref().map(|c| c.id())
    }

    /// Ensures the shared mapping + event exist and the host process is running.
    ///
    /// Called on every start (and by the worker thread when it notices that the
    /// host has died), so it must be cheap and idempotent.
    pub fn ensure_started(
        &self,
        sample_rate: u32,
        channels: u32,
        block_size: u32,
    ) -> Option<VstIo> {
        // A header the host would refuse is a bug on this side, not something to
        // publish and hope for: refuse it here with a readable error.
        if !shared::header_is_sane(sample_rate, channels, block_size) {
            self.inner.lock().error = Some(format!(
                "refusing an implausible audio configuration ({sample_rate} Hz, {channels} ch, \
                 {block_size} frames)"
            ));
            return None;
        }

        let mut inner = self.inner.lock();

        if inner.shared.is_none() || inner.event.is_none() {
            inner.shared = create_shared(&self.shm_name);
            inner.event = InputEvent::create(&self.event_name).map(Arc::new);
        }
        let shared = inner.shared.clone()?;
        let event = inner.event.clone()?;

        let config = (sample_rate, channels, block_size);
        let config_changed = inner.config != Some(config);
        if config_changed {
            shared.set_config(sample_rate, channels, block_size);
            shared.reset_rings();
            inner.config = Some(config);
        }

        // A different block size or channel count invalidates the buffers the
        // loaded plugins were prepared with, so the host is restarted in that
        // case as well.
        if config_changed || !self.alive.load(Ordering::Acquire) {
            match self.replace_host(&mut inner) {
                Ok(()) => inner.error = None,
                Err(err) => {
                    eprintln!("[vst] could not start host: {err}");
                    inner.error = Some(err);
                    return None;
                }
            }
        }

        Some(VstIo {
            shared,
            alive: Arc::clone(&self.alive),
            event,
        })
    }

    /// Kills a stale host (if any) and starts a fresh one, restoring the plugin
    /// chain that was loaded before.
    fn replace_host(&self, inner: &mut HostInner) -> Result<(), String> {
        if let Some(mut child) = inner.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        inner.stdin = None;
        self.alive.store(false, Ordering::Release);
        // Nobody is going to answer a pending dump any more: wake the waiters
        // instead of letting them run into their timeout.
        self.dumps.lock().clear();

        self.spawn_host(inner)?;

        let loaded: Vec<(usize, String)> = {
            let registry = self.registry.lock();
            registry
                .slots
                .iter()
                .enumerate()
                .filter_map(|(slot, state)| state.as_ref().map(|s| (slot, s.path.clone())))
                .collect()
        };
        for (slot, path) in loaded {
            // A reload after a crash is a fresh operation: give it a new revision
            // so the replies line up with the registry.
            let revision = self.next_revision();
            {
                let mut registry = self.registry.lock();
                if let Some(state) = registry.slots[slot].as_mut() {
                    state.revision = revision;
                    state.loading = true;
                }
            }
            inner.write(&HostCommand::Load {
                slot,
                path,
                revision,
                state_from: None,
                values: None,
            })?;
        }
        Ok(())
    }

    fn spawn_host(&self, inner: &mut HostInner) -> Result<(), String> {
        // The helper is a separate binary: `cargo run` (which is what
        // `tauri dev` invokes) only builds the default binary, so this file can
        // legitimately be missing. Say so instead of failing obscurely.
        if !self.host_path.is_file() {
            return Err(format!(
                "helper binary not found at {} - build it with `cargo build --bins` (or run `npm run dev`)",
                self.host_path.display()
            ));
        }

        let mut command = Command::new(&self.host_path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            // The shared objects are named per session; the host learns the names
            // here and nowhere else (see `shared::session_shm_id`).
            .env(shared::SHM_ENV, &self.shm_name)
            .env(shared::EVENT_ENV, &self.event_name);
        // Do not flash a console window for the helper process.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command
            .spawn()
            .map_err(|e| format!("{} could not be started: {e}", self.host_path.display()))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "failed to open host stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "failed to open host stdout".to_string())?;

        kill_child_on_exit(child.id());

        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.alive.store(true, Ordering::Release);
        inner.stdin = Some(stdin);
        inner.child = Some(child);

        let alive = Arc::clone(&self.alive);
        let generations = Arc::clone(&self.generation);
        let registry = Arc::clone(&self.registry);
        let dumps = Arc::clone(&self.dumps);
        thread::spawn(move || {
            read_stdout(stdout, alive, generations, generation, registry, dumps)
        });

        Ok(())
    }

    fn send(&self, cmd: &HostCommand) -> Result<(), String> {
        let mut inner = self.inner.lock();
        let result = inner.write(cmd);
        if result.is_err() {
            // Broken pipe: the host died. The next ensure/start respawns it.
            self.alive.store(false, Ordering::Release);
        }
        result
    }

    pub fn load(&self, slot: usize, path: &str) -> Result<(), String> {
        self.load_with_state(slot, path, None)
    }

    /// Loads a plugin, optionally restoring the parameters saved for *another*
    /// (path, slot) pair - that is how a move carries the settings along.
    pub fn load_with_state(
        &self,
        slot: usize,
        path: &str,
        state_from: Option<SlotStateRef>,
    ) -> Result<(), String> {
        self.load_impl(slot, path, state_from, None)
    }

    /// Loads a plugin and applies `values` instead of the snapshot saved for the
    /// target slot - that is how a preset brings its chain back.
    pub fn load_with_values(
        &self,
        slot: usize,
        path: &str,
        values: Vec<f32>,
    ) -> Result<(), String> {
        self.load_impl(slot, path, None, Some(values))?;
        // The preset's values only live in the new instance so far. Write them to
        // the slot snapshot too, so a host restart (a different buffer size, a
        // crash) reloads the same settings instead of the plugin defaults.
        let _ = self.save_state(slot);
        Ok(())
    }

    fn load_impl(
        &self,
        slot: usize,
        path: &str,
        state_from: Option<SlotStateRef>,
        values: Option<Vec<f32>>,
    ) -> Result<(), String> {
        if slot >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        // One gate for everything that reaches `LoadLibrary`: the plugin picker
        // (`load_vst`), a preset file and the drag-and-drop reordering all end up
        // here (SECURITY-AUDIT.md, S-2).
        let canonical = validate_plugin_path(path)?;
        let stem = canonical
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "plugin".to_string());
        let revision = self.next_revision();
        {
            let mut registry = self.registry.lock();
            registry.error = None;
            registry.slots[slot] = Some(SlotState {
                path: path.to_string(),
                name: stem,
                loading: true,
                revision,
            });
        }
        if let Err(err) = self.send(&HostCommand::Load {
            slot,
            path: path.to_string(),
            revision,
            state_from,
            values,
        }) {
            self.registry.lock().slots[slot] = None;
            return Err(err);
        }
        Ok(())
    }

    pub fn remove(&self, slot: usize) -> Result<(), String> {
        if slot >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        self.registry.lock().error = None;
        // Remember the plugin's settings so loading it again restores them. Best
        // effort: a dead host fails the `Remove` below anyway.
        let _ = self.save_state(slot);
        let revision = self.next_revision();
        let result = self.send(&HostCommand::Remove { slot, revision });
        self.registry.lock().slots[slot] = None;
        result
    }

    /// Occupied slots in chain order: `(slot, plugin name, plugin path)`.
    pub fn loaded_slots(&self) -> Vec<(usize, String, String)> {
        let registry = self.registry.lock();
        registry
            .slots
            .iter()
            .enumerate()
            .filter_map(|(slot, state)| {
                state
                    .as_ref()
                    .map(|state| (slot, state.name.clone(), state.path.clone()))
            })
            .collect()
    }

    /// Reads the current parameter values of a slot's plugin back.
    ///
    /// The instance belongs to the host process, so this is a request/reply over
    /// the command pipe: the host dumps the values on its audio thread and
    /// answers with a `State` event that carries the same revision.
    pub fn dump_state(&self, slot: usize) -> Result<Vec<f32>, String> {
        if slot >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        if self.registry.lock().slots[slot].is_none() {
            return Err("no plugin in this slot".to_string());
        }

        let revision = self.next_revision();
        let (reply, rx) = mpsc::channel();
        self.dumps.lock().insert(revision, reply);
        if let Err(err) = self.send(&HostCommand::DumpState { slot, revision }) {
            self.dumps.lock().remove(&revision);
            return Err(err);
        }
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(values) => Ok(values),
            Err(_) => {
                self.dumps.lock().remove(&revision);
                Err("the plugin did not answer in time".to_string())
            }
        }
    }

    /// Asks the host to write the slot's plugin parameters to disk.
    pub fn save_state(&self, slot: usize) -> Result<(), String> {
        if slot >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        self.send(&HostCommand::SaveState { slot })
    }

    /// Asks the host to persist the parameters of every occupied slot.
    pub fn save_all(&self) {
        let occupied: Vec<usize> = {
            let registry = self.registry.lock();
            registry
                .slots
                .iter()
                .enumerate()
                .filter_map(|(slot, state)| state.as_ref().map(|_| slot))
                .collect()
        };
        for slot in occupied {
            let _ = self.save_state(slot);
        }
    }

    /// Asks the host to write its state and waits for it to exit.
    ///
    /// Called when the application is closing: the host owns the plugin instances
    /// (and their settings), so it has to flush them before the process goes away.
    pub fn shutdown(&self) {
        // Nothing is going to answer a waiting dump any more.
        self.dumps.lock().clear();
        let mut inner = self.inner.lock();
        if inner.stdin.is_some() {
            let _ = inner.write(&HostCommand::Quit);
        }
        let Some(mut child) = inner.child.take() else {
            inner.stdin = None;
            self.alive.store(false, Ordering::Release);
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    // Hanging or already gone: do not keep the app alive for it.
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
            }
        }
        inner.stdin = None;
        self.alive.store(false, Ordering::Release);
    }

    /// Sets one plugin parameter (values are the normalized 0..1 of the VST2 API).
    pub fn set_param(&self, slot: usize, index: i32, value: f32) -> Result<(), String> {
        if slot >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        self.send(&HostCommand::SetParam {
            slot,
            index,
            value,
        })
    }

    /// Moves the plugin of `from` into `to`, swapping them when `to` is occupied.
    ///
    /// Slots are processed in index order, so this is how the UI reorders the
    /// chain. The host has no chunk save/restore: both plugins are instantiated
    /// again and start from their defaults, exactly as if they were reloaded by
    /// hand.
    pub fn move_slot(&self, from: usize, to: usize) -> Result<(), String> {
        if from >= MAX_SLOTS || to >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        if from == to {
            return Ok(());
        }

        // Copy what we need and drop the guard before touching the host: `load`
        // and `remove` take the same lock.
        let (source_path, target_path) = {
            let registry = self.registry.lock();
            match registry.slots[from].as_ref() {
                Some(state) => (
                    state.path.clone(),
                    registry.slots[to].as_ref().map(|state| state.path.clone()),
                ),
                None => return Err("no plugin in the source slot".to_string()),
            }
        };

        // Reloading a slot whose editor is open would leave the window behind.
        let _ = self.close_editor(from);
        let _ = self.close_editor(to);

        // The plugin instance is re-created by the load below, so its settings
        // have to be on disk first; the load then restores them *from the source
        // slot*, because the snapshot is keyed by (path, slot).
        self.save_state(from)?;

        self.load_with_state(
            to,
            &source_path,
            Some(SlotStateRef {
                path: source_path.clone(),
                slot: from,
            }),
        )?;
        if let Some(target) = target_path {
            // The displaced plugin takes the source slot, with its own settings.
            self.load_with_state(
                from,
                &target,
                Some(SlotStateRef {
                    path: target.clone(),
                    slot: to,
                }),
            )?;
        } else {
            self.remove(from)?;
        }
        Ok(())
    }

    pub fn open_editor(&self, slot: usize) -> Result<(), String> {
        if slot >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        // Take the lock in its own statement: a temporary guard would otherwise
        // stay alive across the call to `send`, which takes the other lock.
        let (missing, already_open) = {
            let mut registry = self.registry.lock();
            registry.error = None;
            (
                registry.slots[slot].is_none(),
                registry.editors_open.get(slot).copied().unwrap_or(false),
            )
        };
        if missing {
            return Err("no plugin in this slot".to_string());
        }
        if already_open {
            return Err("the editor of this slot is already open".to_string());
        }
        self.send(&HostCommand::OpenEditor { slot })
    }

    /// Asks the host to close the plugin's editor window (the plugin keeps its
    /// state, so it can be reopened later).
    pub fn close_editor(&self, slot: usize) -> Result<(), String> {
        if slot >= MAX_SLOTS {
            return Err("slot out of range".to_string());
        }
        self.registry.lock().error = None;
        self.send(&HostCommand::CloseEditor { slot })
    }

    pub fn status(&self) -> VstStatus {
        let (ready, startup_error) = {
            let inner = self.inner.lock();
            (
                inner
                    .shared
                    .as_ref()
                    .map(|s| s.is_host_ready())
                    .unwrap_or(false),
                inner.error.clone(),
            )
        };
        let registry = self.registry.lock();
        VstStatus {
            alive: self.alive.load(Ordering::Acquire),
            ready,
            error: startup_error.or_else(|| registry.error.clone()),
            slots: registry
                .slots
                .iter()
                .enumerate()
                .map(|(slot, state)| VstSlotInfo {
                    name: state.as_ref().map(|s| s.name.clone()),
                    loading: state.as_ref().map(|s| s.loading).unwrap_or(false),
                    editor_open: registry.editors_open.get(slot).copied().unwrap_or(false),
                })
                .collect(),
        }
    }
}

impl Drop for HostManager {
    fn drop(&mut self) {
        // Kill the host process so it does not linger holding the shared mapping.
        if let Some(mut child) = self.inner.get_mut().child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// One gate for everything that is about to be handed to `LoadLibrary`.
///
/// `load_vst` (the plugin picker), `load_preset` (a JSON file anybody can write)
/// and the drag-and-drop reordering all end up here, so the rules live in exactly
/// one place (SECURITY-AUDIT.md, S-2):
///
/// * the path must be absolute and on a **local disk** — a UNC path means an SMB
///   authentication attempt (the NTLM hash goes on the wire) and code loaded from
///   a share;
/// * it must be a `.dll` that really exports the VST2 entry point, so a system
///   library or an unrelated DLL is refused *before* its `DllMain` runs;
/// * it is canonicalised, so `..` segments and symlinks cannot smuggle in
///   something else.
pub fn validate_plugin_path(path: &str) -> Result<PathBuf, String> {
    let raw = Path::new(path);
    if !raw.is_absolute() {
        return Err(format!("{path}: the plugin path must be absolute"));
    }
    if let Some(Component::Prefix(prefix)) = raw.components().next() {
        if !matches!(prefix.kind(), Prefix::Disk(_)) {
            return Err(format!(
                "{path}: network and device paths are not allowed for plugins"
            ));
        }
    }
    let is_dll = raw
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.eq_ignore_ascii_case("dll"))
        .unwrap_or(false);
    if !is_dll {
        return Err("only VST2 (.dll) plugins are supported".to_string());
    }
    let canonical = std::fs::canonicalize(raw).map_err(|err| format!("{path}: {err}"))?;
    if !canonical.is_file() {
        return Err(format!("{path}: not a file"));
    }
    if !pe::exports_vst2_entry_point(&canonical) {
        return Err(format!(
            "{path}: does not export VSTPluginMain - that is not a VST2 plugin"
        ));
    }
    Ok(canonical)
}

fn create_shared(name: &str) -> Option<Arc<Shared>> {
    use shared_memory::{ShmemConf, ShmemError};

    let shmem = match ShmemConf::new()
        .size(shared::TOTAL_SIZE)
        .os_id(name)
        .create()
    {
        Ok(s) => s,
        Err(ShmemError::MappingIdExists) => {
            // A stale mapping from a previous run is still alive; try to reuse
            // it, but only if it really is as big as our layout demands.
            eprintln!("[vst] reusing existing shared memory mapping");
            let shmem = ShmemConf::new().os_id(name).open().ok()?;
            // A mapping created by somebody else may be smaller than the layout
            // this build needs; mapping it would put the ring buffers outside the
            // view and turn the first audio block into an access violation
            // (SECURITY-AUDIT.md, S-9).
            if shmem.len() < shared::TOTAL_SIZE {
                eprintln!(
                    "[vst] ignoring a shared memory mapping of {} bytes (need {})",
                    shmem.len(),
                    shared::TOTAL_SIZE
                );
                return None;
            }
            let base = shmem.as_ptr();
            std::mem::forget(shmem);
            let shared = unsafe { Shared::from_ptr(base) };
            if !shared.check_magic() {
                eprintln!("[vst] stale shared memory has an incompatible layout");
                return None;
            }
            shared.init_header();
            return Some(Arc::new(shared));
        }
        Err(e) => {
            eprintln!("[vst] failed to create shared memory: {e:?}");
            return None;
        }
    };
    // Belt and braces: never hand a too-small view to the audio thread.
    if shmem.len() < shared::TOTAL_SIZE {
        eprintln!(
            "[vst] shared memory is {} bytes, the layout needs {}",
            shmem.len(),
            shared::TOTAL_SIZE
        );
        return None;
    }
    let base = shmem.as_ptr();
    // Keep the mapping alive for the whole app lifetime.
    std::mem::forget(shmem);

    let shared = unsafe { Shared::from_ptr(base) };
    shared.init_header();
    Some(Arc::new(shared))
}

fn read_stdout(
    stdout: ChildStdout,
    alive: Arc<AtomicBool>,
    generations: Arc<AtomicU64>,
    generation: u64,
    registry: Arc<Mutex<SlotRegistry>>,
    dumps: Arc<Mutex<HashMap<u64, mpsc::Sender<Vec<f32>>>>>,
) {
    let reader = BufReader::new(stdout);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(event) = serde_json::from_str::<HostEvent>(&line) else {
            continue;
        };
        match event {
            HostEvent::Loaded {
                slot,
                name,
                revision,
            } => {
                if slot < MAX_SLOTS {
                    let mut registry = registry.lock();
                    registry.error = None;
                    // A late reply for an operation that has been superseded (the
                    // slot was removed or loaded again) must not touch the slot.
                    // Revision 0 means the helper predates this field: accept it
                    // rather than leaving the slot "loading…" forever.
                    if let Some(state) = registry.slots[slot].as_mut() {
                        if revision == 0 || state.revision == revision {
                            // Some plugins do not implement GetProductName.
                            if !name.trim().is_empty() {
                                state.name = name;
                            }
                            state.loading = false;
                        }
                    }
                }
            }
            HostEvent::Removed { slot, revision } => {
                if slot < MAX_SLOTS {
                    let mut registry = registry.lock();
                    let stale = registry.slots[slot]
                        .as_ref()
                        .map(|state| revision != 0 && state.revision != revision)
                        .unwrap_or(false);
                    if !stale {
                        registry.slots[slot] = None;
                    }
                }
            }
            HostEvent::LoadError {
                slot,
                message,
                revision,
            } => {
                eprintln!("[vst] slot {} failed to load: {message}", slot_no(slot));
                let mut registry = registry.lock();
                if slot < MAX_SLOTS
                    && registry.slots[slot]
                        .as_ref()
                        .map(|state| revision == 0 || state.revision == revision)
                        .unwrap_or(true)
                {
                    registry.slots[slot] = None;
                }
                registry.error = Some(format!("slot {}: {message}", slot_no(slot)));
            }
            HostEvent::State {
                slot,
                revision,
                values,
            } => {
                // A dump is one-shot: when the caller already gave up (timeout,
                // restart) the reply simply has nobody to go to.
                if let Some(reply) = dumps.lock().remove(&revision) {
                    let _ = reply.send(values);
                } else {
                    eprintln!(
                        "[vst] slot {}: dropping a late parameter dump",
                        slot_no(slot)
                    );
                }
            }
            HostEvent::EditorOpened { slot } => {
                if slot < MAX_SLOTS {
                    let mut registry = registry.lock();
                    if let Some(open) = registry.editors_open.get_mut(slot) {
                        *open = true;
                    }
                    registry.error = None;
                }
            }
            HostEvent::EditorClosed { slot } => {
                if slot < MAX_SLOTS {
                    let mut registry = registry.lock();
                    if let Some(open) = registry.editors_open.get_mut(slot) {
                        *open = false;
                    }
                }
            }
            HostEvent::EditorError { slot, message } => {
                eprintln!("[vst] slot {} editor: {message}", slot_no(slot));
                let mut registry = registry.lock();
                if let Some(open) = registry.editors_open.get_mut(slot) {
                    *open = false;
                }
                registry.error = Some(format!("slot {} editor: {message}", slot_no(slot)));
            }
            HostEvent::Error { message } => {
                eprintln!("[vst] host error: {message}");
                registry.lock().error = Some(message);
            }
            HostEvent::Ready { protocol } => {
                if protocol != shared::PROTOCOL_VERSION {
                    // The helper is built separately (`cargo run` only builds the
                    // app), so this happens when an old `kenku-vst-host.exe` is
                    // still lying around. Say so instead of failing silently.
                    let message = format!(
                        "helper speaks protocol {protocol}, this app needs {} - rebuild it with `npm run build:host`",
                        shared::PROTOCOL_VERSION
                    );
                    eprintln!("[vst] {message}");
                    registry.lock().error = Some(message);
                }
            }
        }
    }
    // EOF: this host process exited. Only clear the flag if it belongs to the
    // current generation - a respawn may already have succeeded.
    if generations.load(Ordering::SeqCst) == generation {
        alive.store(false, Ordering::Release);
        // Pending dumps die with the process; do not leave callers waiting.
        dumps.lock().clear();
        let mut registry = registry.lock();
        for open in registry.editors_open.iter_mut() {
            *open = false;
        }
    }
}

/// Assigns a process to a Job Object with `KILL_ON_JOB_CLOSE`, so the OS
/// terminates it when this process exits (even on a hard kill).
///
/// `pub(crate)` because the soundboard process gets the same treatment in
/// `lib.rs` - one kill rule for every helper we spawn.
pub(crate) fn kill_child_on_exit(pid: u32) {
    unsafe {
        let Ok(job) = CreateJobObjectW(None, PCWSTR::null()) else {
            return;
        };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let _ = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if let Ok(process) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid) {
            let _ = AssignProcessToJobObject(job, process);
            let _ = CloseHandle(process);
        }
        // Note: the job handle is deliberately never closed. `HANDLE` is a plain
        // pointer, so it simply stays open until the process exits - which is
        // exactly when KILL_ON_JOB_CLOSE has to fire to terminate the child.
    }
}

/// Progress reported while scanning a folder for plugins.
#[derive(Debug, Clone, Serialize)]
pub struct ScanProgress {
    /// 1-based index of the file that was just examined.
    pub index: usize,
    pub total: usize,
    pub name: String,
    pub path: String,
    pub found: bool,
    /// True for the last event of a scan.
    pub done: bool,
}

/// Recursively scans a folder for VST2 plugins (`.dll` files exporting
/// `VSTPluginMain`).
pub fn scan_vst_folder(folder: &str) -> Vec<VstPluginInfo> {
    scan_vst_folder_with_progress(folder, |_| {})
}

/// Same as [`scan_vst_folder`], reporting progress after every candidate so the
/// UI can show what is being examined right now.
pub fn scan_vst_folder_with_progress(
    folder: &str,
    mut progress: impl FnMut(ScanProgress),
) -> Vec<VstPluginInfo> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    collect_dlls(std::path::Path::new(folder), 0, &mut candidates);
    candidates.sort_by_key(|path| path.to_string_lossy().to_lowercase());

    let total = candidates.len();
    let mut results = Vec::new();
    for (index, path) in candidates.iter().enumerate() {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let found = pe::exports_vst2_entry_point(path);
        let path_string = path.to_string_lossy().into_owned();
        if found {
            results.push(VstPluginInfo {
                name: name.clone(),
                path: path_string.clone(),
            });
        }
        progress(ScanProgress {
            index: index + 1,
            total,
            name,
            path: path_string,
            found,
            done: index + 1 == total,
        });
    }

    if total == 0 {
        // Nothing to examine, but the UI still has to leave its scanning state.
        progress(ScanProgress {
            index: 0,
            total: 0,
            name: String::new(),
            path: String::new(),
            found: false,
            done: true,
        });
    }

    results.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    results
}

fn collect_dlls(dir: &std::path::Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_dlls(&path, depth + 1, out);
        } else if is_dll(&path) && !is_helper_dll(&path) {
            out.push(path);
        }
    }
}

fn is_dll(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("dll"))
        .unwrap_or(false)
}

/// Skips DLLs that live next to plugins but are never plugins themselves.
fn is_helper_dll(path: &std::path::Path) -> bool {
    const SKIP: [&str; 8] = [
        "unins", "vcredist", "msvcp", "libcurl", "libcrypto", "libssl", "ffmpeg", "d3d",
    ];
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    SKIP.iter().any(|needle| stem.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    // These never reach the host process, so they run without one: they are the
    // guard rails of the drag-and-drop reordering.

    #[test]
    fn moving_a_plugin_to_its_own_slot_is_a_no_op() {
        let manager = HostManager::new();
        assert!(manager.move_slot(2, 2).is_ok());
    }

    #[test]
    fn moving_from_an_empty_slot_is_rejected() {
        let manager = HostManager::new();
        let err = manager.move_slot(0, 1).unwrap_err();
        assert!(err.contains("no plugin"), "unexpected error: {err}");
    }

    #[test]
    fn moving_out_of_range_is_rejected() {
        let manager = HostManager::new();
        assert!(manager.move_slot(0, MAX_SLOTS).is_err());
        assert!(manager.move_slot(MAX_SLOTS, 0).is_err());
    }

    /// What may reach `LoadLibrary` is decided in one place (SECURITY-AUDIT.md,
    /// S-2): absolute, local disk, `.dll`, and a real VST2 export.
    #[test]
    fn plugin_paths_must_be_local_absolute_dlls() {
        let unc = validate_plugin_path(r"\\localhost\C$\Windows\System32\version.dll")
            .expect_err("a UNC path must be refused");
        assert!(unc.contains("network"), "unexpected error: {unc}");

        let relative = validate_plugin_path("version.dll").expect_err("a relative path must be refused");
        assert!(relative.contains("absolute"), "unexpected error: {relative}");

        let not_dll = validate_plugin_path(r"C:\Windows\System32\version.exe")
            .expect_err("a non-DLL must be refused");
        assert!(not_dll.contains("VST2"), "unexpected error: {not_dll}");

        // A real DLL that is not a plugin never even reaches `LoadLibrary`.
        let candidate = Path::new(r"C:\Windows\System32\version.dll");
        if candidate.is_file() {
            let err = validate_plugin_path(&candidate.to_string_lossy())
                .expect_err("a non-VST DLL must be refused");
            assert!(err.contains("VSTPluginMain"), "unexpected error: {err}");
        }
    }
}
