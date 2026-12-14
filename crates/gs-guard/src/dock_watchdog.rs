//! Independent crash watchdog for the merged GlassShell dock (`gs-dock`).
//!
//! Why this lives in `gs-guard` (a separate OS process from `rustyfiles --dock`):
//! If `rustyfiles --dock` crashes or is hard-killed (`taskkill /f`) while it has hidden
//! Windows' stock taskbar (`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`), in-process
//! drop/panic handlers cannot run. `gs-guard` watches `merged-dock.lock` every 500 ms
//! and immediately calls `restore_windows()` the moment the dock process disappears,
//! guaranteeing the taskbar NEVER stays hidden after a crash.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde::Deserialize;

use crate::config::DataPaths;
use crate::logger::append_emergency_line;
use crate::restore::{process_start_time_100ns, restore_windows};

/// Matches `gs_dock::taskbar::MERGED_DOCK_LOCK`.
pub const MERGED_DOCK_LOCK: &str = "merged-dock.lock";
const POLL_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DockPidRecord {
    pub pid: u32,
    pub start_time_100ns: u64,
    pub taskbar_hidden: bool,
}

/// Pure decision rule: returns `true` when the dock had hidden the taskbar AND
/// its exact `(pid, start_time_100ns)` is no longer running (dead or PID recycled).
pub fn should_recover_taskbar(
    record: &DockPidRecord,
    live_start_time: Option<u64>,
) -> bool {
    if !record.taskbar_hidden {
        return false;
    }
    match live_start_time {
        Some(st) if st == record.start_time_100ns => false,
        _ => true,
    }
}

pub fn read_dock_lock(path: &Path) -> Option<DockPidRecord> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Background watchdog thread owned by `gs-guard`; stops cleanly on `Drop`.
pub struct DockWatchdog {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DockWatchdog {
    pub fn start(paths: DataPaths) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let handle = thread::Builder::new()
            .name("gs-dock-watchdog".into())
            .spawn(move || {
                let lock_path = paths.root.join(MERGED_DOCK_LOCK);
                while !stop_bg.load(Ordering::Relaxed) {
                    if let Some(rec) = read_dock_lock(&lock_path) {
                        let live = process_start_time_100ns(rec.pid);
                        if should_recover_taskbar(&rec, live) {
                            append_emergency_line(
                                &paths.log_file,
                                "WARN",
                                &format!(
                                    "Merged dock (pid={}) exited unexpectedly while taskbar was hidden; restoring Windows taskbar",
                                    rec.pid
                                ),
                            );
                            let _ = restore_windows(&paths, None);
                            let _ = fs::remove_file(&lock_path);
                        }
                    }
                    thread::sleep(POLL_INTERVAL);
                }
            })
            .ok();
        Self { stop, handle }
    }
}

impl Drop for DockWatchdog {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_recovers_on_dead_or_recycled_pid_and_stays_quiet_when_alive() {
        let rec = DockPidRecord {
            pid: 4242,
            start_time_100ns: 987654,
            taskbar_hidden: true,
        };
        assert!(!should_recover_taskbar(&rec, Some(987654)), "alive dock -> do nothing");
        assert!(should_recover_taskbar(&rec, None), "dead dock -> must restore taskbar");
        assert!(should_recover_taskbar(&rec, Some(111111)), "recycled PID -> must restore taskbar");

        let not_hidden = DockPidRecord {
            taskbar_hidden: false,
            ..rec
        };
        assert!(!should_recover_taskbar(&not_hidden, None));
    }
}
