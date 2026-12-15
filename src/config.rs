//! %APPDATA%\GlassShell\config.json (or %GLASSSHELL_CONFIG_DIR%\config.json when overridden).

use serde_json::{json, Map, Value};

#[derive(Clone)]
pub struct Config {
    pub pinned: Vec<String>,
    pub dock_enabled: bool,
    pub icon_size: f64,
    pub magnify: f64,
    /// Gap between the dock and the bottom of the screen, in DIPs (0: the plate touches the edge).
    pub dock_gap: f64,
    pub hide_taskbar: bool,
    pub genie: bool,
    /// Put every app icon on a rounded squircle tile.
    pub icon_tiles: bool,
    /// Slide the dock away until the pointer touches the bottom edge (no space reserved for it).
    pub auto_hide: bool,
    /// Show text tooltip above dock icons on hover (off by default for a clean look).
    pub show_hover_labels: bool,
    /// Red unread badges from window titles and Action Center toasts.
    pub badges: bool,
    /// Dock item key → image or exe the user picked as its icon (right-click → Change Icon…).
    pub icon_overrides: Map<String, Value>,
    /// Up to 3 apps that ran unpinned and quit, newest first ({Key, Launch, Exe, Aumid, Name}).
    pub recent: Vec<Value>,
    pub show_recents: bool,
    /// Hovering an app with two or more windows fans their snapshots out above its icon.
    pub window_fan: bool,
    /// A Downloads folder item before the Trash; click lists the newest files.
    pub downloads_stack: bool,
    /// A Batteries tile before Downloads: the charge of wireless mice, keyboards and headsets.
    pub dock_batteries: bool,
    /// Show a dock on secondary monitors, in addition to the primary monitor.
    pub secondary_docks: bool,
    /// How long the Genie minimize takes, in ms.
    pub genie_ms: f64,
    /// How long the Genie restore takes, in ms.
    pub genie_restore_ms: f64,
    /// Multiplier on how fast icons grow and shrink under the pointer.
    pub magnify_speed: f64,
    /// How long a hidden dock lingers after the pointer leaves, in ms.
    pub hide_delay_ms: f64,
    /// Multiplier on how fast an auto-hiding dock slides in and out.
    pub hide_speed: f64,
    /// Snap instead of animating: magnification, auto-hide and a very short minimize.
    pub reduce_motion: bool,
    /// The dock's glass shows the app windows behind it, captured live (backdrop.rs).
    pub live_glass: bool,
    /// An app's icon bounces while it starts.
    pub launch_bounce: bool,
    /// A colour laid over the dock's glass: "none", "auto", "dark", "light" or "color".
    pub dock_tint: String,
    /// For "color": cyan, blue, purple, pink, orange, green, or any "#RRGGBB".
    pub dock_tint_color: String,
    /// How strong the tint is, 0 to 1.
    pub dock_tint_strength: f64,
    /// Dynamic Island master toggle (top-center morphing Liquid Glass pill).
    pub island_enabled: bool,
    /// Distance from top of primary monitor to the Dynamic Island, in DIPs.
    pub island_top_gap: f64,
    /// Dynamic Island idle look: "pill", "clock", or "weather".
    pub island_idle_style: String,
    /// Show live media playback controls (SMTC) in the Dynamic Island.
    pub island_media: bool,
    /// Show weather in the Dynamic Island.
    pub island_weather: bool,
    /// Optional weather city (blank = auto/IP or disabled).
    pub island_weather_city: String,
    /// Show transient Volume / Battery / Timer HUDs in the Dynamic Island.
    pub island_hud: bool,
    /// Interface language: "auto", "en", "id" or "zh-CN".
    pub language: String,
    pub interface_font: String,
    /// Keys we don't know survive a save.
    extra: Map<String, Value>,
}

/// Allowed ranges (min, max) of the numeric settings.
pub const ICON_SIZE: (f64, f64) = (16.0, 128.0);
pub const MAGNIFY: (f64, f64) = (1.0, 3.0);
pub const GENIE_MS: (f64, f64) = (150.0, 1500.0);
pub const HIDE_DELAY_MS: (f64, f64) = (0.0, 2000.0);
pub const SPEED: (f64, f64) = (0.25, 4.0);
pub const DOCK_GAP: (f64, f64) = (0.0, 24.0);
pub const ISLAND_TOP_GAP: (f64, f64) = (4.0, 36.0);

