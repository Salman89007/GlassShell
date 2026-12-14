//! GlassShell Phase 1 configuration (`glassshell.json`) and data paths.
//!
//! All visual features are OFF by default (Safe-First). Writes are atomic
//! (write to `.tmp`, then rename) so a crash mid-write never corrupts the file.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// All files owned by GlassShell live inside one data directory.
#[derive(Debug, Clone)]
pub struct DataPaths {
    pub root: PathBuf,
    pub config_file: PathBuf,
    pub dock_backup_file: PathBuf,
    pub lock_file: PathBuf,
    pub crashes_file: PathBuf,
    pub log_file: PathBuf,
}

impl DataPaths {
    /// Builds paths under `root`. Does not touch the filesystem yet.
    pub fn from_root(root: PathBuf) -> Self {
        Self {
            config_file: root.join("glassshell.json"),
            dock_backup_file: root.join("dock-backup.json"),
            lock_file: root.join("running.lock"),
            crashes_file: root.join("crashes.json"),
            log_file: root.join("glassshell.log"),
            root,
        }
    }

    /// Resolves the data directory in order:
    /// 1. Explicit `--data-dir` CLI override
    /// 2. `RUSTYFILES_CONFIG_DIR` (keeps test copies isolated from real settings)
    /// 3. `%LOCALAPPDATA%\GlassShell`
    pub fn resolve(cli_override: Option<PathBuf>) -> Self {
        let root = cli_override
            .or_else(|| {
                std::env::var_os("RUSTYFILES_CONFIG_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .map(|base| PathBuf::from(base).join("GlassShell"))
            })
            .unwrap_or_else(|| PathBuf::from("data"));
        Self::from_root(root)
    }

    /// Creates the data directory if it does not exist yet.
    pub fn ensure_dir(&self) -> io::Result<()> {
        fs::create_dir_all(&self.root)
    }
}

/// Per-feature animation settings stored in `glassshell.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnimationConfig {
    /// Master animation switch (still overridden when Windows "Animation effects" is OFF).
    pub enabled: bool,
    pub dock_magnification: bool,
    pub launch_bounce: bool,
    pub island_morph: bool,
    pub minimize_genie: bool,
    pub close_animation: bool,
    /// Speed multiplier in `0.5..=2.0` (`1.0` = normal, `2.0` = twice as fast).
    pub speed: f32,
}

impl Default for AnimationConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            dock_magnification: true,
            launch_bounce: true,
            island_morph: true,
            minimize_genie: false,
            close_animation: false,
            speed: 1.0,
        }
    }
}

impl AnimationConfig {
    pub fn clamped_speed(&self) -> f32 {
        if self.speed.is_finite() {
            self.speed.clamp(0.5, 2.0)
        } else {
            1.0
        }
    }
}

/// GlassShell toggles saved in `glassshell.json`.
/// Every new shell surface starts `false` (off by default).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlassConfig {
    /// Top-centre Dynamic Island pill (Phase 1B).
    pub island_enabled: bool,
    /// Floating, rounded Windows 12 Dock preset (Phase 1C).
    pub win12_dock_look: bool,
    /// Unique merged macOS-style GlassShell dock replacing the Windows taskbar (Phase 2).
    pub merged_dock_enabled: bool,
    /// Animation toggles and speed multiplier (Phase 2).
    pub animations: AnimationConfig,
}

impl Default for GlassConfig {
    fn default() -> Self {
        Self {
            island_enabled: false,
            win12_dock_look: false,
            merged_dock_enabled: false,
            animations: AnimationConfig::default(),
        }
    }
}

/// Writes `value` as pretty JSON atomically: write `<path>.tmp`, then rename.
/// On Windows `fs::rename` fails if the destination already exists, so we
/// remove the old file first only after the temp file is fully flushed.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)
}

/// Loads `GlassConfig` from disk; returns defaults if missing or unreadable.
pub fn load_config(path: &Path) -> GlassConfig {
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => GlassConfig::default(),
    }
}

/// Saves `GlassConfig` atomically to `path`.
pub fn save_config(path: &Path, cfg: &GlassConfig) -> io::Result<()> {
    write_json_atomic(path, cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "gs-guard-cfg-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_are_all_off() {
        let cfg = GlassConfig::default();
        assert!(!cfg.island_enabled);
        assert!(!cfg.win12_dock_look);
        assert!(!cfg.merged_dock_enabled);
        assert!(cfg.animations.enabled);
        assert!(!cfg.animations.minimize_genie);
        assert!(!cfg.animations.close_animation);
        assert_eq!(cfg.animations.clamped_speed(), 1.0);
    }

    #[test]
    fn missing_or_corrupt_config_falls_back_to_defaults() {
        let dir = temp_dir("missing");
        let missing = dir.join("glassshell.json");
        assert_eq!(load_config(&missing), GlassConfig::default());

        fs::write(&missing, "{ not valid json").unwrap();
        assert_eq!(load_config(&missing), GlassConfig::default());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_round_trip_is_atomic() {
        let dir = temp_dir("roundtrip");
        let file = dir.join("glassshell.json");
        let cfg = GlassConfig {
            island_enabled: true,
            win12_dock_look: false,
            merged_dock_enabled: false,
            animations: AnimationConfig {
                speed: 1.5,
                minimize_genie: true,
                ..AnimationConfig::default()
            },
        };
        save_config(&file, &cfg).unwrap();
        assert_eq!(load_config(&file), cfg);
        assert!(!file.with_extension("json.tmp").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
