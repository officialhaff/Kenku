//! Out-of-process VST2 host.
//!
//! Runs as a separate executable spawned by the main app. It loads VST2
//! plugins, processes audio from the shared-memory input ring into the output
//! ring, and hosts native plugin editor windows. Because it lives in its own
//! process, a crashing plugin cannot take down the main application.
//!
//! Three rules make plugins behave the way they do in a DAW:
//!
//! 1. A plugin is **always** handed a full, fixed-size block of frames.
//! 2. **One thread owns the plugin.** Creation, configuration, `resume`, every
//!    editor call, `suspend` and destruction all happen on the GUI thread; only
//!    `process()` runs on the audio thread. GUI libraries (JUCE and friends) tie
//!    their message manager to the thread that instantiated the plugin, so
//!    calling `effEditGetRect`/`effEditOpen` from another thread deadlocks inside
//!    the plugin - that is why some editors "never opened" and the slot stayed
//!    marked as busy forever.
//! 3. Buffers are allocated once, per slot, and never reallocated from the audio
//!    thread.

#![allow(deprecated)]

use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use vst::editor::Editor;
use vst::host::{Host, HostBuffer, PluginInstance, PluginLoader};
use vst::plugin::Plugin;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{OpenEventW, WaitForSingleObject, EVENT_ALL_ACCESS};

use kenku_lib::audio::rt;
use kenku_lib::audio::shared::*;
use kenku_lib::audio::vst_state;

// `MAX_CHANNELS` and `MAX_BLOCK_FRAMES` come from `kenku_lib::audio::shared`
// (glob-imported above), so the parent and the host agree on the limits and the
// parent refuses to publish a configuration outside them.

/// Blocks processed per wake-up before yielding to the control messages.
const MAX_BLOCKS_PER_WAKE: usize = 4;
/// How often `effEditIdle` is called on open editors (DAWs use ~30-60 Hz).
const IDLE_INTERVAL: Duration = Duration::from_millis(20);
/// Idle wait when there is nothing to do on the GUI thread.
const GUI_IDLE_SLEEP: Duration = Duration::from_millis(2);

/// Minimal host implementation required by the `vst` crate.
struct SampleHost {
    block_size: Arc<AtomicU32>,
}

impl Host for SampleHost {
    fn get_block_size(&self) -> isize {
        self.block_size.load(Ordering::Relaxed) as isize
    }
}

/// `Box<dyn Editor>` is not `Send`, but the concrete `EditorInstance` is safe to
/// keep on the GUI thread (it is only ever used from there).
struct EditorWrapper(Box<dyn Editor>);

// Safety: the editor is created and used exclusively on the GUI thread; this only
// allows it to be stored in the per-slot state.
unsafe impl Send for EditorWrapper {}

/// Per-slot runtime owned by the audio thread.
struct SlotRuntime {
    plugin: PluginInstance,
    host_buffer: HostBuffer<f32>,
    in_ch: Vec<Vec<f32>>,
    out_ch: Vec<Vec<f32>>,
    block: usize,
    inputs: usize,
    outputs: usize,
}

// Safety: moving the runtime to another thread only transfers ownership; the
// plugin is never used from two threads at once.
unsafe impl Send for SlotRuntime {}

/// Control messages for the audio thread.
enum CtrlMsg {
    Add { slot: usize, runtime: SlotRuntime },
    Remove { slot: usize },
    SetParam { slot: usize, index: i32, value: f32 },
    /// Reads every parameter of a slot so it can be written to disk. The values
    /// live behind the audio thread, which is the only owner of the instance.
    Dump {
        slot: usize,
        reply: mpsc::Sender<Option<Vec<f32>>>,
    },
}

/// Messages handled on the GUI thread (everything that touches the plugin
/// outside of `process`).
enum GuiMsg {
    Load {
        slot: usize,
        path: String,
        revision: u64,
        /// Restore the parameters saved for this pair instead of the target slot
        /// (a move points it at the source slot).
        state_from: Option<SlotStateRef>,
        /// Values to apply instead of any snapshot (a preset was loaded).
        values: Option<Vec<f32>>,
    },
    Remove { slot: usize, revision: u64 },
    OpenEditor { slot: usize },
    CloseEditor { slot: usize },
    /// Persist the parameters of a slot's plugin before it is replaced.
    SaveState { slot: usize },
    /// Report the current parameter values to the app (reply to `DumpState`).
    Dump { slot: usize, revision: u64 },
    /// A plugin that was removed from the audio chain; destroying it must happen
    /// on the thread that created it.
    Reap(SlotRuntime),
    Quit,
}