pub const ISLAND_STYLES: [&str; 3] = ["pill", "clock", "weather"];

impl Config {
    /// Per-frame smoothing factor for a rate (1/s) scaled by a speed setting; 1 = jump there now.
    pub fn ease(&self, dt: f64, rate: f64, speed: f64) -> f64 {
        if self.reduce_motion {
            1.0
        } else {
            1.0 - (-dt * rate * speed).exp()
        }
    }

    /// Genie length in seconds for a minimize (false) or a restore (true).
    pub fn genie_secs(&self, restore: bool) -> f64 {
        if self.reduce_motion {
            return 0.15;
        }
        let ms = if restore { self.genie_restore_ms } else { self.genie_ms };
        ms.clamp(GENIE_MS.0, GENIE_MS.1) / 1000.0
    }
}

pub fn dir() -> String {
    if let Ok(override_dir) = std::env::var("GLASSSHELL_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        if !appdata.trim().is_empty() {
            return format!("{appdata}\\GlassShell");
        }
    }
    std::env::temp_dir().join("GlassShell").to_string_lossy().into_owned()
}

pub fn local_dir() -> String {
    if let Ok(override_dir) = std::env::var("GLASSSHELL_CONFIG_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return format!("{trimmed}\\local");
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        if !local.trim().is_empty() {
            return format!("{local}\\GlassShell");
        }
    }
    std::env::temp_dir().join("GlassShell\\local").to_string_lossy().into_owned()
}

pub fn path() -> String {
    format!("{}\\config.json", dir())
}

/// Values of DockTint.
pub const TINTS: [&str; 5] = ["none", "auto", "dark", "light", "color"];
/// Named DockTintColor values.
pub const TINT_COLORS: [(&str, (u8, u8, u8)); 6] = [
    ("cyan", (46, 196, 246)),
    ("blue", (10, 132, 255)),
    ("purple", (191, 90, 242)),
    ("pink", (255, 55, 95)),
    ("orange", (255, 159, 10)),
    ("green", (48, 209, 88)),
];

/// A DockTintColor as RGB: a name from TINT_COLORS or "#RRGGBB".
pub fn tint_rgb(s: &str) -> Option<(u8, u8, u8)> {
    if let Some(&(_, c)) = TINT_COLORS.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)) {
        return Some(c);
    }
    let h = s.strip_prefix('#')?;
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some((p(0)?, p(2)?, p(4)?))
}

impl Config {
    /// The colour laid over the dock's glass (RGBA), or None for clear glass.
    pub fn dock_tint_rgba(&self, system_dark: bool) -> Option<(u8, u8, u8, u8)> {
        const DARK: (u8, u8, u8) = (22, 28, 38);
        const LIGHT: (u8, u8, u8) = (246, 249, 252);
        let rgb = match self.dock_tint.as_str() {
            "auto" => if system_dark { DARK } else { LIGHT },
            "dark" => DARK,
            "light" => LIGHT,
            "color" => tint_rgb(&self.dock_tint_color)?,
            _ => return None,
        };
        let a = (self.dock_tint_strength.clamp(0.0, 1.0) * 255.0).round() as u8;
        (a > 0).then_some((rgb.0, rgb.1, rgb.2, a))
    }
}

