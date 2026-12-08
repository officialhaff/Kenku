pub mod audio;
pub mod ipc;
pub mod routing;
pub mod titlebar;
pub mod tray;
pub mod window_fade;
pub mod window_hook;
pub mod app_settings;
pub mod autostart;
pub mod hotkey_text;

use std::sync::atomic::Ordering;
use std::time::Instant;

use parking_lot::Mutex;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tauri::{Manager, WindowEvent};

use audio::AudioEngine;

#[derive(serde::Serialize)]
pub struct SystemStats {
    pub cpu_percent: f32,
    pub memory_mb: f64,
    pub host_cpu_percent: f32,
    pub host_memory_mb: f64,
}

struct StatsState {
    sys: Mutex<StatsInner>,
}

struct StatsInner {
    sys: System,
    last_refresh: Option<Instant>,
    cpu_percent: f32,
    memory_mb: f64,
    host_cpu_percent: f32,
    host_memory_mb: f64,
}

impl StatsInner {
    /// CPU usage needs two samples at least `MINIMUM_CPU_UPDATE_INTERVAL` apart.
    fn refresh(&mut self, host_pid: Option<u32>) {
        let now = Instant::now();
        if let Some(last) = self.last_refresh {
            if now.duration_since(last) < sysinfo::MINIMUM_CPU_UPDATE_INTERVAL {
                return;
            }
        }
        self.last_refresh = Some(now);

        // Refreshing *every* process takes tens of milliseconds on Windows and
        // used to freeze the UI once a second. Only the two processes that are
        // actually displayed are refreshed.
        let mut pids: Vec<Pid> = Vec::with_capacity(2);
        let main_pid = sysinfo::get_current_pid().ok();
        if let Some(pid) = main_pid {
            pids.push(pid);
        }
        if let Some(pid) = host_pid {
            pids.push(Pid::from_u32(pid));
        }

        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );

        if let Some(pid) = main_pid {
            if let Some(process) = self.sys.process(pid) {
                self.cpu_percent = process.cpu_usage();
                self.memory_mb = process.memory() as f64 / 1_048_576.0;
            }
        }
        if let Some(pid) = host_pid {
            if let Some(process) = self.sys.process(Pid::from_u32(pid)) {
                self.host_cpu_percent = process.cpu_usage();
                self.host_memory_mb = process.memory() as f64 / 1_048_576.0;
            } else {
                self.host_cpu_percent = 0.0;
                self.host_memory_mb = 0.0;
            }
        } else {
            self.host_cpu_percent = 0.0;
            self.host_memory_mb = 0.0;
        }
    }
}

#[tauri::command]
fn system_stats(
    state: tauri::State<'_, StatsState>,
    engine: tauri::State<'_, AudioEngine>,
) -> SystemStats {
    let mut inner = state.sys.lock();
    inner.refresh(engine.vst_host_pid());
    SystemStats {
        cpu_percent: inner.cpu_percent,
        memory_mb: inner.memory_mb,
        host_cpu_percent: inner.host_cpu_percent,
        host_memory_mb: inner.host_memory_mb,
    }
}

/// The window may only be hidden when there is a tray icon to bring it back:
/// `tray::Tray` is managed exactly when the icon was created successfully.
fn tray_ready(window: &tauri::Window) -> bool {
    window.app_handle().try_state::<tray::Tray>().is_some()
}

// --- Sound panel -------------------------------------------------------------
//
// The panel is a separate program (`kenku-soundboard.exe`, see
// `src/bin/soundboard.rs`). This side only has to start it, bring it forward and
// give it the routing - the two windows are tabs of one product, but two
// processes on purpose.

/// The running panel process, if it was started from here.
///
/// Kept so the "Soundboard" tab starts it once and afterwards only pokes it: a
/// second copy would compete for the cable's stream (and could not register the
/// same global hotkeys later).
#[derive(Default)]
pub struct SoundboardProcess(Mutex<Option<std::process::Child>>);

fn ensure_soundboard(state: &SoundboardProcess) -> Result<(), String> {
    let mut slot = state.0.lock();
    if let Some(child) = slot.as_mut() {
        match child.try_wait() {
            // Still running - just poke it.
            Ok(None) => return Ok(()),
            // Exited or was killed: start a fresh one below.
            _ => *slot = None,
        }
    }

    let name = ipc::soundboard_exe();
    let exe = ipc::sibling_binary(name).ok_or_else(|| {
        format!("{name} is missing next to kenku.exe - build it with `cargo build --bins` (or `npm run dev`)")
    })?;
    let child = std::process::Command::new(&exe)
        .spawn()
        .map_err(|err| format!("{}: {err}", exe.display()))?;
    // Same lifetime rule as the VST host: if this process dies, the panel goes
    // with it, so a killed app never leaves an orphan holding the cable.
    audio::host::kill_child_on_exit(child.id());
    *slot = Some(child);
    Ok(())
}