/// GUI-side state of a slot.
struct GuiSlot {
    name: String,
    /// Where the plugin came from; the settings file is keyed by this path.
    path: String,
    editor: Option<EditorWrapper>,
    window: isize,
}

impl Default for GuiSlot {
    fn default() -> Self {
        Self {
            name: String::new(),
            path: String::new(),
            editor: None,
            window: 0,
        }
    }
}

/// Opens (not creates) the shared memory mapping and returns a typed view.
fn open_shared() -> Shared {
    use shared_memory::ShmemConf;

    // The name is per session and comes from the environment (see
    // `kenku_lib::audio::shared::SHM_ENV`); the old constant is only a fallback
    // for a host that was started by hand.
    let name = mapping_name_from_env();
    let shmem = match ShmemConf::new().os_id(&name).open() {
        Ok(shmem) => shmem,
        Err(err) => {
            eprintln!("[vst-host] could not open the '{name}' mapping: {err:?}");
            std::process::exit(2);
        }
    };
    // A mapping that is smaller than our layout would put the ring buffers outside
    // the view: the first audio block would then touch unmapped memory
    // (SECURITY-AUDIT.md, S-9). Refuse it instead.
    if shmem.len() < TOTAL_SIZE {
        eprintln!(
            "[vst-host] '{name}' is {} bytes, the layout needs {TOTAL_SIZE}",
            shmem.len()
        );
        std::process::exit(2);
    }
    let base = shmem.as_ptr();
    // Keep the mapping alive for the whole process lifetime.
    std::mem::forget(shmem);
    let shared = unsafe { Shared::from_ptr(base) };
    if !shared.check_magic() {
        eprintln!("[vst-host] shared memory layout mismatch (version {VERSION})");
        std::process::exit(2);
    }
    shared
}

/// Sends a JSON event to the parent process on stdout.
fn send_event(event: &HostEvent) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    if let Ok(line) = serde_json::to_string(event) {
        let _ = writeln!(lock, "{line}");
        let _ = lock.flush();
    }
}

/// Opens the cross-process input event (created by the main app).
///
/// The name is per session (`kenku_lib::audio::shared::EVENT_ENV`); falling back
/// to the old constant keeps a hand-started host working.
fn open_input_event() -> Option<HANDLE> {
    let name = event_name_from_env();
    unsafe {
        let name = to_wide(&name);
        OpenEventW(EVENT_ALL_ACCESS, false, PCWSTR(name.as_ptr())).ok()
    }
}

