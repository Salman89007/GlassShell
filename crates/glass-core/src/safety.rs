//! Single-instance PID+start-time lock and 3-in-60s crash-loop watchdog.
//!
//! Pure Rust (zero Win32 FFI): `evaluate_startup` accepts a lookup closure so
//! unit tests can simulate alive, dead, and recycled PIDs without OS calls.
//!
//! Rust note for C/C++ devs:
//! - `LockGuard` implements the `Drop` trait (like a C++ RAII destructor), so
//!   `running.lock` is automatically deleted when the guard goes out of scope.
//! - `F: Fn(u32) -> Option<u64>` is a generic function parameter (like a C++
//!   template callable returning `std::optional<uint64_t>`).

use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{atomic_write_json, load_json_or_default, DataPaths};
use crate::logger::Logger;

/// Number of unclean exits within `CRASH_WINDOW_SECS` that trips safe mode.
pub const CRASH_THRESHOLD: usize = 3;
/// Sliding window duration (seconds) for counting repeated crashes.
pub const CRASH_WINDOW_SECS: u64 = 60;

/// Identity written to `running.lock` to enforce single-instance execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockInfo {
    pub pid: u32,
    /// Process creation timestamp (Win32 `FILETIME` as u64 in production).
    pub process_start_time: u64,
}

/// On-disk format for `crash_state.json`.
#[derive(Debug, Default, Serialize, Deserialize)]
struct CrashState {
    unclean_exit_timestamps: Vec<u64>,
    safe_mode: bool,
}

/// RAII guard that removes `running.lock` on clean exit (`Drop`).
#[derive(Debug)]
pub struct LockGuard {
    lock_path: PathBuf,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        // Best-effort cleanup on normal exit; hard kills skip Drop by design.
        let _ = fs::remove_file(&self.lock_path);
    }
}

/// Outcome of `evaluate_startup`.
#[derive(Debug)]
pub enum StartupDecision {
    /// Safe to start applying effects; hold the `LockGuard` until clean shutdown.
    Proceed(LockGuard),
    /// Another live `glass-daemon` instance owns `running.lock`; exit cleanly.
    AlreadyRunning { pid: u32 },
    /// 3+ unclean exits within 60 seconds; caller must run `restore_all()` and exit.
    SafeModeTripped { recent_crashes: usize },
}

