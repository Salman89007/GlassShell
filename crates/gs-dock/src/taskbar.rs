//! Runtime-only Windows taskbar hide/restore and `gs-guard` PID watchdog handshake.
//!
//! Safety guarantees:
//! - Never modifies any file in `C:\Windows` or `System32` or the registry.
//! - Uses `ShowWindow(SW_HIDE / SW_SHOW)` on `Shell_TrayWnd` and `Shell_SecondaryTrayWnd`.
//! - Writes `merged-dock.lock` (PID + process start time + `taskbar_hidden = true`) so the
//!   independent `gs-guard` process detects any crash or `taskkill /f` and restores the
//!   stock Windows taskbar immediately.
//! - `TaskbarGuard` is RAII: dropping it always shows any hidden taskbar and removes the lock.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, LPARAM};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, IsWindowVisible, SW_HIDE, SW_SHOW, ShowWindow,
};
use windows_core::BOOL;

/// File name inside the GlassShell data directory watched by `gs-guard`.
pub const MERGED_DOCK_LOCK: &str = "merged-dock.lock";

/// Written atomically to `merged-dock.lock` while the merged dock has hidden the taskbar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockPidRecord {
    pub pid: u32,
    pub start_time_100ns: u64,
    pub taskbar_hidden: bool,
}

/// RAII guard that hides the Windows taskbar on creation and guarantees restore on `Drop`.
pub struct TaskbarGuard {
    lock_path: PathBuf,
    active: bool,
}

impl TaskbarGuard {
    /// Hides `Shell_TrayWnd` and all `Shell_SecondaryTrayWnd` windows and writes
    /// `merged-dock.lock` so `gs-guard` can recover even on `taskkill /f`.
    pub fn acquire(data_dir: &Path) -> Self {
        let lock_path = data_dir.join(MERGED_DOCK_LOCK);
        let pid = std::process::id();
        let start_time_100ns = process_start_time_100ns(pid).unwrap_or(0);
        let rec = DockPidRecord {
            pid,
            start_time_100ns,
            taskbar_hidden: true,
        };
        let _ = write_lock_atomic(&lock_path, &rec);
        let _ = hide_stock_taskbars();
        Self {
            lock_path,
            active: true,
        }
    }

    /// Re-applies `SW_HIDE` if Explorer recreated or re-showed its taskbar while we run.
    pub fn ensure_hidden(&self) {
        if self.active {
            let _ = hide_stock_taskbars();
        }
    }

    /// Restores the stock Windows taskbar immediately and deletes `merged-dock.lock`.
    pub fn release(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        let _ = show_stock_taskbars();
        let _ = fs::remove_file(&self.lock_path);
    }
}

impl Drop for TaskbarGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Hides all currently visible `Shell_TrayWnd` and `Shell_SecondaryTrayWnd` windows.
pub fn hide_stock_taskbars() -> usize {
    walk_taskbars(false)
}

/// Shows ONLY currently hidden `Shell_TrayWnd` and `Shell_SecondaryTrayWnd` windows.
pub fn show_stock_taskbars() -> usize {
    walk_taskbars(true)
}

struct WalkCtx {
    want_visible: bool,
    changed: usize,
}

fn walk_taskbars(want_visible: bool) -> usize {
    let mut ctx = WalkCtx {
        want_visible,
        changed: 0,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_cb),
            LPARAM(&mut ctx as *mut WalkCtx as isize),
        );
    }
    ctx.changed
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = unsafe { &mut *(lparam.0 as *mut WalkCtx) };
    let class = window_class(hwnd);
    if class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd" {
        let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
        if ctx.want_visible && !visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            ctx.changed += 1;
        } else if !ctx.want_visible && visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            ctx.changed += 1;
        }
    }
    BOOL(1)
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

pub fn process_start_time_100ns(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        Some(((c.dwHighDateTime as u64) << 32) | (c.dwLowDateTime as u64))
    }
}

fn write_lock_atomic(path: &Path, rec: &DockPidRecord) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("lock.tmp");
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_pid_record_round_trips_and_self_has_start_time() {
        let dir = std::env::temp_dir().join(format!("gs-dock-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(MERGED_DOCK_LOCK);

        let rec = DockPidRecord {
            pid: std::process::id(),
            start_time_100ns: process_start_time_100ns(std::process::id()).unwrap(),
            taskbar_hidden: true,
        };
        assert!(rec.start_time_100ns > 0);
        write_lock_atomic(&path, &rec).unwrap();
        let back: DockPidRecord =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back, rec);

        let _ = fs::remove_dir_all(&dir);
    }
}