impl Default for Config {
    fn default() -> Self {
        Config {
            pinned: [
                r"shell:AppsFolder\Microsoft.Windows.Explorer",
                r"shell:AppsFolder\Chrome",
                r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App",
                r"shell:AppsFolder\Microsoft.VisualStudioCode",
                r"shell:AppsFolder\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            dock_enabled: true,
            icon_size: 52.0,
            magnify: 1.75,
            dock_gap: 8.0,
            hide_taskbar: true,
            genie: true,
            icon_tiles: false,
            auto_hide: false,
            show_hover_labels: false,
            badges: true,
            icon_overrides: Map::new(),
            recent: Vec::new(),
            show_recents: true,
            window_fan: true,
            downloads_stack: true,
            dock_batteries: false,
            secondary_docks: true,
            genie_ms: 500.0,
            genie_restore_ms: 450.0,
            magnify_speed: 1.0,
            hide_delay_ms: 350.0,
            hide_speed: 1.0,
            reduce_motion: false,
            live_glass: true,
            launch_bounce: true,
            dock_tint: "none".into(),
            dock_tint_color: "cyan".into(),
            dock_tint_strength: 0.35,
            island_enabled: true,
            island_top_gap: 10.0,
            island_idle_style: "clock".into(),
            island_media: true,
            island_weather: true,
            island_weather_city: String::new(),
            island_hud: true,
            language: "auto".into(),
            interface_font: "auto".into(),
            extra: Map::new(),
        }
    }
}

fn write_atomic(s: &str) {
    let dst = path();
    let tmp = format!("{dst}.tmp");
    if std::fs::write(&tmp, s).is_err() {
        return;
    }
    if std::fs::rename(&tmp, &dst).is_ok() {
        return;
    }
    // Windows fs::rename fails when destination exists or is briefly open; MoveFileExW replaces atomically.
    let src_w = crate::shell::wide(&tmp);
    let dst_w = crate::shell::wide(&dst);
    let moved = unsafe {
        windows::Win32::Storage::FileSystem::MoveFileExW(
            windows::core::PCWSTR(src_w.as_ptr()),
            windows::core::PCWSTR(dst_w.as_ptr()),
            windows::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING
                | windows::Win32::Storage::FileSystem::MOVEFILE_WRITE_THROUGH,
        )
        .is_ok()
    };
    if !moved {
        let _ = std::fs::remove_file(&tmp);
    }
}

impl Config {
    pub fn load() -> Config {
        let p = path();
        match std::fs::read_to_string(&p) {
            Ok(raw) => {
                let parsed = serde_json::from_str::<Value>(raw.trim_start_matches('\u{feff}')).ok();
                if let Some(c) = Self::from_value(parsed) {
                    return c;
                }
                // File exists but is invalid JSON: preserve user's file & save a backup rather than wiping it.
                let _ = std::fs::write(format!("{p}.bak"), &raw);
                Config::default()
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let c = Config::default();
                c.save();
                c
            }
            Err(_) => {
                // Transient I/O / lock error: fall back to defaults in memory without overwriting config.json.
                Config::default()
            }
        }
    }

    pub fn from_value(value: Option<Value>) -> Option<Config> {
        let mut c = Config::default();
        let Some(Value::Object(mut v)) = value else { return None };
        let mut b = |k: &str, d: &mut bool| {
            if let Some(x) = v.remove(k).and_then(|x| x.as_bool()) {
                *d = x;
            }
        };
        b("DockEnabled", &mut c.dock_enabled);
        b("HideTaskbar", &mut c.hide_taskbar);
        b("Genie", &mut c.genie);
        b("IconTiles", &mut c.icon_tiles);
        b("AutoHide", &mut c.auto_hide);
        b("ShowHoverLabels", &mut c.show_hover_labels);
        b("Badges", &mut c.badges);
        b("ShowRecents", &mut c.show_recents);
        b("WindowFan", &mut c.window_fan);
        b("DownloadsStack", &mut c.downloads_stack);
        b("DockBatteries", &mut c.dock_batteries);
        b("SecondaryDocks", &mut c.secondary_docks);
        b("ReduceMotion", &mut c.reduce_motion);
        b("DockLiquidGlass", &mut c.live_glass);
        b("LiveGlass", &mut c.live_glass);
        b("LaunchBounce", &mut c.launch_bounce);
        b("IslandEnabled", &mut c.island_enabled);
        b("IslandMedia", &mut c.island_media);
        b("IslandWeather", &mut c.island_weather);
        b("IslandHud", &mut c.island_hud);

        let mut f = |k: &str, d: &mut f64, lo: f64, hi: f64| {
            if let Some(x) = v.remove(k).and_then(|x| x.as_f64()) {
                *d = x.clamp(lo, hi);
            }
        };
        f("IconSize", &mut c.icon_size, ICON_SIZE.0, ICON_SIZE.1);
        f("Magnify", &mut c.magnify, MAGNIFY.0, MAGNIFY.1);
        f("DockGap", &mut c.dock_gap, DOCK_GAP.0, DOCK_GAP.1);
        f("GenieDuration", &mut c.genie_ms, GENIE_MS.0, GENIE_MS.1);
        f("GenieRestoreDuration", &mut c.genie_restore_ms, GENIE_MS.0, GENIE_MS.1);
        f("MagnifySpeed", &mut c.magnify_speed, SPEED.0, SPEED.1);
        f("AutoHideDelay", &mut c.hide_delay_ms, HIDE_DELAY_MS.0, HIDE_DELAY_MS.1);
        f("AutoHideSpeed", &mut c.hide_speed, SPEED.0, SPEED.1);
        f("DockTintStrength", &mut c.dock_tint_strength, 0.0, 1.0);
        f("IslandTopGap", &mut c.island_top_gap, ISLAND_TOP_GAP.0, ISLAND_TOP_GAP.1);

        if let Some(Value::String(face)) = v.remove("InterfaceFont") {
            c.interface_font = face;
        }
        if let Some(Value::String(city)) = v.remove("IslandWeatherCity") {
            c.island_weather_city = city;
        }
        if let Some(s) = v.remove("IslandIdleStyle").and_then(|x| x.as_str().map(String::from)) {
            if ISLAND_STYLES.contains(&s.as_str()) {
                c.island_idle_style = s;
            }
        }
        if let Some(l) = v.remove("Language").and_then(|x| x.as_str().map(String::from)) {
            if crate::i18n::LANGUAGES.iter().any(|&(code, _)| code == l) {
                c.language = l;
            }
        }
        if let Some(s) = v.remove("DockTint").and_then(|x| x.as_str().map(String::from)) {
            if TINTS.contains(&s.as_str()) {
                c.dock_tint = s;
            }
        }
        if let Some(s) = v.remove("DockTintColor").and_then(|x| x.as_str().map(String::from)) {
            if tint_rgb(&s).is_some() {
                c.dock_tint_color = s;
            }
        }
        if let Some(Value::Array(r)) = v.remove("Recent") {
            c.recent = r.into_iter().filter(|x| x.get("Key").and_then(|k| k.as_str()).is_some()).collect();
        }
        if let Some(Value::Object(o)) = v.remove("IconOverrides") {
            c.icon_overrides = o;
        }
        if let Some(Value::Array(p)) = v.remove("Pinned") {
            c.pinned = p.iter().filter_map(|s| s.as_str().map(String::from)).collect();
        }
        c.extra = v;
        Some(c)
    }