/// True while a panel process started by this app is still alive.
fn panel_running(app: &tauri::AppHandle) -> bool {
    let Some(state) = app.try_state::<SoundboardProcess>() else {
        return false;
    };
    let mut slot = state.0.lock();
    slot.as_mut()
        .map(|child| matches!(child.try_wait(), Ok(None)))
        .unwrap_or(false)
}

/// The "Soundboard" tab: start the panel if needed, bring it forward, step aside.
#[tauri::command]
fn open_soundboard(app: tauri::AppHandle) -> Result<(), String> {
    show_soundboard(&app)
}

/// Brings the panel window up - what the `Soundboard` tab and the tray's
/// `Soundboard` entry both do. The panel hides itself and this window whenever the
/// user switches back, so this is also the "show that tab" half of the pair.
pub fn show_soundboard(app: &tauri::AppHandle) -> Result<(), String> {
    ensure_soundboard(&app.state::<SoundboardProcess>())?;
    ipc::fire(ipc::SHOW_SOUNDBOARD);
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    Ok(())
}

/// Mirrors the routing into `%LOCALAPPDATA%\kenku\routing.json`, which is how the
/// panel (a different process) learns which cable and monitor the DSP window is
/// using. Called from `savePrefs()` in `src/main.js`.
#[tauri::command]
fn save_routing(
    input: String,
    monitor: String,
    cable: String,
    monitor_on: bool,
) -> Result<(), String> {
    routing::Routing {
        input,
        monitor,
        cable,
        monitor_on,
    }
    .save()
}

/// Name of the per-user mutex that makes this a single-instance application.
///
/// `Local\` keeps it inside the session, so two Windows users never block each
/// other.
const INSTANCE_MUTEX: &str = "Local\\kenku-single-instance";

