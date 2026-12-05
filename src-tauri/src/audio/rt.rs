//! Windows real-time scheduling helpers.
//!
//! Audio work only stays glitch free when the threads that move samples are
//! scheduled ahead of ordinary application work. MMCSS ("Multimedia Class
//! Scheduler Service") with the `Pro Audio` task is the mechanism Windows audio
//! applications use for this; we register our audio threads with it and fall
//! back to plain thread priorities when MMCSS is unavailable (e.g. the service
//! is disabled).

use windows::core::PCWSTR;
use windows::Win32::System::Threading::{
    AvSetMmThreadCharacteristicsW, AvSetMmThreadPriority, GetCurrentProcess, GetCurrentThread,
    SetPriorityClass, SetThreadPriority, ABOVE_NORMAL_PRIORITY_CLASS, AVRT_PRIORITY_CRITICAL,
    THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Registers the calling thread with the MMCSS `Pro Audio` task.
///
/// Registering is permanent for the lifetime of the thread (the returned handle
/// is never reverted), which is what long-lived audio threads want.
pub fn enter_pro_audio() {
    let name = wide("Pro Audio");
    let mut task_index: u32 = 0;
    unsafe {
        match AvSetMmThreadCharacteristicsW(PCWSTR(name.as_ptr()), &mut task_index) {
            Ok(handle) => {
                let _ = AvSetMmThreadPriority(handle, AVRT_PRIORITY_CRITICAL);
            }
            Err(_) => {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
        }
    }
}

/// Raises the priority of the calling thread without using MMCSS.
pub fn boost_current_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// Lowers the priority of the calling thread (plugin editors, scanning, ...).
pub fn lower_current_thread() {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Raises the priority class of the current process so its audio threads are
/// scheduled ahead of normal application work.
pub fn boost_current_process() {
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }
}