    pub fn extra_str(&self, key: &str) -> Option<String> {
        self.extra.get(key).and_then(|v| v.as_str()).map(String::from)
    }

    /// Reset all preferences to defaults while preserving user data (`pinned`, `icon_overrides`,
    /// `recent`, and unknown/extra keys such as `DownloadsFolder`).
    pub fn reset_preferences(&mut self) {
        let pinned = std::mem::take(&mut self.pinned);
        let icon_overrides = std::mem::take(&mut self.icon_overrides);
        let recent = std::mem::take(&mut self.recent);
        let extra = std::mem::take(&mut self.extra);
        *self = Config::default();
        self.pinned = pinned;
        self.icon_overrides = icon_overrides;
        self.recent = recent;
        self.extra = extra;
    }

    pub fn to_value(&self) -> Value {
        let mut m = self.extra.clone();
        let fields = json!({
            "DockEnabled": self.dock_enabled,
            "Pinned": self.pinned,
            "IconSize": self.icon_size,
            "Magnify": self.magnify,
            "DockGap": self.dock_gap,
            "HideTaskbar": self.hide_taskbar,
            "Genie": self.genie,
            "GenieDuration": self.genie_ms,
            "GenieRestoreDuration": self.genie_restore_ms,
            "IconTiles": self.icon_tiles,
            "AutoHide": self.auto_hide,
            "ShowHoverLabels": self.show_hover_labels,
            "Badges": self.badges,
            "IconOverrides": self.icon_overrides,
            "Recent": self.recent,
            "ShowRecents": self.show_recents,
            "WindowFan": self.window_fan,
            "DownloadsStack": self.downloads_stack,
            "DockBatteries": self.dock_batteries,
            "SecondaryDocks": self.secondary_docks,
            "MagnifySpeed": self.magnify_speed,
            "AutoHideDelay": self.hide_delay_ms,
            "AutoHideSpeed": self.hide_speed,
            "ReduceMotion": self.reduce_motion,
            "LiveGlass": self.live_glass,
            "LaunchBounce": self.launch_bounce,
            "DockTint": self.dock_tint,
            "DockTintColor": self.dock_tint_color,
            "DockTintStrength": self.dock_tint_strength,
            "Language": self.language,
            "InterfaceFont": self.interface_font,
        });
        if let Value::Object(f) = fields {
            m.extend(f);
        }
        m.insert("IslandEnabled".into(), json!(self.island_enabled));
        m.insert("IslandTopGap".into(), json!(self.island_top_gap));
        m.insert("IslandIdleStyle".into(), json!(self.island_idle_style));
        m.insert("IslandMedia".into(), json!(self.island_media));
        m.insert("IslandWeather".into(), json!(self.island_weather));
        m.insert("IslandWeatherCity".into(), json!(self.island_weather_city));
        m.insert("IslandHud".into(), json!(self.island_hud));
        Value::Object(m)
    }