fn wait_for_event(event: &Option<HANDLE>, timeout_ms: u32) {
    match event {
        Some(handle) => unsafe {
            let _ = WaitForSingleObject(*handle, timeout_ms);
        },
        None => thread::sleep(Duration::from_millis(timeout_ms as u64)),
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl SlotRuntime {
    /// Configures the plugin and prepares its buffers. Must run on the GUI thread
    /// (the thread that also hosts the editor).
    fn prepare(plugin: PluginInstance, sample_rate: u32, block: usize) -> (Option<Box<dyn Editor>>, Self) {
        let mut plugin = plugin;
        let info = plugin.get_info();
        let inputs = info.inputs.max(0) as usize;
        let outputs = info.outputs.max(0) as usize;

        // Configure while suspended - that is the only time a VST2 plugin may be
        // asked to change its sample rate or block size.
        if sample_rate > 0 {
            plugin.set_sample_rate(sample_rate as f32);
        }
        plugin.set_block_size(block as i64);
        let editor = plugin.get_editor();
        plugin.resume();

        let runtime = Self {
            host_buffer: HostBuffer::new(inputs, outputs),
            in_ch: vec![vec![0.0; block]; inputs],
            out_ch: vec![vec![0.0; block]; outputs],
            plugin,
            block,
            inputs,
            outputs,
        };
        (editor, runtime)
    }

    /// Processes exactly `block` interleaved frames in place (audio thread only).
    fn process(&mut self, io: &mut [f32], channels: usize, block: usize) {
        if block != self.block || channels == 0 || io.len() < block * channels {
            return;
        }
        if self.inputs == 0 && self.outputs == 0 {
            return;
        }

        // De-interleave. Extra plugin inputs are fed the last bus channel.
        for (i, dst) in self.in_ch.iter_mut().enumerate() {
            let src = i.min(channels - 1);
            for f in 0..block {
                dst[f] = io[f * channels + src];
            }
        }
        for dst in self.out_ch.iter_mut() {
            dst.fill(0.0);
        }

        if self.outputs == 0 {
            return; // no audio outputs: leave the bus untouched (pass through)
        }

        {
            let SlotRuntime {
                plugin,
                host_buffer,
                in_ch,
                out_ch,
                ..
            } = self;
            let mut audio = host_buffer.bind(in_ch, out_ch);
            plugin.process(&mut audio);
        }

        for c in 0..channels {
            let src = c.min(self.outputs - 1);
            let out = &self.out_ch[src];
            for f in 0..block {
                io[f * channels + c] = out[f];
            }
        }
    }

    /// Stops processing before the plugin is destroyed.
    fn suspend(&mut self) {
        self.plugin.suspend();
    }
}

/// Real-time audio thread: shared input ring -> VST chain -> shared output ring.
fn audio_loop(
    shared: Arc<Shared>,
    ctrl_rx: mpsc::Receiver<CtrlMsg>,
    block_size_arc: Arc<AtomicU32>,
    gui_tx: mpsc::Sender<GuiMsg>,
) {
    rt::enter_pro_audio();

    let event = open_input_event();
    let mut chain: Vec<Option<SlotRuntime>> = (0..MAX_SLOTS).map(|_| None).collect();
    let mut block: Vec<f32> = Vec::new();

    loop {
        // 1. Apply pending control changes (plugin add/remove/parameter).
        while let Ok(msg) = ctrl_rx.try_recv() {
            match msg {
                CtrlMsg::Add { slot, runtime } => {
                    if let Some(state) = chain.get_mut(slot) {
                        if let Some(old) = state.replace(runtime) {
                            // Destroying a plugin can block; do it on the GUI thread.
                            let _ = gui_tx.send(GuiMsg::Reap(old));
                        }
                    }
                }
                CtrlMsg::Remove { slot } => {
                    if let Some(Some(mut runtime)) = chain.get_mut(slot).map(Option::take) {
                        runtime.suspend();
                        let _ = gui_tx.send(GuiMsg::Reap(runtime));
                    }
                }
                CtrlMsg::SetParam { slot, index, value } => {
                    if let Some(runtime) = chain.get_mut(slot).and_then(Option::as_mut) {
                        // Clamp against the plugin's own parameter count: an index
                        // it does not have is anything from a no-op to a crash
                        // inside the plugin (SECURITY-AUDIT.md, S-13).
                        let count = runtime.plugin.get_info().parameters.max(0);
                        if (0..count).contains(&index) {
                            runtime
                                .plugin
                                .get_parameter_object()
                                .set_parameter(index, value);
                        }
                    }
                }
                CtrlMsg::Dump { slot, reply } => {
                    // One-shot, user-initiated (moving/removing a plugin), so the
                    // small allocation here is acceptable even on this thread.
                    let values = chain.get_mut(slot).and_then(Option::as_mut).map(|runtime| {
                        let count = runtime.plugin.get_info().parameters.max(0);
                        let params = runtime.plugin.get_parameter_object();
                        (0..count)
                            .map(|index| params.get_parameter(index))
                            .collect::<Vec<f32>>()
                    });
                    let _ = reply.send(values);
                }
            }
        }

        let channels = shared.channels() as usize;
        let frames = shared.block_size() as usize;
        // The header is shared with another process: refuse anything implausible
        // instead of allocating a block buffer for it (SECURITY-AUDIT.md, S-9).
        if channels == 0 || channels > MAX_CHANNELS || frames == 0 || frames > MAX_BLOCK_FRAMES {
            wait_for_event(&event, 2);
            shared.host_heartbeat();
            continue;
        }
        block_size_arc.store(frames as u32, Ordering::Relaxed);

        let needed = frames * channels;
        if block.len() != needed {
            block = vec![0.0f32; needed];
        }

        // 2. Process full blocks: a plugin is only ever called with exactly
        //    `frames` new samples, never with a partially stale buffer.
        let mut processed = 0usize;
        while processed < MAX_BLOCKS_PER_WAKE && shared.input_pending_frames(channels) >= frames {
            if shared.pop_input_frames(&mut block, channels) < frames {
                break;
            }
            for runtime in chain.iter_mut().flatten() {
                runtime.process(&mut block, channels, frames);
            }
            shared.push_output_frames(&block, channels);
            processed += 1;
        }

        shared.host_heartbeat();

        if processed == 0 {
            wait_for_event(&event, 10);
        }
    }
}

/// The thread that owns every plugin instance and every editor window.
///
/// Plugin creation, `resume`, editor calls and destruction all happen here, so a
/// plugin's GUI library sees one and the same thread for its whole life - which
/// is what keeps JUCE-based editors (Valhalla, FabFilter, ...) from deadlocking
/// in `effEditGetRect`.
fn gui_thread(
    shared: Arc<Shared>,
    gui_rx: mpsc::Receiver<GuiMsg>,
    ctrl_tx: mpsc::Sender<CtrlMsg>,
    host: Arc<Mutex<SampleHost>>,
) {
    let mut slots: Vec<GuiSlot> = (0..MAX_SLOTS).map(|_| GuiSlot::default()).collect();
    let mut last_idle = Instant::now();

    loop {
        let mut worked = false;

        while let Ok(msg) = gui_rx.try_recv() {
            worked = true;
            match msg {
                GuiMsg::Load {
                    slot,
                    path,
                    revision,
                    state_from,
                    values,
                } => load_plugin(
                    slot,
                    &path,
                    revision,
                    state_from.as_ref(),
                    values.as_deref(),
                    &shared,
                    &ctrl_tx,
                    &host,
                    &mut slots,
                ),
                GuiMsg::Remove { slot, revision } => {
                    // Keep the settings: loading the same plugin again restores them.
                    save_slot_state(slot, &slots[slot].path, &ctrl_tx);
                    close_editor(slot, &mut slots);
                    let _ = ctrl_tx.send(CtrlMsg::Remove { slot });
                    slots[slot] = GuiSlot::default();
                    send_event(&HostEvent::Removed { slot, revision });
                }
                GuiMsg::SaveState { slot } => {
                    save_slot_state(slot, &slots[slot].path, &ctrl_tx);
                }
                GuiMsg::Dump { slot, revision } => {
                    let values = dump_params(slot, &ctrl_tx).unwrap_or_default();
                    send_event(&HostEvent::State {
                        slot,
                        revision,
                        values,
                    });
                }
                GuiMsg::OpenEditor { slot } => open_editor(slot, &mut slots),
                GuiMsg::CloseEditor { slot } => close_editor(slot, &mut slots),
                GuiMsg::Reap(runtime) => drop(runtime),
                GuiMsg::Quit => {
                    // Last chance to remember what the plugins were set to.
                    for slot in 0..MAX_SLOTS {
                        save_slot_state(slot, &slots[slot].path, &ctrl_tx);
                    }
                    return;
                }
            }
        }

        // Windows are closed by the window procedure; the actual teardown has to
        // happen here because the plugin lives on this thread.
        for slot in editor_window::take_close_requests() {
            if slot < MAX_SLOTS {
                close_editor(slot, &mut slots);
                worked = true;
            }
        }

        if editor_window::pump() {
            worked = true;
        }

        if last_idle.elapsed() >= IDLE_INTERVAL {
            last_idle = Instant::now();
            for slot in slots.iter_mut() {
                if slot.window != 0 {
                    if let Some(editor) = slot.editor.as_mut() {
                        editor.0.idle();
                    }
                }
            }
        }

        if !worked {
            thread::sleep(GUI_IDLE_SLEEP);
        }
    }
}

/// Adds the plugin's own folder to the DLL search path.
///
/// `SetDefaultDllDirectories` (see `main`) removes `PATH` and the current
/// directory from the search order - that is the point - but it also means a
/// plugin can no longer find the libraries that ship next to it. This puts back
/// exactly one folder: the one the user picked the plugin from.
fn add_plugin_directory(plugin_path: &str) {
    use std::sync::Mutex;
    use windows::Win32::System::LibraryLoader::AddDllDirectory;

    static ADDED_DIRECTORIES: Mutex<Vec<String>> = Mutex::new(Vec::new());

    let Some(directory) = Path::new(plugin_path).parent() else {
        return;
    };
    let directory = directory.to_string_lossy().into_owned();
    {
        let mut added = match ADDED_DIRECTORIES.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if added.iter().any(|known| known.eq_ignore_ascii_case(&directory)) {
            return;
        }
        added.push(directory.clone());
    }
    let wide: Vec<u16> = directory.encode_utf16().chain(std::iter::once(0)).collect();
    // The cookie is leaked on purpose: the folder has to stay searchable for as
    // long as any plugin loaded from it is alive.
    let _ = unsafe { AddDllDirectory(PCWSTR(wide.as_ptr())) };
}

fn load_plugin(
    slot: usize,
    path: &str,
    revision: u64,
    state_from: Option<&SlotStateRef>,
    values: Option<&[f32]>,
    shared: &Shared,
    ctrl_tx: &mpsc::Sender<CtrlMsg>,
    host: &Arc<Mutex<SampleHost>>,
    slots: &mut [GuiSlot],
) {
    // Whatever is in this slot now is about to be replaced: keep its settings.
    save_slot_state(slot, &slots[slot].path, ctrl_tx);

    close_editor(slot, slots);
    slots[slot] = GuiSlot::default();

    // Only this plugin's folder becomes searchable for its dependencies (see
    // `add_plugin_directory`).
    add_plugin_directory(path);

    let mut loader = match PluginLoader::load(Path::new(path), Arc::clone(host)) {
        Ok(loader) => loader,
        Err(err) => {
            send_event(&HostEvent::LoadError {
                slot,
                message: format!("{err}"),
                revision,
            });
            return;
        }
    };
    let mut instance = match loader.instance() {
        Ok(instance) => instance,
        Err(err) => {
            send_event(&HostEvent::LoadError {
                slot,
                message: format!("{err}"),
                revision,
            });
            return;
        }
    };
    let info = instance.get_info();
    instance.init();
    // A fresh instance starts with its defaults; put the saved values back so a
    // plugin that was moved to another slot keeps sounding the same. The snapshot
    // lives under (path, slot), so a move passes the source slot explicitly. A
    // preset brings its own values, which then win over the slot snapshot.
    match values {
        Some(values) if !values.is_empty() => {
            let applied = apply_params(&mut instance, values);
            eprintln!(
                "[vst] slot {}: applied {applied} preset parameters for {path}{}",
                slot_no(slot),
                if applied < values.len() {
                    format!(" ({} ignored: the plugin has fewer parameters)", values.len() - applied)
                } else {
                    String::new()
                }
            );
        }
        _ => {
            let state_ref = state_from
                .map(|source| (source.path.as_str(), source.slot))
                .unwrap_or((path, slot));
            restore_slot_params(&mut instance, state_ref.0, state_ref.1);
        }
    }

    let block = (shared.block_size() as usize).max(64);
    let (editor, runtime) = SlotRuntime::prepare(instance, shared.sample_rate(), block);

    if ctrl_tx.send(CtrlMsg::Add { slot, runtime }).is_err() {
        send_event(&HostEvent::LoadError {
            slot,
            message: "audio thread is not running".to_string(),
            revision,
        });
        return;
    }

    slots[slot].name = info.name.clone();
    slots[slot].path = path.to_string();
    slots[slot].editor = editor.map(EditorWrapper);
    send_event(&HostEvent::Loaded {
        slot,
        name: info.name,
        revision,
    });
}

/// Reads the current parameter values of a slot from the audio thread.
///
/// The instance itself belongs to the audio thread, so the values are read back
/// through the control channel (one-shot, a couple of microseconds of work
/// there). `None` means "no plugin in the slot" or "did not answer".
fn dump_params(slot: usize, ctrl_tx: &mpsc::Sender<CtrlMsg>) -> Option<Vec<f32>> {
    let (reply, rx) = mpsc::channel();
    ctrl_tx.send(CtrlMsg::Dump { slot, reply }).ok()?;
    match rx.recv_timeout(Duration::from_secs(2)) {
        Ok(values) => values,
        Err(_) => {
            eprintln!("[vst] slot {}: parameter dump timed out", slot_no(slot));
            None
        }
    }
}

/// Writes the current parameter values of a slot to the plugin's state file.
fn save_slot_state(slot: usize, plugin_path: &str, ctrl_tx: &mpsc::Sender<CtrlMsg>) {
    if plugin_path.is_empty() {
        return;
    }
    // A plugin without parameters has nothing worth remembering.
    let Some(values) = dump_params(slot, ctrl_tx).filter(|values| !values.is_empty()) else {
        return;
    };
    match vst_state::save(plugin_path, slot, &values) {
        Ok(file) => eprintln!(
            "[vst] slot {}: saved {} parameters -> {}",
            slot_no(slot),
            values.len(),
            file.display()
        ),
        Err(err) => eprintln!(
            "[vst] slot {}: could not save the settings: {err}",
            slot_no(slot)
        ),
    }
}

/// Applies previously saved values to a freshly created instance.
fn restore_slot_params(instance: &mut PluginInstance, plugin_path: &str, slot: usize) {
    let Some(values) = vst_state::load(plugin_path, slot) else {
        return;
    };
    let applied = apply_params(instance, &values);
    if applied == 0 {
        return;
    }
    eprintln!(
        "[vst] restored {applied} parameters for {plugin_path} (slot {})",
        slot_no(slot)
    );
}

/// Writes `values` into an instance and returns how many were used.
///
/// A plugin update may change the parameter count, so the shorter of the two
/// wins instead of failing the whole load.
fn apply_params(instance: &mut PluginInstance, values: &[f32]) -> usize {
    let count = instance.get_info().parameters.max(0) as usize;
    let applied = values.len().min(count);
    let params = instance.get_parameter_object();
    for index in 0..applied {
        params.set_parameter(index as i32, values[index]);
    }
    applied
}

fn open_editor(slot: usize, slots: &mut [GuiSlot]) {
    let state = &mut slots[slot];
    if state.window != 0 {
        send_event(&HostEvent::Error {
            message: format!("slot {}: editor already open", slot_no(slot)),
        });
        return;
    }
    let Some(editor) = state.editor.as_mut() else {
        send_event(&HostEvent::EditorError {
            slot,
            message: "this plugin has no editor".to_string(),
        });
        return;
    };

    let (mut width, mut height) = editor.0.size();
    if width < 200 {
        width = 200;
    }
    if height < 100 {
        height = 100;
    }
    let title = format!("Kenku - {} (slot {})", state.name, slot_no(slot));
    let Some(hwnd) = editor_window::create(
        width,
        height,
        &title,
        120 + (slot as i32 % 10) * 28,
        90 + (slot as i32 % 10) * 28,
        slot,
    ) else {
        send_event(&HostEvent::EditorError {
            slot,
            message: "the editor window could not be created".to_string(),
        });
        return;
    };

    if !editor.0.open(hwnd.0) {
        editor_window::destroy(hwnd);
        send_event(&HostEvent::EditorError {
            slot,
            message: "the plugin refused to open its editor".to_string(),
        });
        return;
    }

    // Some plugins only report their real size once the editor exists.
    let (real_width, real_height) = editor.0.size();
    if real_width > 0 && real_height > 0 && (real_width, real_height) != (width, height) {
        editor_window::resize(hwnd, real_width.max(200), real_height.max(100));
    }

    state.window = hwnd.0 as isize;
    send_event(&HostEvent::EditorOpened { slot });
}

fn close_editor(slot: usize, slots: &mut [GuiSlot]) {
    let state = &mut slots[slot];
    if state.window == 0 {
        return;
    }
    if let Some(editor) = state.editor.as_mut() {
        editor.0.close();
    }
    editor_window::destroy(windows::Win32::Foundation::HWND(
        state.window as *mut core::ffi::c_void,
    ));
    state.window = 0;
    send_event(&HostEvent::EditorClosed { slot });
}

fn main() {
    // Audio work must win against background application load.
    rt::boost_current_process();

    // Remove `PATH` and the current directory from the DLL search order before
    // anything is loaded: a planted `msvcp140.dll` next to the app (or in a
    // `PATH` directory) would otherwise run inside this process
    // (SECURITY-AUDIT.md, S-11). Plugins still find the libraries that ship next
    // to them - `load_plugin` adds their own folder back, one folder per plugin.
    unsafe {
        use windows::Win32::System::LibraryLoader::{
            SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        };
        if let Err(err) = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_DEFAULT_DIRS) {
            eprintln!("[vst-host] could not restrict the DLL search path: {err}");
        }
    }

    let shared = Arc::new(open_shared());
    shared.set_host_ready(true);
    send_event(&HostEvent::Ready {
        protocol: PROTOCOL_VERSION,
    });

    let block_size = Arc::new(AtomicU32::new(shared.block_size().max(64)));
    let host = Arc::new(Mutex::new(SampleHost {
        block_size: Arc::clone(&block_size),
    }));

    let (ctrl_tx, ctrl_rx) = mpsc::channel::<CtrlMsg>();
    let (gui_tx, gui_rx) = mpsc::channel::<GuiMsg>();

    {
        let shared = Arc::clone(&shared);
        let block_size = Arc::clone(&block_size);
        let gui_tx = gui_tx.clone();
        thread::spawn(move || audio_loop(shared, ctrl_rx, block_size, gui_tx));
    }
    let gui_handle = {
        let shared = Arc::clone(&shared);
        let host = Arc::clone(&host);
        let ctrl_tx = ctrl_tx.clone();
        thread::spawn(move || gui_thread(shared, gui_rx, ctrl_tx, host))
    };

    // Control thread: parse commands and hand everything to the GUI thread, which
    // owns the plugins.
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(cmd) = serde_json::from_str::<HostCommand>(line) else {
            send_event(&HostEvent::Error {
                message: "invalid command".to_string(),
            });
            continue;
        };

        match cmd {
            HostCommand::Load {
                slot,
                path,
                revision,
                state_from,
                values,
            } => {
                if slot >= MAX_SLOTS {
                    send_event(&HostEvent::LoadError {
                        slot,
                        message: "slot out of range".to_string(),
                        revision,
                    });
                } else {
                    let _ = gui_tx.send(GuiMsg::Load {
                        slot,
                        path,
                        revision,
                        state_from,
                        values,
                    });
                }
            }
            HostCommand::Remove { slot, revision } => {
                if slot < MAX_SLOTS {
                    let _ = gui_tx.send(GuiMsg::Remove { slot, revision });
                }
            }
            HostCommand::OpenEditor { slot } => {
                if slot >= MAX_SLOTS {
                    send_event(&HostEvent::EditorError {
                        slot,
                        message: "slot out of range".to_string(),
                    });
                } else {
                    let _ = gui_tx.send(GuiMsg::OpenEditor { slot });
                }
            }
            HostCommand::CloseEditor { slot } => {
                if slot < MAX_SLOTS {
                    let _ = gui_tx.send(GuiMsg::CloseEditor { slot });
                }
            }
            HostCommand::SetParam { slot, index, value } => {
                if slot < MAX_SLOTS {
                    let _ = ctrl_tx.send(CtrlMsg::SetParam { slot, index, value });
                } else {
                    // The audio thread indexes its chain directly; an out-of-range
                    // slot used to panic there and kill the whole host
                    // (SECURITY-AUDIT.md, S-8). Say so instead.
                    send_event(&HostEvent::Error {
                        message: "slot out of range".to_string(),
                    });
                }
            }
            HostCommand::SaveState { slot } => {
                if slot < MAX_SLOTS {
                    let _ = gui_tx.send(GuiMsg::SaveState { slot });
                }
            }
            HostCommand::DumpState { slot, revision } => {
                if slot < MAX_SLOTS {
                    let _ = gui_tx.send(GuiMsg::Dump { slot, revision });
                } else {
                    // Answer anyway: the caller is waiting for this revision.
                    send_event(&HostEvent::State {
                        slot,
                        revision,
                        values: Vec::new(),
                    });
                }
            }
            HostCommand::Quit => {
                let _ = gui_tx.send(GuiMsg::Quit);
                // Wait for the GUI thread: it writes the plugin settings before it
                // returns, and the process ends right after this loop.
                let _ = gui_handle.join();
                break;
            }
        }
    }

    shared.set_host_ready(false);
}

