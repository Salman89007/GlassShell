//! Single-instance lock (PID + process start time) and crash watchdog.
//!
//! Pure Rust: the OS check ("is this PID alive, and what is its start time?")
//! is passed in as a closure so every edge case (alive, dead, recycled PID,
//! 3 crashes within 60 s) is unit tested without touching Windows.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::{DataPaths, write_json_atomic};

/// Trip safe mode if this many unclean exits happen within `CRASH_WINDOW_SECS`.
pub const MAX_CRASHES_IN_WINDOW: usize = 3;
pub const CRASH_WINDOW_SECS: u64 = 60;

/// Stored in `running.lock` while `gs-guard` is alive.
/// Storing `start_time_100ns` alongside `pid` catches Windows PID reuse:
/// if the old process died and Windows gave the same PID to a new process,
/// the start times will not match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockInfo {
    pub pid: u32,
    pub start_time_100ns: u64,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct CrashLog {
    timestamps: Vec<u64>,
}

/// Result of checking `running.lock` and `crashes.json` at startup.
#[derive(Debug, PartialEq, Eq)]
pub enum StartupOutcome {
    /// Safe to start; lock file has been written.
    Proceed,
    /// Another live `gs-guard` instance already owns the lock.
    AlreadyRunning(u32),
    /// Too many unclean exits in the recent window — caller must restore and exit.
    SafeModeTripped { crashes_in_window: usize },
}

/// RAII guard that removes `running.lock` when dropped (like a C++ destructor).
pub struct LockGuard {
    lock_file: PathBuf,
}

impl LockGuard {
    pub fn new(lock_file: PathBuf) -> Self {
        Self { lock_file }
    }

