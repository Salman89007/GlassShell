//! GlassShell Windows 12 desktop shell extensions inside the dock process and Settings UI.
//!
//! Kept in its own child module of `dock` so it can reuse `popup_win`, `backdrop`,
//! and `host` while touching upstream files only at minimal hook-in points.
//!
//! Configuration is stored in `glassshell.json` (shared with `gs-guard`).
//! Every new shell surface is OFF by default.

pub(crate) mod anim_page;
pub(crate) mod dock_look;
pub(crate) mod island;
pub(crate) mod merged_dock;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use gpui_kit::{App, Global};
use gs_anim::{MotionPolicy, clamp_speed};
use gs_window_fx::{FxConfig, WindowFxWatcher};
use serde::{Deserialize, Serialize};

/// Per-feature animation settings stored in `glassshell.json` (mirrors `gs_guard::config::AnimationConfig`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AnimationConfig {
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
        clamp_speed(self.speed)
    }
}

/// Mirrors `gs_guard::config::GlassConfig`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GlassConfig {
    pub island_enabled: bool,
    pub win12_dock_look: bool,
    pub merged_dock_enabled: bool,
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

/// Live in-memory cache of `AnimationConfig` so `hover_duration()` and Island frames
/// read the latest settings with zero disk I/O per frame.
static LIVE_ANIM: OnceLock<RwLock<AnimationConfig>> = OnceLock::new();

fn anim_cache() -> &'static RwLock<AnimationConfig> {
    LIVE_ANIM.get_or_init(|| RwLock::new(load_config_from(&config_path()).animations))
}

pub(crate) fn current_animations() -> AnimationConfig {
    anim_cache().read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_cached_animations(anim: AnimationConfig) {
    *anim_cache().write().unwrap_or_else(|e| e.into_inner()) = anim;
}

/// Effective `MotionPolicy` for dock icon magnification.
/// Respects upstream `animations` flag (which already checks Windows "Animation effects"),
/// our master switch, the `dock_magnification` toggle, and the `0.5x..=2.0x` speed multiplier.
pub(crate) fn dock_magnification_policy(upstream_animations: bool) -> MotionPolicy {
    let a = current_animations();
    let allow = upstream_animations && a.enabled && a.dock_magnification;
    MotionPolicy::with_speed(!allow, a.clamped_speed())
}

/// Effective `MotionPolicy` for Dynamic Island spring morphing.
/// Respects Windows "Animation effects", upstream's animation switch, our master switch,
/// the `island_morph` toggle, and the speed multiplier.
pub(crate) fn island_morph_policy() -> MotionPolicy {
    let a = current_animations();
    let windows_on = rf_win::sysparams::client_area_animation();
    let allow = windows_on && crate::settings::animations() && a.enabled && a.island_morph;
    MotionPolicy::with_speed(!allow, a.clamped_speed())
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
    match fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => GlassConfig::default(),
    }
}

pub(crate) fn save_config_to(path: &Path, cfg: &GlassConfig) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, bytes)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)
}

/// Updates `glassshell.json` atomically, refreshes the in-memory animation cache,
/// repaints Settings windows, and notifies the dock pipe to reload live (no restart).
pub(crate) fn mutate_config_live(cx: &mut App, edit: impl FnOnce(&mut GlassConfig)) {
    let path = config_path();
    let mut cfg = load_config_from(&path);
    edit(&mut cfg);
    cfg.animations.speed = cfg.animations.clamped_speed();
    set_cached_animations(cfg.animations.clone());
    if let Err(e) = save_config_to(&path, &cfg) {
        log::warn!("glassshell: could not save glassshell.json: {e}");
    }
    cx.refresh_windows();
    // Notify the running dock process asynchronously so the UI thread never waits on pipe I/O.
    cx.background_executor()
        .spawn(async {
            let _ = rf_win::single_instance::send_to(crate::dock::control::APP, "reload");
        })
        .detach();
}