/// True when this process is the only `kenku.exe` in the session.
///
/// A named mutex is the cheapest reliable answer on Windows: the second process
/// sees `ERROR_ALREADY_EXISTS`, tells the running instance to come forward
/// (`ipc::SECOND_INSTANCE`) and exits. Two instances used to fight over the audio
/// devices, spawn two panels and overwrite each other's `settings.json`
/// (SECURITY-AUDIT.md, S-12).
fn claim_single_instance() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows::Win32::System::Threading::CreateMutexW;

    let name: Vec<u16> = INSTANCE_MUTEX
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    match unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) } {
        // The handle is leaked on purpose: the mutex has to live exactly as long as
        // this process, and closing it would let the next launch in.
        Ok(_handle) => (unsafe { GetLastError() }) != ERROR_ALREADY_EXISTS,
        // No mutex at all (an unusual token, say): behave like a normal start
        // instead of refusing to run.
        Err(_) => true,
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // A second copy would fight over the audio devices and rewrite the same files.
    // It only pokes the running instance, which then does what a fresh start does.
    if !claim_single_instance() {
        ipc::fire(ipc::SECOND_INSTANCE);
        return;
    }

    let mut sys = System::new();
    // Warm up the CPU counters so the first reading is meaningful.
    let pids: Vec<Pid> = sysinfo::get_current_pid().into_iter().collect();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().with_cpu().with_memory(),
    );

    tauri::Builder::default()
        .manage(AudioEngine::new())
        .manage(app_settings::Settings::new("dsp"))
        .manage(tray::QuitRequested::default())
        .manage(SoundboardProcess::default())
        .manage(StatsState {
            sys: Mutex::new(StatsInner {
                sys,
                last_refresh: Some(Instant::now()),
                cpu_percent: 0.0,
                memory_mb: 0.0,
                host_cpu_percent: 0.0,
                host_memory_mb: 0.0,
            }),
        })
        .setup(|app| {
            match tray::setup(app) {
                // Windows minimizes before Tao tells us about it, so the command
                // has to be intercepted for the window to fade out instead.
                Ok(()) => {
                    if let Err(err) = window_hook::install(app.handle()) {
                        eprintln!("minimize hook unavailable: {err}");
                    }
                }
                // Without a tray icon a hidden window could never be brought
                // back, so `tray_ready` keeps the window closing normally.
                Err(err) => eprintln!("tray icon unavailable: {err}"),
            }

            // The panel's "DSP" tab fires this; bringing the window back is the
            // same thing the tray icon does, fade included.
            let handle = app.handle().clone();
            ipc::listen(ipc::SHOW_MAIN, move || tray::show_window(&handle));

            // A second launch of `kenku.exe` fires this and exits (see
            // `claim_single_instance`). The running instance then does what a fresh
            // start does - bring the panel up - and falls back to its own window if
            // the panel cannot start.
            let handle = app.handle().clone();
            ipc::listen(ipc::SECOND_INSTANCE, move || {
                if let Err(err) = show_soundboard(&handle) {
                    eprintln!("[app] second instance: {err}");
                    tray::show_window(&handle);
                }
            });

            // The window is created hidden: paint it with the colour the saved theme
            // gives `html` before it can appear, because the config's
            // `backgroundColor` is only the dark default.
            app_settings::paint_window_background(app.handle());

            // The colour scheme and the extra bindings live in one file both windows
            // read; this re-reads it when the panel writes it and tells the page.
            // The tray's startup tick follows the same signal: the General tab's
            // switch and the menu entry are two views of one registry value.
            app_settings::watch(app.handle(), |handle| {
                tray::sync_autostart(handle);
                // The menu says "Start with Windows" or "Автозагрузка" depending on
                // the language the file was just re-read in.
                tray::retranslate(handle);
                // A new theme repaints the window's own background as well.
                app_settings::paint_window_background(handle);
            });

            // The panel is what most people open the app for, so it comes up first
            // and this window stays hidden (its config says `visible: false`); the
            // tray or the panel's own "DSP" tab brings it back. `Ready` below decides
            // what happens if the panel cannot start.
            match ensure_soundboard(&app.state::<SoundboardProcess>()) {
                Ok(()) => {
                    ipc::fire(ipc::SHOW_SOUNDBOARD);
                }
                Err(err) => eprintln!("[app] soundboard did not start: {err}"),
            }
            Ok(())
        })
        .on_window_event(|window, event| match event {
            // Closing the window only hides it: the app keeps running in the
            // tray, and the audio pipeline with it. The page fades itself out
            // first, so the window does not just disappear.
            WindowEvent::CloseRequested { api, .. } => {
                let quitting = window
                    .app_handle()
                    .try_state::<tray::QuitRequested>()
                    .map(|state| state.0.load(Ordering::SeqCst))
                    .unwrap_or(true);
                if !quitting && tray_ready(window) {
                    api.prevent_close();
                    window_fade::hide(window);
                }
            }
            // Windows reports a 0x0 client area while the window is minimized.
            // That is the moment to drop it from the taskbar; the tray icon
            // stays. Windows has already played its own minimize animation, so
            // the window goes at once - but the page keeps its faded-out state
            // and the tray fades it back in.
            WindowEvent::Resized(size)
                if size.width == 0
                    && size.height == 0
                    && window.is_visible().unwrap_or(true) =>
            {
                window_fade::hide_now(window);
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            audio::list_devices,
            audio::start,
            audio::stop,
            audio::set_dsp_enabled,
            audio::load_dsp,
            audio::remove_dsp,
            audio::move_dsp,
            audio::set_dsp_param,
            audio::dsp_status,
            audio::set_monitor,
            audio::set_monitor_gain,
            audio::load_vst,
            audio::remove_vst,
            audio::move_vst,
            audio::open_vst_editor,
            audio::close_vst_editor,
            audio::vst_status,
            audio::audio_stats,
            audio::start_mic_monitor,
            audio::stop_mic_monitor,
            audio::mic_level,
            audio::pick_folder,
            audio::scan_vst_folder,
            audio::list_presets,
            audio::save_preset,
            audio::load_preset,
            audio::delete_preset,
            system_stats,
            // The window's own title bar (`src/titlebar.rs`).
            titlebar::window_minimize,
            titlebar::window_close,
            titlebar::window_toggle_maximize,
            titlebar::window_is_maximized,
            titlebar::window_start_drag,
            titlebar::window_snap_overlay,
            open_soundboard,
            save_routing,
            app_settings::app_settings_snapshot,
            app_settings::set_app_appearance,
            app_settings::set_app_language,
            app_settings::set_app_autostart,
            app_settings::save_app_preset,
            app_settings::apply_app_preset,
            app_settings::delete_app_preset,
            app_settings::pick_wallpaper,
            app_settings::clear_wallpaper,
            app_settings::app_wallpaper,
        ])
        .build(tauri::generate_context!())
        .expect("error while building the tauri application")
        .run(|handle, event| match event {
            // `Ready` fires once the event loop runs, i.e. after `setup` and after the
            // panel was spawned - the first moment "did it start?" can be answered.
            tauri::RunEvent::Ready => {
                // The panel is the window people open the app for; this one stays
                // hidden. The config creates it hidden, and the tray or the panel's
                // `DSP` tab brings it back - maximized on that first show.
                if !panel_running(handle) {
                    // No panel (missing binary, failed spawn): without this the app
                    // would start completely invisible. `show` waits for the page to
                    // paint, so the window cannot flash white on its way up either.
                    if let Some(window) = handle.get_webview_window("main") {
                        window_fade::show(&window);
                    }
                }
            }
            // The VST host owns the plugin instances (and their settings), and it
            // is a child process: give it a chance to write everything to disk
            // before the app goes away.
            tauri::RunEvent::Exit => {
                if let Some(engine) = handle.try_state::<AudioEngine>() {
                    engine.shutdown_vst_host();
                }
            }
            _ => {}
        });
}
