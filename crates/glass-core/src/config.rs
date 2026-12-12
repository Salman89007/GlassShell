//! Theme configuration, portable/installed data paths, and atomic JSON I/O.
//!
//! Rust note for C/C++ devs:
//! - `#[derive(...)]` asks the compiler to generate boilerplate traits (like JSON
//!   serialization, debug printing, cloning, and equality checks).
//! - `Result<T, E>` is Rust's error-handling return type (like `std::expected<T, E>`).

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::logger::Logger;

/// Resolves all on-disk state and log paths relative to a single base directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataPaths {
    pub base_dir: PathBuf,
    pub snapshot_file: PathBuf,
    pub crash_state_file: PathBuf,
    pub running_lock_file: PathBuf,
    pub log_file: PathBuf,
}

impl DataPaths {
    /// Builds standard file paths under `base_dir` (e.g. `./data` in dev mode).
    pub fn new(base_dir: PathBuf) -> Self {
        let snapshot_file = base_dir.join("snapshot.json");
        let crash_state_file = base_dir.join("crash_state.json");
        let running_lock_file = base_dir.join("running.lock");
        let log_file = base_dir.join("logs").join("glassshell.log");
        Self {
            base_dir,
            snapshot_file,
            crash_state_file,
            running_lock_file,
            log_file,
        }
    }
}

/// Light or dark window frame preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeMode {
    Light,
    Dark,
}

/// Windows 11 DWM backdrop material (`DWMWA_SYSTEMBACKDROP_TYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackdropStyle {
    Acrylic,
    Mica,
    Tabbed,
}

/// User-configurable Phase 1 theme settings and window exclusion lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub theme_mode: ThemeMode,
    pub backdrop: BackdropStyle,
    /// Optional RGB border color (`0x00RRGGBB`), or `None` for Windows default.
    pub border_color_rgb: Option<u32>,
    /// Process image names (case-insensitive) that GlassShell must never style.
    pub excluded_processes: Vec<String>,
    /// Win32 window class names (case-insensitive) that GlassShell must never style.
    pub excluded_classes: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme_mode: ThemeMode::Dark,
            backdrop: BackdropStyle::Acrylic,
            border_color_rgb: None,
            // Processes whose windows belong to the Windows shell / Start / Search UI.
            excluded_processes: vec![
                "StartMenuExperienceHost.exe".to_string(),
                "SearchHost.exe".to_string(),
                "ShellExperienceHost.exe".to_string(),
            ],
            // Win32 classes for desktop wallpaper, taskbar, and shell surfaces.
            excluded_classes: vec![
                "Progman".to_string(),
                "WorkerW".to_string(),
                "Shell_TrayWnd".to_string(),
                "Shell_SecondaryTrayWnd".to_string(),
                "Windows.UI.Core.CoreWindow".to_string(),
            ],
        }
    }
}

/// Writes `value` as pretty JSON atomically via `<path>.tmp` + rename.
///
/// Guarantees a crash mid-write cannot leave a half-written JSON file behind.
pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    // Ensure parent directory exists before creating the temp file.
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    // Serialize into an in-memory UTF-8 JSON buffer first.
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    // Append ".tmp" to the full filename (e.g. "config.json" -> "config.json.tmp").
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    // Write and flush to disk, then close the file handle before renaming (required on Windows).
    {
        let mut file = File::create(&tmp_path)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }

    fs::rename(&tmp_path, path)?;
    Ok(())
}

/// Loads JSON from `path`, returning `T::default()` if the file is missing or corrupt.
///
/// Any parse/read failure (other than `NotFound`) is logged via `logger` and never panics.
pub fn load_json_or_default<T: DeserializeOwned + Default>(path: &Path, logger: &Logger) -> T {
    let text = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return T::default(),
        Err(err) => {
            logger.warn(&format!("Failed to read {}: {err}", path.display()));
            return T::default();
        }
    };

    match serde_json::from_str(&text) {
        Ok(parsed) => parsed,
        Err(err) => {
            logger.warn(&format!("Failed to parse {}: {err}", path.display()));
            T::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Creates a unique temp folder inside `std::env::temp_dir()` for isolated unit tests.
    fn make_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glassshell_test_{name}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn test_default_exclusions_include_shell_windows() {
        let cfg = Config::default();

        // Required Win32 shell classes that must never be styled.
        for cls in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Windows.UI.Core.CoreWindow",
        ] {
            assert!(
                cfg.excluded_classes
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(cls)),
                "missing default excluded class: {cls}"
            );
        }

        // Required Start menu / search host processes.
        for proc_name in [
            "StartMenuExperienceHost.exe",
            "SearchHost.exe",
            "ShellExperienceHost.exe",
        ] {
            assert!(
                cfg.excluded_processes
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(proc_name)),
                "missing default excluded process: {proc_name}"
            );
        }
    }

    #[test]
    fn test_atomic_write_and_load_roundtrip() {
        let dir = make_temp_dir("atomic_roundtrip");
        let paths = DataPaths::new(dir.clone());
        let logger = Logger::new(paths.log_file.clone(), 64 * 1024).expect("init logger");

        let mut cfg = Config::default();
        cfg.theme_mode = ThemeMode::Light;
        cfg.backdrop = BackdropStyle::Mica;
        cfg.border_color_rgb = Some(0x00AA_BBCC);

        let cfg_path = dir.join("config.json");
        atomic_write_json(&cfg_path, &cfg).expect("atomic write");

        // Temporary file must not remain after atomic rename.
        assert!(!cfg_path.with_extension("json.tmp").exists());

        let loaded: Config = load_json_or_default(&cfg_path, &logger);
        assert_eq!(loaded, cfg);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_corrupt_json_falls_back_to_default_and_logs() {
        let dir = make_temp_dir("corrupt_json");
        let paths = DataPaths::new(dir.clone());
        let logger = Logger::new(paths.log_file.clone(), 64 * 1024).expect("init logger");

        let bad_path = dir.join("config.json");
        fs::write(&bad_path, "{broken json").expect("write corrupt json");

        let loaded: Config = load_json_or_default(&bad_path, &logger);
        assert_eq!(loaded, Config::default());

        let log_text = fs::read_to_string(&paths.log_file).expect("read log file");
        assert!(
            log_text.contains("config.json") && log_text.contains("WARN"),
            "expected corrupt JSON warning in log, got: {log_text}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