/// Returns `true` while our unique merged Liquid Pill dock is active (hides upstream's 3 islands).
pub(crate) fn merged_dock_active() -> bool {
    merged_dock::is_active()
}

/// GPUI global owning the background `WindowFxWatcher` (Genie minimize/restore & Close effects).
struct WindowFxGlobal {
    watcher: WindowFxWatcher,
}

impl Global for WindowFxGlobal {}

fn sync_window_fx(anim: &AnimationConfig, cx: &mut App) {
    let want_genie = anim.enabled && anim.minimize_genie;
    let want_close = anim.enabled && anim.close_animation;
    let fx_cfg = FxConfig {
        genie_enabled: want_genie,
        close_enabled: want_close,
        speed: anim.clamped_speed(),
    };
    let want_any = want_genie || want_close;

    match (want_any, cx.has_global::<WindowFxGlobal>()) {
        (true, false) => {
            let lookup = Arc::new(|hwnd: isize| merged_dock::dock_icon_rect_for_hwnd(hwnd));
            let watcher = WindowFxWatcher::start(fx_cfg, lookup);
            cx.set_global(WindowFxGlobal { watcher });
            log::info!("glassshell: WindowFxWatcher started (genie={want_genie}, close={want_close})");
        }
        (true, true) => {
            cx.global::<WindowFxGlobal>().watcher.update_config(fx_cfg);
        }
        (false, true) => {
            let _ = cx.remove_global::<WindowFxGlobal>();
            log::info!("glassshell: WindowFxWatcher stopped (all DWM transition flags restored)");
        }
        (false, false) => {}
    }
}

/// Called at dock startup and whenever `reload` arrives on the dock's control pipe.
pub(crate) fn on_settings(cx: &mut App) {
    let cfg = load_config_from(&config_path());
    set_cached_animations(cfg.animations.clone());
    island::on_settings(cfg.island_enabled, cx);
    merged_dock::on_settings(cfg.merged_dock_enabled, cx);
    dock_look::sync(cfg.win12_dock_look, &dock_backup_path(), cx);
    sync_window_fx(&cfg.animations, cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_config_defaults_all_features_off() {
        let missing = std::env::temp_dir().join("gs-dock-nonexistent-glassshell.json");
        let _ = fs::remove_file(&missing);
        let cfg = load_config_from(&missing);
        assert!(!cfg.island_enabled);
        assert!(!cfg.win12_dock_look);
        assert!(!cfg.merged_dock_enabled);
        assert!(cfg.animations.enabled);
        assert!(!cfg.animations.minimize_genie);
        assert!(!cfg.animations.close_animation);
        assert_eq!(cfg.animations.clamped_speed(), 1.0);
    }

    #[test]
    fn parses_island_enabled_flag() {
        let file = std::env::temp_dir().join(format!(
            "gs-dock-cfg-test-{}.json",
            std::process::id()
        ));
        fs::write(&file, r#"{"island_enabled": true, "win12_dock_look": false}"#).unwrap();
        let cfg = load_config_from(&file);
        assert!(cfg.island_enabled);
        assert!(!cfg.win12_dock_look);
        assert_eq!(cfg.animations.speed, 1.0);
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn animation_config_round_trips_atomically() {
        let file = std::env::temp_dir().join(format!(
            "gs-dock-anim-cfg-{}.json",
            std::process::id()
        ));
        let mut cfg = GlassConfig::default();
        cfg.animations.enabled = true;
        cfg.animations.dock_magnification = false;
        cfg.animations.launch_bounce = true;
        cfg.animations.island_morph = true;
        cfg.animations.minimize_genie = true;
        cfg.animations.close_animation = true;
        cfg.animations.speed = 1.75;

        save_config_to(&file, &cfg).unwrap();
        let loaded = load_config_from(&file);
        assert_eq!(loaded, cfg);
        let _ = fs::remove_file(&file);
    }
}
