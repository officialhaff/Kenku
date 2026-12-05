pub mod audio;

use std::time::Instant;

use parking_lot::Mutex;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use tauri::Manager;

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

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut sys = System::new();
    // Warm up the CPU counters so the first reading is meaningful.
    let pids: Vec<Pid> = sysinfo::get_current_pid().into_iter().collect();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::nothing().with_cpu().with_memory(),
    );

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AudioEngine::new())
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
        .invoke_handler(tauri::generate_handler![
            audio::list_devices,
            audio::start,
            audio::stop,
            audio::set_pitch,
            audio::set_denoise,
            audio::set_monitor,
            audio::load_vst,
            audio::remove_vst,
            audio::move_vst,
            audio::open_vst_editor,
            audio::close_vst_editor,
            audio::vst_status,
            audio::audio_stats,
            audio::pick_folder,
            audio::scan_vst_folder,
            system_stats,
        ])
        .build(tauri::generate_context!())
        .expect("error while building the tauri application")
        .run(|handle, event| {
            // The VST host owns the plugin instances (and their settings), and it
            // is a child process: give it a chance to write everything to disk
            // before the app goes away.
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(engine) = handle.try_state::<AudioEngine>() {
                    engine.shutdown_vst_host();
                }
            }
        });
}