    pub fn release_now(&self) {
        let _ = fs::remove_file(&self.lock_file);
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.lock_file);
    }
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Reads `running.lock` if present and valid.
pub fn read_lock(path: &Path) -> Option<LockInfo> {
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Counts recent crashes currently recorded in `crashes.json`.
pub fn recent_crash_count(path: &Path, now_secs: u64) -> usize {
    let Ok(text) = fs::read_to_string(path) else {
        return 0;
    };
    let Ok(log) = serde_json::from_str::<CrashLog>(&text) else {
        return 0;
    };
    log.timestamps
        .into_iter()
        .filter(|&ts| now_secs.saturating_sub(ts) <= CRASH_WINDOW_SECS)
        .count()
}

/// Evaluates startup safety:
/// 1. If `running.lock` exists:
///    - Calls `probe_pid(lock.pid)` to get the live process's start time.
///    - If it matches `lock.start_time_100ns`, another instance is alive → `AlreadyRunning`.
///    - Otherwise the previous instance exited uncleanly (crash / hard kill) → record crash.
/// 2. If recorded crashes within `CRASH_WINDOW_SECS` reach `MAX_CRASHES_IN_WINDOW`:
///    - Remove stale lock and return `SafeModeTripped`.
/// 3. Otherwise write our new `LockInfo` and return `Proceed`.
pub fn evaluate_startup<F>(
    paths: &DataPaths,
    self_lock: LockInfo,
    now_secs: u64,
    probe_pid: F,
) -> io::Result<(StartupOutcome, Option<LockGuard>)>
where
    F: Fn(u32) -> Option<u64>,
{
    paths.ensure_dir()?;

    if let Some(prev) = read_lock(&paths.lock_file) {
        let still_same_process =
            probe_pid(prev.pid).is_some_and(|st| st == prev.start_time_100ns);
        if still_same_process {
            return Ok((StartupOutcome::AlreadyRunning(prev.pid), None));
        }

        // Previous instance died without removing its lock → record unclean exit.
        let count = record_crash(&paths.crashes_file, now_secs)?;
        let _ = fs::remove_file(&paths.lock_file);
        if count >= MAX_CRASHES_IN_WINDOW {
            return Ok((
                StartupOutcome::SafeModeTripped {
                    crashes_in_window: count,
                },
                None,
            ));
        }
    }

    write_json_atomic(&paths.lock_file, &self_lock)?;
    Ok((StartupOutcome::Proceed, Some(LockGuard::new(paths.lock_file.clone()))))
}

fn record_crash(crashes_file: &Path, now_secs: u64) -> io::Result<usize> {
    let mut log = fs::read_to_string(crashes_file)
        .ok()
        .and_then(|s| serde_json::from_str::<CrashLog>(&s).ok())
        .unwrap_or_default();

    log.timestamps
        .retain(|&ts| now_secs.saturating_sub(ts) <= CRASH_WINDOW_SECS);
    log.timestamps.push(now_secs);
    let count = log.timestamps.len();
    write_json_atomic(crashes_file, &log)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(name: &str) -> DataPaths {
        let dir = std::env::temp_dir().join(format!(
            "gs-guard-safety-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        DataPaths::from_root(dir)
    }

    #[test]
    fn clean_start_writes_lock_and_drop_removes_it() {
        let paths = test_paths("clean");
        let me = LockInfo {
            pid: 100,
            start_time_100ns: 999,
        };
        let (outcome, guard) = evaluate_startup(&paths, me.clone(), 1000, |_| None).unwrap();
        assert_eq!(outcome, StartupOutcome::Proceed);
        assert_eq!(read_lock(&paths.lock_file), Some(me));

        drop(guard);
        assert!(!paths.lock_file.exists());
        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn live_matching_pid_blocks_second_instance() {
        let paths = test_paths("already");
        let first = LockInfo {
            pid: 200,
            start_time_100ns: 5555,
        };
        let (_, _guard) = evaluate_startup(&paths, first, 1000, |_| None).unwrap();

        let second = LockInfo {
            pid: 201,
            start_time_100ns: 6666,
        };
        let (outcome, guard2) = evaluate_startup(&paths, second, 1005, |pid| {
            if pid == 200 { Some(5555) } else { None }
        })
        .unwrap();
        assert_eq!(outcome, StartupOutcome::AlreadyRunning(200));
        assert!(guard2.is_none());

        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn recycled_pid_with_different_start_time_counts_as_unclean_exit() {
        let paths = test_paths("recycled");
        let old = LockInfo {
            pid: 300,
            start_time_100ns: 1111,
        };
        write_json_atomic(&paths.lock_file, &old).unwrap();

        // PID 300 exists, but its start time is 2222 (a different, newer process).
        let me = LockInfo {
            pid: 301,
            start_time_100ns: 3333,
        };
        let (outcome, _guard) = evaluate_startup(&paths, me, 2000, |pid| {
            if pid == 300 { Some(2222) } else { None }
        })
        .unwrap();
        assert_eq!(outcome, StartupOutcome::Proceed);
        assert_eq!(recent_crash_count(&paths.crashes_file, 2000), 1);

        let _ = fs::remove_dir_all(&paths.root);
    }

    #[test]
    fn three_unclean_exits_within_60s_trips_safe_mode() {
        let paths = test_paths("safemode");
        for i in 0..3u64 {
            let stale = LockInfo {
                pid: 400 + i as u32,
                start_time_100ns: 100 + i,
            };
            write_json_atomic(&paths.lock_file, &stale).unwrap();

            let me = LockInfo {
                pid: 500 + i as u32,
                start_time_100ns: 200 + i,
            };
            let (outcome, guard) =
                evaluate_startup(&paths, me, 5000 + i * 10, |_| None).unwrap();
            if i < 2 {
                assert_eq!(outcome, StartupOutcome::Proceed);
                // Simulate hard kill: forget the guard so lock stays on disk.
                std::mem::forget(guard);
            } else {
                assert_eq!(
                    outcome,
                    StartupOutcome::SafeModeTripped {
                        crashes_in_window: 3
                    }
                );
                assert!(guard.is_none());
                assert!(!paths.lock_file.exists());
            }
        }
        let _ = fs::remove_dir_all(&paths.root);
    }
}
