//! GlassShell Windows 12 desktop shell extensions inside the dock process.
//!
//! Kept in its own child module of `dock` so it can reuse `popup_win`, `backdrop`,
//! and `host` while touching upstream files only at minimal hook-in points.
//!
//! Configuration is read from `glassshell.json` (written by `gs-guard` tray menu).
//! Every feature is OFF by default.

pub(crate) mod dock_look;
pub(crate) mod island;

use std::path::{Path, PathBuf};

use gpui_kit::App;
use serde::Deserialize;

/// Mirrors `gs_guard::config::GlassConfig` (read-only on the dock side).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub(crate) struct GlassConfig {
    pub island_enabled: bool,
    pub win12_dock_look: bool,
}

/// Resolves the GlassShell data directory matching `gs-guard`:
/// `RUSTYFILES_CONFIG_DIR` first (isolated test copies), else `%LOCALAPPDATA%\GlassShell`.
pub(crate) fn data_dir() -> PathBuf {
    std::env::var_os("RUSTYFILES_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|b| PathBuf::from(b).join("GlassShell"))
        })
        .unwrap_or_else(|| PathBuf::from("data"))
}

pub(crate) fn config_path() -> PathBuf {
    data_dir().join("glassshell.json")
}

pub(crate) fn dock_backup_path() -> PathBuf {
    data_dir().join("dock-backup.json")
}

pub(crate) fn load_config_from(path: &Path) -> GlassConfig {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => GlassConfig::default(),
    }
}

/// Called at dock startup and whenever `reload` arrives on the dock's control pipe.
pub(crate) fn on_settings(cx: &mut App) {
    let cfg = load_config_from(&config_path());
    island::on_settings(cfg.island_enabled, cx);
    dock_look::sync(cfg.win12_dock_look, &dock_backup_path(), cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_defaults_all_features_off() {
        let missing = std::env::temp_dir().join("gs-dock-nonexistent-glassshell.json");
        let _ = std::fs::remove_file(&missing);
        let cfg = load_config_from(&missing);
        assert!(!cfg.island_enabled);
        assert!(!cfg.win12_dock_look);
    }

    #[test]
    fn parses_island_enabled_flag() {
        let file = std::env::temp_dir().join(format!(
            "gs-dock-cfg-test-{}.json",
            std::process::id()
        ));
        std::fs::write(&file, r#"{"island_enabled": true, "win12_dock_look": false}"#).unwrap();
        let cfg = load_config_from(&file);
        assert!(cfg.island_enabled);
        assert!(!cfg.win12_dock_look);
        let _ = std::fs::remove_file(&file);
    }
}