/// Evaluates `running.lock` and `crash_state.json` on daemon startup.
///
/// `lookup_daemon_start_time(pid)` returns `Some(start_time)` if `pid` is currently
/// alive and belongs to `glass-daemon.exe`, or `None` if dead / another process.
pub fn evaluate_startup<F>(
    paths: &DataPaths,
    current_lock: LockInfo,
    now_epoch_secs: u64,
    lookup_daemon_start_time: F,
    logger: &Logger,
) -> io::Result<StartupDecision>
where
    F: Fn(u32) -> Option<u64>,
{
    if paths.running_lock_file.exists() {
        // Try reading the existing lock file. If unreadable/corrupt, treat it as stale.
        let existing_lock: Option<LockInfo> = fs::read_to_string(&paths.running_lock_file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok());

        if let Some(existing) = existing_lock {
            // Check both PID liveness and exact creation time to defeat PID reuse.
            if lookup_daemon_start_time(existing.pid) == Some(existing.process_start_time) {
                logger.info(&format!(
                    "Another glass-daemon instance is already running (pid={})",
                    existing.pid
                ));
                return Ok(StartupDecision::AlreadyRunning { pid: existing.pid });
            }
            logger.warn(&format!(
                "Stale running.lock detected (pid={}); counting as unclean exit",
                existing.pid
            ));
        } else {
            logger.warn("Unreadable running.lock detected; counting as unclean exit");
        }

        // Update sliding 60-second crash window in crash_state.json.
        let mut crash_state: CrashState = load_json_or_default(&paths.crash_state_file, logger);
        let window_start = now_epoch_secs.saturating_sub(CRASH_WINDOW_SECS);
        crash_state
            .unclean_exit_timestamps
            .retain(|&ts| ts >= window_start && ts <= now_epoch_secs);
        crash_state.unclean_exit_timestamps.push(now_epoch_secs);

        let recent_crashes = crash_state.unclean_exit_timestamps.len();
        if recent_crashes >= CRASH_THRESHOLD {
            crash_state.safe_mode = true;
            atomic_write_json(&paths.crash_state_file, &crash_state)?;
            let _ = fs::remove_file(&paths.running_lock_file);
            logger.warn(&format!(
                "Crash-loop threshold reached ({recent_crashes} unclean exits in {CRASH_WINDOW_SECS}s); entering safe mode"
            ));
            return Ok(StartupDecision::SafeModeTripped { recent_crashes });
        }

        atomic_write_json(&paths.crash_state_file, &crash_state)?;
    }

    // Record our own PID + start time and return the RAII guard.
    atomic_write_json(&paths.running_lock_file, &current_lock)?;
    Ok(StartupDecision::Proceed(LockGuard {
        lock_path: paths.running_lock_file.clone(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::atomic_write_json;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_paths(name: &str) -> (PathBuf, DataPaths, Logger) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glassshell_safety_{name}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        let paths = DataPaths::new(dir.clone());
        let logger = Logger::new(paths.log_file.clone(), 64 * 1024).expect("init logger");
        (dir, paths, logger)
    }

    #[test]
    fn test_single_instance_blocks_when_pid_and_start_time_match() {
        let (dir, paths, logger) = make_temp_paths("single_instance");
        let existing = LockInfo {
            pid: 4242,
            process_start_time: 1000,
        };
        atomic_write_json(&paths.running_lock_file, &existing).expect("write lock");

        let current = LockInfo {
            pid: 5000,
            process_start_time: 2000,
        };
        // Fake OS probe: PID 4242 is alive with the exact same start time 1000.
        let decision = evaluate_startup(&paths, current, 100, |pid| {
            if pid == 4242 { Some(1000) } else { None }
        }, &logger)
        .expect("evaluate");

        assert!(matches!(decision, StartupDecision::AlreadyRunning { pid: 4242 }));
        // Must NOT create crash_state.json for a normal second-instance launch.
        assert!(!paths.crash_state_file.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_recycled_pid_with_different_start_time_counts_unclean_exit() {
        let (dir, paths, logger) = make_temp_paths("recycled_pid");
        let stale = LockInfo {
            pid: 4242,
            process_start_time: 1000,
        };
        atomic_write_json(&paths.running_lock_file, &stale).expect("write stale lock");

        let current = LockInfo {
            pid: 5000,
            process_start_time: 2000,
        };
        // Fake OS probe: PID 4242 was recycled with a different start time (9999 != 1000).
        let decision = evaluate_startup(&paths, current, 100, |pid| {
            if pid == 4242 { Some(9999) } else { None }
        }, &logger)
        .expect("evaluate");

        assert!(matches!(decision, StartupDecision::Proceed(_)));
        // Crash state must now exist (1 unclean exit recorded).
        assert!(paths.crash_state_file.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_three_unclean_exits_in_60s_trips_safe_mode() {
        let (dir, paths, logger) = make_temp_paths("crash_loop");
        let stale = LockInfo {
            pid: 1111,
            process_start_time: 500,
        };

        // Simulate 2 prior unclean starts at t=100 and t=120 (dead PID -> None).
        for t in [100, 120] {
            atomic_write_json(&paths.running_lock_file, &stale).expect("write stale lock");
            let current = LockInfo {
                pid: 2000 + t as u32,
                process_start_time: 1000 + t,
            };
            let decision = evaluate_startup(&paths, current, t, |_| None, &logger).expect("eval");
            assert!(matches!(decision, StartupDecision::Proceed(_)));
            // Forget the guard to simulate another crash leaving running.lock behind.
            std::mem::forget(decision);
        }

        // 3rd unclean start at t=140 (within 60s of t=100) must trip safe mode.
        let current = LockInfo {
            pid: 3000,
            process_start_time: 3000,
        };
        let decision = evaluate_startup(&paths, current, 140, |_| None, &logger).expect("eval");
        assert!(matches!(
            decision,
            StartupDecision::SafeModeTripped { recent_crashes: 3 }
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_old_crashes_outside_60s_window_expire() {
        let (dir, paths, logger) = make_temp_paths("window_expiry");
        let stale = LockInfo {
            pid: 1111,
            process_start_time: 500,
        };

        // 2 unclean exits at t=100 and t=110.
        for t in [100, 110] {
            atomic_write_json(&paths.running_lock_file, &stale).expect("write stale lock");
            let current = LockInfo {
                pid: 2000 + t as u32,
                process_start_time: 1000 + t,
            };
            let decision = evaluate_startup(&paths, current, t, |_| None, &logger).expect("eval");
            assert!(matches!(decision, StartupDecision::Proceed(_)));
            std::mem::forget(decision);
        }

        // 3rd unclean exit at t=200 (more than 60s after t=100 and t=110) must NOT trip.
        let current = LockInfo {
            pid: 3000,
            process_start_time: 3000,
        };
        let decision = evaluate_startup(&paths, current, 200, |_| None, &logger).expect("eval");
        assert!(matches!(decision, StartupDecision::Proceed(_)));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_lock_guard_removes_lock_on_drop() {
        let (dir, paths, logger) = make_temp_paths("lock_drop");
        let current = LockInfo {
            pid: 7777,
            process_start_time: 7000,
        };

        {
            let decision = evaluate_startup(&paths, current, 100, |_| None, &logger).expect("eval");
            assert!(matches!(decision, StartupDecision::Proceed(_)));
            assert!(paths.running_lock_file.exists());
            // `decision` (holding `LockGuard`) drops at the end of this block.
        }

        assert!(
            !paths.running_lock_file.exists(),
            "running.lock must be removed when LockGuard drops"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