    pub fn save(&self) {
        let val = self.to_value();
        let _ = std::fs::create_dir_all(dir());
        if let Ok(s) = serde_json::to_string_pretty(&val) {
            write_atomic(&s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tint_defaults_clear_and_parses_colours() {
        let mut c = Config::default();
        assert_eq!(c.dock_tint_rgba(true), None);
        c.dock_tint = "auto".into();
        assert!(c.dock_tint_rgba(true).is_some());
        assert!(c.dock_tint_rgba(false).is_some());
        c.dock_tint = "color".into();
        c.dock_tint_color = "#FF8000".into();
        c.dock_tint_strength = 1.0;
        assert_eq!(c.dock_tint_rgba(false), Some((255, 128, 0, 255)));
        c.dock_tint_strength = 0.0;
        assert_eq!(c.dock_tint_rgba(false), None);
        assert_eq!(tint_rgb("Cyan"), Some((46, 196, 246)));
        assert_eq!(tint_rgb("Purple"), Some((191, 90, 242)));
        assert_eq!(tint_rgb("#12345"), None);
        assert_eq!(tint_rgb("nope"), None);
    }

    #[test]
    fn glassshell_fields_round_trip_and_clamp() {
        let mut c = Config::default();
        assert!(c.dock_enabled);
        assert!(c.island_enabled);
        assert!(!c.show_hover_labels);
        assert_eq!(c.genie_ms, 500.0);
        assert_eq!(c.genie_restore_ms, 450.0);
        c.genie_ms = 800.0;
        c.genie_restore_ms = 300.0;
        c.island_idle_style = "weather".into();
        c.island_weather_city = "London".into();
        c.show_hover_labels = true;
        let back = Config::from_value(Some(c.to_value())).unwrap();
        assert_eq!(back.genie_ms, 800.0);
        assert_eq!(back.genie_restore_ms, 300.0);
        assert_eq!(back.island_idle_style, "weather");
        assert_eq!(back.island_weather_city, "London");
        assert!(back.show_hover_labels);

        let clamped = Config::from_value(Some(json!({
            "GenieDuration": 50.0,
            "GenieRestoreDuration": 9999.0,
            "IslandTopGap": 200.0,
        })))
        .unwrap();
        assert_eq!(clamped.genie_ms, 150.0);
        assert_eq!(clamped.genie_restore_ms, 1500.0);
        assert_eq!(clamped.island_top_gap, 36.0);
        assert!((clamped.genie_secs(false) - 0.15).abs() < 1e-6);
        assert!((clamped.genie_secs(true) - 1.50).abs() < 1e-6);
    }

    #[test]
    fn live_glass_default_on_and_takes_guessed_name() {
        assert!(Config::default().live_glass);
        let guessed = Config::from_value(Some(json!({ "DockLiquidGlass": false }))).unwrap();
        assert!(!guessed.live_glass);
        let both = Config::from_value(Some(json!({ "DockLiquidGlass": false, "LiveGlass": true }))).unwrap();
        assert!(both.live_glass);
    }

    #[test]
    fn reset_preferences_preserves_pinned_overrides_recent_and_extra() {
        let mut c = Config::from_value(Some(json!({
            "Pinned": ["C:\\App.exe"],
            "IconSize": 96.0,
            "DownloadsFolder": "D:\\Downloads",
            "IconOverrides": { "pin:c:\\app.exe": "C:\\icon.png" },
            "Recent": [{ "Key": "run:foo", "Launch": "C:\\Foo.exe" }],
        })))
        .unwrap();
        c.reset_preferences();
        assert_eq!(c.icon_size, Config::default().icon_size);
        assert_eq!(c.pinned, vec!["C:\\App.exe"]);
        assert_eq!(c.extra_str("DownloadsFolder").as_deref(), Some("D:\\Downloads"));
        assert!(c.icon_overrides.contains_key("pin:c:\\app.exe"));
        assert_eq!(c.recent.len(), 1);
    }
}
