//! Simple thread-safe rotating logger.
//!
//! Privacy rule: logs may record Win32 window CLASS names (`Shell_TrayWnd`, etc.),
//! NEVER window titles.
//!
//! Rotation rule on Windows: `fs::rename` fails while a `File` handle is open,
//! so we store `Mutex<Option<File>>` and drop (`take()`) the handle before renaming
//! to `.log.1`.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Rotate once the log exceeds 2 MB.
pub const DEFAULT_MAX_BYTES: u64 = 2 * 1024 * 1024;

pub struct Logger {
    path: PathBuf,
    max_bytes: u64,
    file: Mutex<Option<File>>,
}

impl Logger {
    /// Opens (or creates) `path` for appending. Never panics if the folder is
    /// read-only; writes simply become no-ops in that case.
    pub fn open(path: PathBuf) -> Self {
        Self::open_with_limit(path, DEFAULT_MAX_BYTES)
    }

    pub fn open_with_limit(path: PathBuf, max_bytes: u64) -> Self {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let handle = OpenOptions::new().create(true).append(true).open(&path).ok();
        Self {
            path,
            max_bytes,
            file: Mutex::new(handle),
        }
    }

    pub fn info(&self, msg: &str) {
        self.write_line("INFO", msg);
    }

    pub fn warn(&self, msg: &str) {
        self.write_line("WARN", msg);
    }

    pub fn error(&self, msg: &str) {
        self.write_line("ERROR", msg);
    }

    /// Logs a window-level fallback or restore action (class name only, never title).
    pub fn window_event(&self, level: &str, hwnd: isize, class_name: &str, detail: &str) {
        let msg = format!("hwnd=0x{hwnd:X} | class={class_name} | {detail}");
        self.write_line(level, &msg);
    }

    fn write_line(&self, level: &str, msg: &str) {
        let mut guard = match self.file.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        // Check size before writing; rotate if needed.
        if let Some(f) = guard.as_ref()
            && let Ok(meta) = f.metadata()
            && meta.len() >= self.max_bytes
        {
            // Drop handle BEFORE renaming (required on Windows).
            drop(guard.take());
            let rotated = backup_path(&self.path);
            let _ = fs::remove_file(&rotated);
            let _ = fs::rename(&self.path, &rotated);
            *guard = OpenOptions::new().create(true).append(true).open(&self.path).ok();
        }

        if let Some(f) = guard.as_mut() {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(f, "{secs} | {level} | {msg}");
            let _ = f.flush();
        }
    }
}

/// Appends one emergency line directly to `path` without needing a `Logger`
/// instance (used from panic hooks and re-entrancy guards).
pub fn append_emergency_line(path: &Path, level: &str, msg: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "{secs} | {level} | {msg}");
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logger_writes_and_rotates_on_windows() {
        let dir = std::env::temp_dir().join(format!("gs-guard-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.log");

        let logger = Logger::open_with_limit(path.clone(), 80);
        logger.info("first line that is reasonably long so rotation triggers soon");
        logger.window_event("WARN", 0x1234, "Shell_TrayWnd", "was hidden, showing");
        logger.info("after rotation");

        let rotated = backup_path(&path);
        assert!(rotated.exists(), "expected rotated log at {}", rotated.display());
        let current = fs::read_to_string(&path).unwrap();
        assert!(current.contains("after rotation"));

        let _ = fs::remove_dir_all(&dir);
    }
}