/// Win32 windows for plugin editors, driven by the GUI thread's message pump.
mod editor_window {
    use std::sync::Mutex;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRect, BringWindowToTop, CreateWindowExW, DefWindowProcW, DestroyWindow,
        DispatchMessageW, PeekMessageW, RegisterClassW, SetForegroundWindow, SetWindowPos,
        ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, MSG, PM_REMOVE, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOZORDER, SW_SHOWNORMAL, WINDOW_EX_STYLE, WM_CLOSE, WM_DESTROY, WNDCLASSW,
        WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };

    const CLASS_NAME: &str = "KenkuVstEditor";

    /// Window handle -> slot, so the window procedure can tell the GUI thread
    /// which editor the user closed.
    static WINDOWS: Mutex<Vec<(isize, usize)>> = Mutex::new(Vec::new());
    /// Slots whose window received `WM_CLOSE`; drained by the GUI thread.
    static CLOSE_REQUESTS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    static CLASS_REGISTERED: Mutex<bool> = Mutex::new(false);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_CLOSE => {
                // Do not destroy the window here: the plugin has to be told
                // (effEditClose) first, and only the GUI thread may do that.
                if let Some(slot) = slot_for(hwnd) {
                    CLOSE_REQUESTS
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(slot);
                }
                LRESULT(0)
            }
            WM_DESTROY => LRESULT(0),
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn slot_for(hwnd: HWND) -> Option<usize> {
        let key = hwnd.0 as isize;
        WINDOWS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find_map(|&(window, slot)| (window == key).then_some(slot))
    }

    /// Registers the window class once, only reporting success when Windows
    /// actually accepted it.
    fn ensure_class() -> bool {
        let mut registered = CLASS_REGISTERED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *registered {
            return true;
        }
        unsafe {
            let Ok(instance) = GetModuleHandleW(None) else {
                return false;
            };
            let class_name = wide(CLASS_NAME);
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if RegisterClassW(&wc) != 0 {
                *registered = true;
            }
        }
        *registered
    }

    pub fn create(width: i32, height: i32, title: &str, x: i32, y: i32, slot: usize) -> Option<HWND> {
        if !ensure_class() {
            eprintln!("[vst-host] could not register the editor window class");
            return None;
        }
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let class_name = wide(CLASS_NAME);
            let title = wide(title);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                x,
                y,
                width,
                height,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            WINDOWS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((hwnd.0 as isize, slot));
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            Some(hwnd)
        }
    }

    pub fn destroy(hwnd: HWND) {
        unsafe {
            WINDOWS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|&(window, _)| window != hwnd.0 as isize);
            let _ = DestroyWindow(hwnd);
        }
    }

    /// Resizes the window so its *client* area matches the plugin's editor.
    pub fn resize(hwnd: HWND, width: i32, height: i32) {
        unsafe {
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            };
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
            let (w, h) = match AdjustWindowRect(&mut rect, style, false) {
                Ok(()) => (rect.right - rect.left, rect.bottom - rect.top),
                Err(_) => (width, height),
            };
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                w,
                h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Dispatches everything that is currently queued. Returns true when at least
    /// one message was handled.
    pub fn pump() -> bool {
        let mut any = false;
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
                any = true;
            }
        }
        any
    }

    /// Slots that asked to be closed since the last call.
    pub fn take_close_requests() -> Vec<usize> {
        let mut requests = CLOSE_REQUESTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *requests)
    }
}
