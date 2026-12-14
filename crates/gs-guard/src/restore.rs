//! Kill-switch restoration engine ("Restore Windows").
//!
//! Runtime-only: never touches `C:\Windows` or System32.
//! Order of operations:
//! 1. Ask rustyfiles' `--dock` process to stop cleanly via its named pipe (`stop`).
//!    If it still answers `ping` after a short wait, terminate hung `rustyfiles.exe`
//!    processes as a fallback.
//! 2. Show Windows' stock taskbar (`Shell_TrayWnd` and any `Shell_SecondaryTrayWnd`)
//!    ONLY if currently hidden (`!IsWindowVisible`).
//! 3. Restore any saved dock settings backup (`dock-backup.json`, used by Phase 1C).
//! 4. Start `explorer.exe` if no `explorer.exe` process is running.

use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, IsWindowVisible, SW_SHOW, ShowWindow,
};
use windows_core::BOOL;

use crate::config::DataPaths;
use crate::logger::Logger;

/// Upstream dock single-instance group name (must match `rf-app/src/dock/control.rs`).
pub const DOCK_PIPE_APP: &str = "rustyfiles-dock";

/// Summary returned by [`restore_windows`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestoreReport {
    pub dock_was_running: bool,
    pub dock_stopped_via_pipe: bool,
    pub dock_killed_fallback: usize,
    pub taskbars_checked: usize,
    pub taskbars_shown: usize,
    pub dock_settings_restored: bool,
    pub explorer_was_running: bool,
    pub explorer_started: bool,
    pub errors: Vec<String>,
}

/// Backup format written before applying the Win12 dock preset (Phase 1C).
/// Stored in `dock-backup.json` so Restore Windows can put the original file back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockSettingsBackup {
    /// Path to rustyfiles' `settings.toml` (or `settings.json`) that was modified.
    pub target_path: String,
    /// Original file contents before GlassShell applied its preset.
    pub original_contents: String,
}

/// Runs the full "Restore Windows" kill switch.
pub fn restore_windows(paths: &DataPaths, logger: Option<&Logger>) -> RestoreReport {
    let mut report = RestoreReport::default();
    if let Some(log) = logger {
        log.info("Restore Windows triggered");
    }

    // 1. Stop rustyfiles --dock via its control pipe first.
    if rf_win::single_instance::send_to(DOCK_PIPE_APP, "ping") {
        report.dock_was_running = true;
        let _ = rf_win::single_instance::send_to(DOCK_PIPE_APP, "stop");

        // Wait up to 1.2s for a clean exit before falling back to process termination.
        let mut stopped = false;
        for _ in 0..12 {
            thread::sleep(Duration::from_millis(100));
            if !rf_win::single_instance::send_to(DOCK_PIPE_APP, "ping") {
                stopped = true;
                break;
            }
        }
        if stopped {
            report.dock_stopped_via_pipe = true;
            if let Some(log) = logger {
                log.info("Dock stopped cleanly via control pipe");
            }
        } else {
            // Only reached if the dock ignored `stop` and is still answering `ping`.
            // Skip both our own PID and any live guard PID (since unified GlassShell.exe runs
            // both the guard and the dock under the same executable name).
            let guard_pid = crate::safety::read_lock(&paths.lock_file)
                .filter(|lock| process_start_time_100ns(lock.pid) == Some(lock.start_time_100ns))
                .map(|lock| lock.pid);
            let mut killed = terminate_processes_by_name("GlassShell.exe", guard_pid, logger);
            killed += terminate_processes_by_name("rustyfiles.exe", guard_pid, logger);
            report.dock_killed_fallback = killed;
            if let Some(log) = logger {
                log.warn(&format!(
                    "Dock did not exit on pipe stop; terminated {} fallback process(es)",
                    report.dock_killed_fallback
                ));
            }
        }
    }

    // 2. Show Windows' stock taskbar windows ONLY if currently hidden.
    let (checked, shown) = show_hidden_taskbars(logger);
    report.taskbars_checked = checked;
    report.taskbars_shown = shown;
    let _ = fs::remove_file(paths.root.join(crate::dock_watchdog::MERGED_DOCK_LOCK));

    // 3. Put back saved dock settings backup if present.
    match restore_dock_settings_backup(&paths.dock_backup_file) {
        Ok(true) => {
            report.dock_settings_restored = true;
            if let Some(log) = logger {
                log.info("Restored saved dock settings backup");
            }
        }
        Ok(false) => {}
        Err(e) => {
            let msg = format!("failed to restore dock settings backup: {e}");
            if let Some(log) = logger {
                log.error(&msg);
            }
            report.errors.push(msg);
        }
    }

    // 4. Ensure explorer.exe is running.
    if is_process_running("explorer.exe") {
        report.explorer_was_running = true;
    } else {
        match Command::new("explorer.exe").spawn() {
            Ok(_) => {
                report.explorer_started = true;
                if let Some(log) = logger {
                    log.info("explorer.exe was not running; started explorer.exe");
                }
            }
            Err(e) => {
                let msg = format!("failed to start explorer.exe: {e}");
                if let Some(log) = logger {
                    log.error(&msg);
                }
                report.errors.push(msg);
            }
        }
    }

    report
}

