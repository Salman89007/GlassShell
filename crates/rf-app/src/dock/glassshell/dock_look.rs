//! Reversible Windows 12 floating rounded-glass Dock preset (Phase 1C).
//!
//! How it stays 100% reversible without modifying upstream's dock renderer:
//! - Before touching `settings.toml`, writes the exact original contents into
//!   `dock-backup.json` (the same JSON schema `gs-guard` restores on Ctrl+Alt+Shift+R).
//! - Applies only the 7 Win12 look keys in `settings.toml`, preserving every other
//!   rustyfiles setting untouched.
//! - Turning `win12_dock_look` off (or pressing the `gs-guard` kill switch) restores
//!   the exact original `settings.toml` and removes `dock-backup.json`.
//! - Never loops on reload: only acts when `(enabled, backup_exists)` differs.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use gpui_kit::App;
use serde::{Deserialize, Serialize};

/// Must match `gs_guard::restore::DockSettingsBackup` field-for-field so the
/// kill switch restores the backup even if the dock process crashed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockSettingsBackup {
    pub target_path: String,
    pub original_contents: String,
}

/// Applies or restores the Win12 dock preset if the on-disk state doesn't match `enabled`.
pub(crate) fn sync(enabled: bool, backup_path: &Path, cx: &mut App) {
    let Some(settings_path) = crate::settings::path() else {
        return;
    };
    let changed = if enabled {
        apply_preset_if_needed(&settings_path, backup_path).unwrap_or_else(|e| {
            log::warn!("glassshell: could not apply Win12 dock look preset: {e}");
            false
        })
    } else {
        restore_preset_if_needed(backup_path).unwrap_or_else(|e| {
            log::warn!("glassshell: could not restore dock settings backup: {e}");
            false
        })
    };

    if changed {
        // Ask the dock pipe to reload on a background thread so we never re-enter
        // `on_settings` synchronously on the UI thread.
        cx.background_executor()
            .spawn(async {
                let _ = rf_win::single_instance::send_to(
                    crate::dock::control::APP,
                    "reload",
                );
            })
            .detach();
    }
}

/// Backs up `settings_path` to `backup_path` and applies the Win12 dock look keys.
/// Returns `Ok(true)` if modified, `Ok(false)` if already applied (`backup_path` exists).
pub fn apply_preset_if_needed(settings_path: &Path, backup_path: &Path) -> io::Result<bool> {
    if backup_path.exists() {
        return Ok(false);
    }

    let original = match fs::read_to_string(settings_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };

    // 1. Save backup atomically BEFORE changing settings.toml.
    let backup = DockSettingsBackup {
        target_path: settings_path.to_string_lossy().into_owned(),
        original_contents: original.clone(),
    };
    write_bytes_atomic(
        backup_path,
        &serde_json::to_vec_pretty(&backup)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?,
    )?;

    // 2. Patch only the Win12 floating rounded-glass keys, keeping all other settings intact.
    let patched = patch_win12_toml(&original)?;
    write_bytes_atomic(settings_path, patched.as_bytes())?;
    log::info!("glassshell: applied Win12 Dock look preset (backup saved)");
    Ok(true)
}

/// Restores `settings.toml` from `backup_path` and removes `backup_path`.
/// Returns `Ok(true)` if restored, `Ok(false)` if no backup existed.
pub fn restore_preset_if_needed(backup_path: &Path) -> io::Result<bool> {
    if !backup_path.exists() {
        return Ok(false);
    }
    let text = fs::read_to_string(backup_path)?;
    let backup: DockSettingsBackup = serde_json::from_str(&text)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let target = PathBuf::from(&backup.target_path);
    write_bytes_atomic(&target, backup.original_contents.as_bytes())?;
    let _ = fs::remove_file(backup_path);
    log::info!("glassshell: restored original dock settings from backup");
    Ok(true)
}

/// Pure helper: overlays the Windows 12 floating, rounded HyperGlass dock values
/// onto an existing `settings.toml` string without disturbing unrelated keys.
pub fn patch_win12_toml(original: &str) -> io::Result<String> {
    let mut table: toml::Table = if original.trim().is_empty() {
        toml::Table::new()
    } else {
        toml::from_str(original)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
    };

    table.insert("dock_corner_radius".into(), toml::Value::Integer(24));
    table.insert("dock_opaque".into(), toml::Value::Boolean(false));
    table.insert("dock_adaptive_tone".into(), toml::Value::Boolean(true));
    table.insert("dock_backdrop_always".into(), toml::Value::Boolean(true));
    table.insert("dock_icon_shadow".into(), toml::Value::Boolean(true));
    table.insert("dock_left_centre".into(), toml::Value::Boolean(true));
    table.insert("dock_lively".into(), toml::Value::Boolean(true));

    toml::to_string_pretty(&table)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_os = path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::{apply_preset_if_needed, restore_preset_if_needed};
    use std::fs;

    #[test]
    fn win12_dock_preset_save_apply_restore_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "gs-dock-look-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let settings = dir.join("settings.toml");
        let backup = dir.join("dock-backup.json");
        let original = "dock_corner_radius = 8\ndock_opaque = true\ndock_weather_city = \"Lahore\"\n";
        fs::write(&settings, original).unwrap();

        // First apply modifies settings and creates backup.
        assert!(apply_preset_if_needed(&settings, &backup).unwrap());
        assert!(backup.exists());

        // Second apply is idempotent (no reload loop, backup not overwritten).
        assert!(!apply_preset_if_needed(&settings, &backup).unwrap());

        let applied = fs::read_to_string(&settings).unwrap();
        assert!(applied.contains("dock_corner_radius = 24"));
        assert!(applied.contains("dock_opaque = false"));
        assert!(applied.contains("dock_adaptive_tone = true"));
        assert!(applied.contains("dock_weather_city = \"Lahore\""), "unrelated settings preserved");

        // Restore brings back the exact original text and deletes the backup.
        assert!(restore_preset_if_needed(&backup).unwrap());
        assert_eq!(fs::read_to_string(&settings).unwrap(), original);
        assert!(!backup.exists());

        // Second restore is a no-op.
        assert!(!restore_preset_if_needed(&backup).unwrap());

        let _ = fs::remove_dir_all(&dir);
    }
}
