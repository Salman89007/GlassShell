//! Rotating local file logger (`logs/glassshell.log`).
//!
//! Privacy rule: logs record Win32 window *class* names, never window *titles*.
//!
//! Rust note for C/C++ devs:
//! - `Mutex<File>` bundles the lock and the protected `File` together so the
//!   compiler enforces that you can never touch the file without holding the lock.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Thread-safe, size-bounded rotating file logger.
pub struct Logger {
    path: PathBuf,
    max_bytes: u64,
    // `Option<File>` lets us close the file handle before renaming on Windows.
    file: Mutex<Option<File>>,
}

impl Logger {
    /// Creates parent directories if needed and opens `log_path` in append mode.
    pub fn new(log_path: PathBuf, max_bytes: u64) -> io::Result<Self> {
        if let Some(parent) = log_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)?;

        Ok(Self {
            path: log_path,
            max_bytes,
            file: Mutex::new(Some(file)),
        })
    }

    /// Writes an informational line to the log file.
    pub fn info(&self, msg: &str) {
        self.write_line("INFO", msg);
    }

    /// Writes a warning line to the log file.
    pub fn warn(&self, msg: &str) {
        self.write_line("WARN", msg);
    }

    /// Records a silent DWM fallback (`HWND | class | attribute | HRESULT`).
    /// Never takes or logs window titles.
    pub fn fallback(&self, hwnd: isize, window_class: &str, attribute: &str, hresult: i32) {
        let hr = hresult as u32;
        let hwnd_hex = hwnd as usize;
        self.write_line(
            "FALLBACK",
            &format!("hwnd=0x{hwnd_hex:X} | class={window_class} | attr={attribute} | hresult=0x{hr:08X}"),
        );
    }

    fn write_line(&self, level: &str, msg: &str) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Lock the mutex; if another thread panicked while holding it, recover the inner guard.
        let mut guard = match self.file.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        // Check if rotation is needed before writing.
        let needs_rotate = guard
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| self.max_bytes > 0 && m.len() >= self.max_bytes)
            .unwrap_or(false);

        if needs_rotate {
            // Drop (close) the open File handle first so Windows allows renaming it.
            let _ = guard.take();

            let mut rotated_os = self.path.as_os_str().to_os_string();
            rotated_os.push(".1");
            let rotated_path = PathBuf::from(rotated_os);

            let _ = fs::remove_file(&rotated_path);
            let _ = fs::rename(&self.path, &rotated_path);

            if let Ok(fresh) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
            {
                *guard = Some(fresh);
            }
        }

        if let Some(file) = guard.as_mut() {
            let _ = writeln!(file, "{ts} | {level} | {msg}");
            let _ = file.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glassshell_log_test_{name}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn test_logger_fallback_format_no_titles() {
        let dir = make_temp_dir("fallback_fmt");
        let log_path = dir.join("logs").join("glassshell.log");
        let logger = Logger::new(log_path.clone(), 64 * 1024).expect("init logger");

        // E_ACCESSDENIED = 0x80070005 = -2147024891i32
        logger.fallback(0x1234, "Notepad", "DWMWA_SYSTEMBACKDROP_TYPE", -2147024891);

        let content = fs::read_to_string(&log_path).expect("read log");
        assert!(content.contains("FALLBACK"), "missing FALLBACK tag: {content}");
        assert!(content.contains("0x1234"), "missing HWND hex: {content}");
        assert!(content.contains("Notepad"), "missing window class: {content}");
        assert!(
            content.contains("DWMWA_SYSTEMBACKDROP_TYPE"),
            "missing attribute name: {content}"
        );
        assert!(
            content.contains("0x80070005"),
            "missing HRESULT hex: {content}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_logger_rotates_when_exceeding_max_bytes() {
        let dir = make_temp_dir("rotation");
        let log_path = dir.join("logs").join("glassshell.log");
        // Small limit (256 bytes) so a few lines trigger rotation.
        let logger = Logger::new(log_path.clone(), 256).expect("init logger");

        for i in 0..20 {
            logger.info(&format!("entry number {i} padding padding padding padding"));
        }

        let rotated_path = dir.join("logs").join("glassshell.log.1");
        assert!(rotated_path.exists(), "expected rotated backup glassshell.log.1");
        assert!(log_path.exists(), "expected active glassshell.log");

        let active_len = fs::metadata(&log_path).expect("metadata").len();
        assert!(
            active_len <= 512,
            "active log should be small after rotation, got {active_len} bytes"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