/// Restores `dock-backup.json` to its original target file and removes the backup.
/// Returns `Ok(true)` if a backup existed and was restored, `Ok(false)` if none existed.
pub fn restore_dock_settings_backup(backup_file: &Path) -> std::io::Result<bool> {
    if !backup_file.exists() {
        return Ok(false);
    }
    let text = fs::read_to_string(backup_file)?;
    let backup: DockSettingsBackup = serde_json::from_str(&text)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let target = Path::new(&backup.target_path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = target.with_extension("restore.tmp");
    fs::write(&tmp, backup.original_contents.as_bytes())?;
    if target.exists() {
        let _ = fs::remove_file(target);
    }
    fs::rename(&tmp, target)?;
    let _ = fs::remove_file(backup_file);
    Ok(true)
}

/// Returns the process creation time in 100-nanosecond intervals (Windows FILETIME)
/// for `pid`, or `None` if the process does not exist or cannot be queried.
pub fn process_start_time_100ns(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(handle);
        if !ok {
            return None;
        }
        Some(((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64))
    }
}

/// Returns `true` if any running process matches `exe_name` (case-insensitive).
pub fn is_process_running(exe_name: &str) -> bool {
    !find_pids_by_name(exe_name).is_empty()
}

fn find_pids_by_name(exe_name: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if name.eq_ignore_ascii_case(exe_name) {
                    pids.push(entry.th32ProcessID);
                }
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    pids
}

fn terminate_processes_by_name(
    exe_name: &str,
    skip_pid: Option<u32>,
    logger: Option<&Logger>,
) -> usize {
    let self_pid = std::process::id();
    let mut killed = 0;
    for pid in find_pids_by_name(exe_name) {
        if pid == self_pid || skip_pid == Some(pid) {
            continue;
        }
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                if TerminateProcess(handle, 1).is_ok() {
                    killed += 1;
                    if let Some(log) = logger {
                        log.warn(&format!("Terminated hung {exe_name} (pid={pid})"));
                    }
                }
                let _ = CloseHandle(handle);
            }
        }
    }
    killed
}

struct TaskbarWalk<'a> {
    checked: usize,
    shown: usize,
    logger: Option<&'a Logger>,
}

/// Enumerates top-level windows and calls `SW_SHOW` on `Shell_TrayWnd` and
/// `Shell_SecondaryTrayWnd` ONLY if they are currently hidden.
fn show_hidden_taskbars(logger: Option<&Logger>) -> (usize, usize) {
    let mut state = TaskbarWalk {
        checked: 0,
        shown: 0,
        logger,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_taskbar_cb),
            LPARAM(&mut state as *mut TaskbarWalk as isize),
        );
    }
    (state.checked, state.shown)
}

unsafe extern "system" fn enum_taskbar_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = unsafe { &mut *(lparam.0 as *mut TaskbarWalk) };
    let class = window_class_name(hwnd);
    if class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd" {
        state.checked += 1;
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        if !visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            state.shown += 1;
            if let Some(log) = state.logger {
                log.window_event("INFO", hwnd.0 as isize, &class, "was hidden; called SW_SHOW");
            }
        }
    }
    BOOL(1)
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_process_has_nonzero_start_time() {
        let st = process_start_time_100ns(std::process::id());
        assert!(st.is_some_and(|t| t > 0));
    }

    #[test]
    fn dock_settings_backup_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "gs-guard-restore-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("settings.toml");
        let backup_file = dir.join("dock-backup.json");

        // No backup yet → Ok(false).
        assert!(!restore_dock_settings_backup(&backup_file).unwrap());

        // Write modified target and a backup of the original.
        fs::write(&target, "dock_corner_radius = 20\n").unwrap();
        let backup = DockSettingsBackup {
            target_path: target.to_string_lossy().into_owned(),
            original_contents: "dock_corner_radius = 8\n".to_string(),
        };
        crate::config::write_json_atomic(&backup_file, &backup).unwrap();

        // Restore should put original back and delete the backup file.
        assert!(restore_dock_settings_backup(&backup_file).unwrap());
        assert_eq!(fs::read_to_string(&target).unwrap(), "dock_corner_radius = 8\n");
        assert!(!backup_file.exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
