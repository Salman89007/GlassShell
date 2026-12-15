//! GlassShell Dynamic Island — top-center morphing Liquid Glass pill.
//!
//! Features:
//! - Critically-damped spring transitions (respects `reduce_motion`)
//! - Live Windows SMTC Media Player (Chrome, Spotify, Edge, etc.): album art, title/artist,
//!   animated equalizer bars, and clickable Prev / Play-Pause / Next controls
//! - Live Weather via Open-Meteo (background fetch, never blocks UI)
//! - Transient Volume HUD whenever system volume changes
//! - Auto-hides cleanly in fullscreen apps/games; sleeps with 0% CPU when idle

use std::cell::Cell;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tiny_skia::{
    Color, FillRule, FilterQuality, GradientStop, LinearGradient, Mask, Paint, PathBuilder, Pixmap,
    PixmapPaint, Point, SpreadMode, Stroke, Transform,
};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::config::Config;
use crate::display::Display;
use crate::gfx::{self, Font, Surface};
use crate::{push, Ev};

const TIMER_POLL: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_CAPTURECHANGED: u32 = 0x0215;

static ISLAND_STOP: AtomicBool = AtomicBool::new(false);

fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(b, g, r, a)
}

const CYAN: (u8, u8, u8) = (46, 196, 246);
const CYAN_HI: (u8, u8, u8) = (110, 224, 255);

// ------------------------------------------------------------------ spring physics

#[derive(Clone, Copy, Debug)]
pub struct Spring {
    pub value: f64,
    pub velocity: f64,
    pub target: f64,
}

impl Spring {
    pub fn new(initial: f64) -> Self {
        Self { value: initial, velocity: 0.0, target: initial }
    }

    /// Critically-damped spring step (`omega` ~ 18 rad/s for snappy Liquid Glass morph).
    pub fn step(&mut self, dt: f64, omega: f64, snap: bool) -> bool {
        if snap || ((self.value - self.target).abs() < 0.08 && self.velocity.abs() < 0.25) {
            let moved = (self.value - self.target).abs() > 1e-4;
            self.value = self.target;
            self.velocity = 0.0;
            return moved;
        }
        let dt = dt.clamp(0.0, 0.05);
        if dt == 0.0 {
            return false;
        }
        let x = self.value - self.target;
        let exp = (-omega * dt).exp();
        let next_x = (x + (self.velocity + omega * x) * dt) * exp;
        let next_v = (self.velocity - (self.velocity + omega * x) * omega * dt) * exp;
        self.value = self.target + next_x;
        self.velocity = next_v;
        true
    }

    pub fn settled(&self) -> bool {
        (self.value - self.target).abs() < 0.08 && self.velocity.abs() < 0.25
    }
}

// ------------------------------------------------------------------ SMTC media worker

#[derive(Clone)]
pub struct MediaInfo {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub art: Option<Arc<Pixmap>>,
}

#[derive(Clone, Copy)]
enum MediaCmd {
    Prev,
    Toggle,
    Next,
}

static MEDIA: Mutex<Option<MediaInfo>> = Mutex::new(None);
static MEDIA_GEN: AtomicU64 = AtomicU64::new(0);
static MEDIA_WANT: AtomicBool = AtomicBool::new(false);
static MEDIA_KICK: AtomicBool = AtomicBool::new(false);
static MEDIA_STARTED: OnceLock<()> = OnceLock::new();

fn smtc_session() -> Option<windows::Media::Control::GlobalSystemMediaTransportControlsSession> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager;
    let mgr = GlobalSystemMediaTransportControlsSessionManager::RequestAsync().ok()?.get().ok()?;
    mgr.GetCurrentSession().ok()
}

fn read_smtc(prev: Option<&MediaInfo>) -> Option<MediaInfo> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status;
    use windows::Storage::Streams::DataReader;
    let s = smtc_session()?;
    let props = s.TryGetMediaPropertiesAsync().ok()?.get().ok()?;
    let title = props.Title().ok()?.to_string();
    if title.trim().is_empty() {
        return None;
    }
    let mut artist = props.Artist().map(|a| a.to_string()).unwrap_or_default();
    if artist.trim().is_empty() {
        let id = s.SourceAppUserModelId().map(|a| a.to_string()).unwrap_or_default();
        artist = crate::shell::friendly_name(None, Some(&id), &id);
    }
    let playing = s
        .GetPlaybackInfo()
        .and_then(|i| i.PlaybackStatus())
        .is_ok_and(|st| st == Status::Playing);
    let art = match prev.filter(|m| m.title == title && m.artist == artist && m.art.is_some()) {
        Some(m) => m.art.clone(),
        None => (|| -> Option<Arc<Pixmap>> {
            let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.get().ok()?;
            let size_u64 = stream.Size().ok()?;
            if size_u64 == 0 || size_u64 > (6 << 20) {
                return None;
            }
            let size = size_u64 as u32;
            let reader = DataReader::CreateDataReader(&stream).ok()?;
            let loaded = reader.LoadAsync(size).ok()?.get().ok()? as usize;
            if loaded == 0 {
                return None;
            }
            let mut buf = vec![0u8; loaded];
            reader.ReadBytes(&mut buf).ok()?;
            gfx::image_bytes(&buf, 128).map(Arc::new)
        })(),
    };
    Some(MediaInfo { title, artist, playing, art })
}

fn ensure_media_worker(want: bool) {
    MEDIA_WANT.store(want, Ordering::Relaxed);
    if want && MEDIA_STARTED.set(()).is_ok() {
        let _ = std::thread::Builder::new().name("island-smtc".into()).spawn(|| {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            while !ISLAND_STOP.load(Ordering::Relaxed) {
                if MEDIA_WANT.load(Ordering::Relaxed) {
                    MEDIA_KICK.store(false, Ordering::Relaxed);
                    let prev = MEDIA.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let next = read_smtc(prev.as_ref());
                    let changed = match (&prev, &next) {
                        (None, None) => false,
                        (Some(a), Some(b)) => {
                            a.title != b.title || a.artist != b.artist || a.playing != b.playing || a.art.is_some() != b.art.is_some()
                        }
                        _ => true,
                    };
                    if changed {
                        *MEDIA.lock().unwrap_or_else(|e| e.into_inner()) = next;
                        MEDIA_GEN.fetch_add(1, Ordering::Relaxed);
                    }
                    for _ in 0..16 {
                        if ISLAND_STOP.load(Ordering::Relaxed) || MEDIA_KICK.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            if com {
                unsafe { CoUninitialize() };
            }
        });
    }
}

fn send_media_cmd(cmd: MediaCmd) {
    let _ = std::thread::Builder::new().name("island-smtc-cmd".into()).spawn(move || {
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        if let Some(s) = smtc_session() {
            let _ = match cmd {
                MediaCmd::Prev => s.TrySkipPreviousAsync().and_then(|op| op.get()),
                MediaCmd::Toggle => s.TryTogglePlayPauseAsync().and_then(|op| op.get()),
                MediaCmd::Next => s.TrySkipNextAsync().and_then(|op| op.get()),
            };
        }
        MEDIA_KICK.store(true, Ordering::Relaxed);
        if com {
            unsafe { CoUninitialize() };
        }
    });
}

// ------------------------------------------------------------------ Background volume worker (keeps Core Audio RPC off UI thread)

const VOL_NONE: u32 = u32::MAX;
static VOL_BITS: AtomicU32 = AtomicU32::new(VOL_NONE);
static VOL_GEN: AtomicU64 = AtomicU64::new(0);
static VOL_WANT: AtomicBool = AtomicBool::new(false);
static VOL_STARTED: OnceLock<()> = OnceLock::new();

fn ensure_vol_worker(want: bool) {
    VOL_WANT.store(want, Ordering::Relaxed);
    if want && VOL_STARTED.set(()).is_ok() {
        let _ = std::thread::Builder::new().name("island-vol".into()).spawn(|| {
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            while !ISLAND_STOP.load(Ordering::Relaxed) {
                if VOL_WANT.load(Ordering::Relaxed) {
                    let bits = crate::sysctl::volume().map(f32::to_bits).unwrap_or(VOL_NONE);
                    let prev = VOL_BITS.swap(bits, Ordering::Relaxed);
                    if prev != bits {
                        VOL_GEN.fetch_add(1, Ordering::Relaxed);
                    }
                    std::thread::sleep(Duration::from_millis(200));
                } else {
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            if com {
                unsafe { CoUninitialize() };
            }
        });
    }
}

// ------------------------------------------------------------------ Open-Meteo weather worker

#[derive(Clone)]
struct WeatherInfo {
    temp_c: i32,
    label: &'static str,
}

static WEATHER: Mutex<Option<WeatherInfo>> = Mutex::new(None);
static WEATHER_GEN: AtomicU64 = AtomicU64::new(0);
static WEATHER_CITY: Mutex<String> = Mutex::new(String::new());
static WEATHER_WANT: AtomicBool = AtomicBool::new(false);
static WEATHER_KICK: AtomicBool = AtomicBool::new(false);
static WEATHER_STARTED: OnceLock<()> = OnceLock::new();

fn wmo_short(code: u64) -> &'static str {
    match code {
        0 => "Clear",
        1..=3 => "Cloudy",
        45 | 48 => "Fog",
        51..=67 | 80..=82 => "Rain",
        71..=77 | 85..=86 => "Snow",
        95..=99 => "Storm",
        _ => "Fair",
    }
}

fn fetch_weather_once(city: &str) -> Option<WeatherInfo> {
    let (lat, lon) = if !city.trim().is_empty() {
        let encoded: String = city
            .trim()
            .bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
                b' ' => "%20".into(),
                _ => format!("%{b:02X}"),
            })
            .collect();
        let (status, body) = crate::http::get(
            "geocoding-api.open-meteo.com",
            &format!("/v1/search?name={encoded}&count=1&format=json"),
            "Accept: application/json\r\n",
        )
        .ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(&body).ok()?;
        let r = v.get("results")?.as_array()?.first()?;
        (r.get("latitude")?.as_f64()?, r.get("longitude")?.as_f64()?)
    } else {
        // Lightweight IP geolocation fallback when no city is specified
        let (status, body) = crate::http::get("ipwho.is", "/", "Accept: application/json\r\n").ok()?;
        if !(200..300).contains(&status) {
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(&body).ok()?;
        (v.get("latitude")?.as_f64()?, v.get("longitude")?.as_f64()?)
    };

    let path = format!("/v1/forecast?latitude={lat:.3}&longitude={lon:.3}&current=temperature_2m,weather_code");
    let (status, body) = crate::http::get("api.open-meteo.com", &path, "Accept: application/json\r\n").ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    let cur = v.get("current")?;
    let temp = cur.get("temperature_2m")?.as_f64()?.round() as i32;
    let code = cur.get("weather_code").and_then(|c| c.as_u64()).unwrap_or(0);
    Some(WeatherInfo { temp_c: temp, label: wmo_short(code) })
}

fn ensure_weather_worker(want: bool, city: &str) {
    let prev_want = WEATHER_WANT.swap(want, Ordering::Relaxed);
    if !want && prev_want {
        *WEATHER.lock().unwrap_or_else(|e| e.into_inner()) = None;
        WEATHER_GEN.fetch_add(1, Ordering::Relaxed);
    }
    {
        let mut c = WEATHER_CITY.lock().unwrap_or_else(|e| e.into_inner());
        if *c != city {
            *c = city.to_string();
            *WEATHER.lock().unwrap_or_else(|e| e.into_inner()) = None;
            WEATHER_GEN.fetch_add(1, Ordering::Relaxed);
            WEATHER_KICK.store(true, Ordering::Relaxed);
        } else if want && !prev_want {
            WEATHER_KICK.store(true, Ordering::Relaxed);
        }
    }
    if want && WEATHER_STARTED.set(()).is_ok() {
        let _ = std::thread::Builder::new().name("island-weather".into()).spawn(|| {
            let mut fail_backoff_secs = 15u64;
            while !ISLAND_STOP.load(Ordering::Relaxed) {
                let wait_secs = if WEATHER_WANT.load(Ordering::Relaxed) {
                    WEATHER_KICK.store(false, Ordering::Relaxed);
                    let city = WEATHER_CITY.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    if let Some(info) = fetch_weather_once(&city) {
                        *WEATHER.lock().unwrap_or_else(|e| e.into_inner()) = Some(info);
                        WEATHER_GEN.fetch_add(1, Ordering::Relaxed);
                        fail_backoff_secs = 15;
                        900 // 15 minutes on success
                    } else {
                        let w = fail_backoff_secs;
                        fail_backoff_secs = (fail_backoff_secs * 2).min(300);
                        w
                    }
                } else {
                    5
                };
                for _ in 0..wait_secs {
                    if ISLAND_STOP.load(Ordering::Relaxed) || WEATHER_KICK.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
        });
    }
}

// ------------------------------------------------------------------ Dynamic Island window & UI

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IslandMode {
    IdleMinimal,
    IdleClock,
    IdleWeather,
    MediaCompact,
    MediaExpanded,
    VolumeHud,
}

#[derive(Clone, Debug)]
pub enum IslandEv {
    Poll,
    MouseMove(f32, f32),
    MouseLeave,
    Click(f32, f32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HitId {
    Prev,
    PlayPause,
    Next,
    Pill,
}

struct HitBox {
    id: HitId,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

thread_local! {
    static TRACKING: Cell<bool> = const { Cell::new(false) };
    static PRESSED_IN: Cell<bool> = const { Cell::new(false) };
}

pub struct Island {
    pub hwnd: HWND,
    pub awake: bool,
    cfg: Config,
    display: Display,
    surface: Option<Surface>,
    w_spring: Spring,
    h_spring: Spring,
    r_spring: Spring,
    hovered: bool,
    hovered_btn: Option<HitId>,
    hits: Vec<HitBox>,
    media: Option<MediaInfo>,
    media_gen: u64,
    weather: Option<WeatherInfo>,
    weather_gen: u64,
    last_vol: Option<f32>,
    vol_anchor: Option<f32>,
    vol_gen: u64,
    vol_hud_until: Option<Instant>,
    last_minute: u16,
    last_tick: Instant,
    wave_phase: f64,
    hidden_fullscreen: bool,
    visible: bool,
    dirty: bool,
}

impl Island {
    pub fn new(cfg: &Config) -> Self {
        let hwnd = create_window();
        let display = Display::primary();
        let initial_mode = match cfg.island_idle_style.as_str() {
            "pill" => IslandMode::IdleMinimal,
            "weather" if cfg.island_weather => IslandMode::IdleWeather,
            _ => IslandMode::IdleClock,
        };
        let (tw, th, tr) = target_dims(initial_mode);
        let mut island = Island {
            hwnd,
            awake: false,
            cfg: cfg.clone(),
            display,
            surface: None,
            w_spring: Spring::new(tw),
            h_spring: Spring::new(th),
            r_spring: Spring::new(tr),
            hovered: false,
            hovered_btn: None,
            hits: Vec::new(),
            media: None,
            media_gen: u64::MAX,
            weather: None,
            weather_gen: u64::MAX,
            last_vol: None,
            vol_anchor: None,
            vol_gen: u64::MAX,
            vol_hud_until: None,
            last_minute: 99,
            last_tick: Instant::now(),
            wave_phase: 0.0,
            hidden_fullscreen: false,
            visible: false,
            dirty: true,
        };
        island.apply_config(cfg);
        island
    }

    fn wake(&mut self) {
        if !self.visible {
            return;
        }
        if !self.awake {
            self.last_tick = Instant::now();
            self.awake = true;
        }
    }

    pub fn apply_config(&mut self, cfg: &Config) {
        self.cfg = cfg.clone();
        ensure_media_worker(cfg.island_enabled && cfg.island_media);
        ensure_weather_worker(
            cfg.island_enabled && cfg.island_weather && cfg.island_idle_style == "weather",
            &cfg.island_weather_city,
        );
        ensure_vol_worker(cfg.island_enabled && cfg.island_hud);
        if !cfg.island_media {
            self.media = None;
        }
        if !cfg.island_weather {
            self.weather = None;
        }
        if !cfg.island_hud {
            self.vol_hud_until = None;
        }
        self.sync_visibility();
        if self.visible {
            self.dirty = true;
            self.wake();
        }
    }

    pub fn set_fullscreen_hidden(&mut self, hidden: bool) {
        if self.hidden_fullscreen == hidden {
            return;
        }
        self.hidden_fullscreen = hidden;
        self.sync_visibility();
    }

    pub fn display_changed(&mut self) {
        self.display = Display::primary();
        self.surface = None;
        if self.visible {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
            self.dirty = true;
            self.wake();
        }
    }

    fn sync_visibility(&mut self) {
        let want = self.cfg.island_enabled && !self.hidden_fullscreen;
        if want == self.visible {
            return;
        }
        self.visible = want;
        if want {
            self.hovered = false;
            self.hovered_btn = None;
            TRACKING.set(false);
            PRESSED_IN.set(false);
            // Render before showing so we never flash a 1x1 blank or stale frame.
            let mode = self.mode(Instant::now());
            let (tw, th, tr) = target_dims(mode);
            self.w_spring = Spring::new(tw);
            self.h_spring = Spring::new(th);
            self.r_spring = Spring::new(tr);
            self.render(mode);
            unsafe {
                SetTimer(self.hwnd, TIMER_POLL, 250, None);
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            self.dirty = false;
            self.wake();
        } else {
            unsafe {
                let _ = KillTimer(self.hwnd, TIMER_POLL);
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.hovered = false;
            self.hovered_btn = None;
            TRACKING.set(false);
            PRESSED_IN.set(false);
            self.awake = false;
            self.surface = None;
        }
    }

    pub fn mode(&self, now: Instant) -> IslandMode {
        if self.cfg.island_hud && self.vol_hud_until.is_some_and(|t| now < t) {
            return IslandMode::VolumeHud;
        }
        if self.cfg.island_media && self.media.is_some() {
            return if self.hovered { IslandMode::MediaExpanded } else { IslandMode::MediaCompact };
        }
        match self.cfg.island_idle_style.as_str() {
            "pill" => IslandMode::IdleMinimal,
            "weather" if self.cfg.island_weather => IslandMode::IdleWeather,
            _ => IslandMode::IdleClock,
        }
    }

    pub fn handle(&mut self, ev: IslandEv) {
        if matches!(ev, IslandEv::MouseLeave) {
            TRACKING.set(false);
            PRESSED_IN.set(false);
            if self.hovered || self.hovered_btn.is_some() {
                self.hovered = false;
                self.hovered_btn = None;
                if self.visible {
                    self.dirty = true;
                    self.wake();
                }
            }
            return;
        }
        if !self.visible {
            return;
        }
        match ev {
            IslandEv::Poll => {
                let mut changed = false;
                let now = Instant::now();

                // Check SMTC media updates
                if self.cfg.island_media {
                    let g = MEDIA_GEN.load(Ordering::Relaxed);
                    if g != self.media_gen {
                        self.media_gen = g;
                        self.media = MEDIA.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        changed = true;
                    }
                } else if self.media.is_some() {
                    self.media = None;
                    changed = true;
                }

                // Check weather updates
                if self.cfg.island_weather {
                    let g = WEATHER_GEN.load(Ordering::Relaxed);
                    if g != self.weather_gen {
                        self.weather_gen = g;
                        self.weather = WEATHER.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        changed = true;
                    }
                } else if self.weather.is_some() {
                    self.weather = None;
                    changed = true;
                }

                // Check volume changes from background worker (zero COM/RPC on UI thread)
                if self.cfg.island_hud {
                    let g = VOL_GEN.load(Ordering::Relaxed);
                    if g != self.vol_gen {
                        self.vol_gen = g;
                        let bits = VOL_BITS.load(Ordering::Relaxed);
                        if bits != VOL_NONE {
                            let v = f32::from_bits(bits).clamp(0.0, 1.0);
                            if let Some(anchor) = self.vol_anchor {
                                if (v - anchor).abs() >= 0.008 {
                                    self.vol_hud_until = Some(now + Duration::from_millis(1600));
                                    self.vol_anchor = Some(v);
                                    changed = true;
                                }
                            } else {
                                // Initial reading establishes baseline without flashing HUD at startup.
                                self.vol_anchor = Some(v);
                            }
                            self.last_vol = Some(v);
                        }
                    }
                    if self.vol_hud_until.is_some_and(|t| now >= t) {
                        self.vol_hud_until = None;
                        self.vol_anchor = self.last_vol;
                        changed = true;
                    }
                }

                // Check clock minute tick
                let st = unsafe { GetLocalTime() };
                if st.wMinute != self.last_minute {
                    self.last_minute = st.wMinute;
                    changed = true;
                }

                if changed {
                    self.dirty = true;
                    self.wake();
                }
            }
            IslandEv::MouseMove(px, py) => {
                let (_, _, dpi) = self.display.dimensions();
                let x = px / dpi as f32;
                let y = py / dpi as f32;
                let was_hov = self.hovered;
                self.hovered = true;
                let btn = self.hits.iter().rev().find(|h| x >= h.x && x <= h.x + h.w && y >= h.y && y <= h.y + h.h).map(|h| h.id);
                if !was_hov || btn != self.hovered_btn {
                    self.hovered_btn = btn;
                    self.dirty = true;
                    self.wake();
                }
            }
            IslandEv::MouseLeave => unreachable!(),
            IslandEv::Click(px, py) => {
                let (_, _, dpi) = self.display.dimensions();
                let x = px / dpi as f32;
                let y = py / dpi as f32;
                if let Some(hit) = self.hits.iter().rev().find(|h| x >= h.x && x <= h.x + h.w && y >= h.y && y <= h.y + h.h) {
                    match hit.id {
                        HitId::Prev => send_media_cmd(MediaCmd::Prev),
                        HitId::PlayPause => send_media_cmd(MediaCmd::Toggle),
                        HitId::Next => send_media_cmd(MediaCmd::Next),
                        HitId::Pill => {
                            if self.media.is_none() {
                                push(Ev::OpenControlCenter);
                            }
                        }
                    }
                }
            }
        }
    }

    pub fn frame(&mut self) {
        if !self.visible {
            self.awake = false;
            return;
        }
        let now = Instant::now();
        let dt = now.saturating_duration_since(self.last_tick).as_secs_f64().clamp(0.0, 0.05);
        self.last_tick = now;

        let mode = self.mode(now);
        let (tw, th, tr) = target_dims(mode);
        self.w_spring.target = tw;
        self.h_spring.target = th;
        self.r_spring.target = tr;

        let snap = self.cfg.reduce_motion;
        let mut moving = false;
        moving |= self.w_spring.step(dt, 19.0, snap);
        moving |= self.h_spring.step(dt, 19.0, snap);
        moving |= self.r_spring.step(dt, 19.0, snap);

        let playing_anim = !snap
            && self.media.as_ref().is_some_and(|m| m.playing)
            && matches!(mode, IslandMode::MediaCompact | IslandMode::MediaExpanded);
        if playing_anim {
            self.wave_phase = (self.wave_phase + dt * 6.5) % std::f64::consts::TAU;
            moving = true;
        }

        if moving || self.dirty {
            self.dirty = false;
            self.render(mode);
        }

        self.awake = moving || !self.w_spring.settled() || !self.h_spring.settled();
    }

    fn render(&mut self, mode: IslandMode) {
        let (screen_w, _, dpi_f64) = self.display.dimensions();
        let dpi = dpi_f64 as f32;
        let pad = 6.0f32; // shadow / anti-alias breathing room
        let pw = self.w_spring.value as f32;
        let ph = self.h_spring.value as f32;
        let pr = (self.r_spring.value as f32).min(ph / 2.0);
        let win_w = pw + pad * 2.0;
        let win_h = ph + pad * 2.0;
        let wpx = (win_w * dpi).ceil().max(4.0) as u32;
        let hpx = (win_h * dpi).ceil().max(4.0) as u32;

        if self.surface.as_ref().is_none_or(|s| s.w != wpx || s.h != hpx) {
            self.surface = Surface::new(wpx, hpx);
        }
        let Some(mut surf) = self.surface.take() else { return };
        self.hits.clear();

        {
            let mut pm = surf.pixmap();
            pm.data_mut().fill(0);
            let scale = Transform::from_scale(dpi, dpi);
            let ox = pad;
            let oy = pad;

            self.hits.push(HitBox { id: HitId::Pill, x: ox, y: oy, w: pw, h: ph });

            // Soft drop shadow
            if let Some(sh) = gfx::rrect(ox, oy + 2.0, pw, ph, pr) {
                let mut sp = Paint::default();
                sp.anti_alias = true;
                sp.set_color(rgba(0, 0, 0, 95));
                pm.fill_path(&sh, &sp, FillRule::Winding, scale, None);
            }

            // Build an anti-aliased clip mask matching the pill body so spring morphs never leak outside
            let pill_path = gfx::rrect(ox, oy, pw, ph, pr);
            let pill_mask = pill_path.as_ref().and_then(|path| {
                let mut m = Mask::new(wpx, hpx)?;
                m.fill_path(path, FillRule::Winding, true, scale);
                Some(m)
            });

            // Main Liquid Glass pill body (adapts to GlassShell tint!)
            if let Some(pill) = &pill_path {
                let mut bg = Paint::default();
                bg.anti_alias = true;
                let (base_top, base_bot) = match self.cfg.dock_tint_rgba(true) {
                    Some((r, g, b, a)) if self.cfg.dock_tint == "color" => {
                        let mix = (a as f32 / 255.0) * 0.35;
                        let blend = |base: u8, tint: u8| ((base as f32) * (1.0 - mix) + (tint as f32) * mix) as u8;
                        (
                            rgba(blend(16, r), blend(22, g), blend(32, b), 236),
                            rgba(blend(10, r), blend(14, g), blend(22, b), 242),
                        )
                    }
                    _ => (rgba(16, 22, 34, 236), rgba(10, 14, 22, 242)),
                };
                if let Some(grad) = LinearGradient::new(
                    Point::from_xy(ox, oy),
                    Point::from_xy(ox, oy + ph),
                    vec![GradientStop::new(0.0, base_top), GradientStop::new(1.0, base_bot)],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    bg.shader = grad;
                }
                pm.fill_path(pill, &bg, FillRule::Winding, scale, None);

                // Top glass specular rim
                if let Some(rim_grad) = LinearGradient::new(
                    Point::from_xy(ox, oy),
                    Point::from_xy(ox, oy + ph),
                    vec![
                        GradientStop::new(0.0, rgba(165, 232, 255, 110)),
                        GradientStop::new(0.45, rgba(255, 255, 255, 34)),
                        GradientStop::new(1.0, rgba(255, 255, 255, 18)),
                    ],
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let mut rp = Paint::default();
                    rp.anti_alias = true;
                    rp.shader = rim_grad;
                    pm.stroke_path(pill, &rp, &Stroke { width: 1.0, ..Default::default() }, scale, None);
                }
            }

            let clip = pill_mask.as_ref();

            // Content per active mode (clipped strictly inside the pill)
            match mode {
                IslandMode::IdleMinimal => {
                    draw_circle(&mut pm, scale, ox + 18.0, oy + ph / 2.0, 3.5, rgba(CYAN_HI.0, CYAN_HI.1, CYAN_HI.2, 215), clip);
                    if let Some(bar) = gfx::rrect(ox + pw - 42.0, oy + ph / 2.0 - 2.0, 26.0, 4.0, 2.0) {
                        let mut p = Paint::default();
                        p.anti_alias = true;
                        p.set_color(rgba(255, 255, 255, 50));
                        pm.fill_path(&bar, &p, FillRule::Winding, scale, clip);
                    }
                }
                IslandMode::IdleClock | IslandMode::IdleWeather => {
                    let st = unsafe { GetLocalTime() };
                    let time_str = crate::i18n::hm(st.wHour, st.wMinute);
                    draw_circle(&mut pm, scale, ox + 16.0, oy + ph / 2.0, 3.5, rgba(CYAN_HI.0, CYAN_HI.1, CYAN_HI.2, 225), clip);
                    if mode == IslandMode::IdleWeather {
                        draw_text(&mut pm, dpi, &time_str, ox + 28.0, oy + (ph - 16.0) / 2.0, 12.5, 600, (242, 248, 255), clip);
                        let w_text = match &self.weather {
                            Some(w) => format!("{}° {}", w.temp_c, w.label),
                            None => "—°".into(),
                        };
                        let ww = measure_w(&w_text, 12.0, 500, dpi);
                        draw_text(&mut pm, dpi, &w_text, ox + pw - 16.0 - ww, oy + (ph - 15.0) / 2.0, 12.0, 500, CYAN_HI, clip);
                    } else {
                        let tw = measure_w(&time_str, 13.0, 600, dpi);
                        draw_text(&mut pm, dpi, &time_str, ox + (pw - tw) / 2.0 + 4.0, oy + (ph - 16.0) / 2.0, 13.0, 600, (242, 248, 255), clip);
                    }
                }
                IslandMode::VolumeHud => {
                    let vol = self.last_vol.unwrap_or(0.0).clamp(0.0, 1.0);
                    let glyph = if vol < 0.01 { "\u{E74F}" } else { "\u{E767}" };
                    draw_glyph(&mut pm, dpi, glyph, ox + 14.0, oy + (ph - 15.0) / 2.0, 14.0, CYAN_HI, clip);
                    let bx = ox + 38.0;
                    let bw = (pw - 86.0).max(12.0);
                    let by = oy + (ph - 6.0) / 2.0;
                    if let Some(tr) = gfx::rrect(bx, by, bw, 6.0, 3.0) {
                        let mut p = Paint::default();
                        p.anti_alias = true;
                        p.set_color(rgba(255, 255, 255, 38));
                        pm.fill_path(&tr, &p, FillRule::Winding, scale, clip);
                    }
                    if vol > 0.005 {
                        if let Some(fl) = gfx::rrect(bx, by, (bw * vol).max(6.0).min(bw), 6.0, 3.0) {
                            let mut p = Paint::default();
                            p.anti_alias = true;
                            p.set_color(rgba(CYAN.0, CYAN.1, CYAN.2, 245));
                            pm.fill_path(&fl, &p, FillRule::Winding, scale, clip);
                        }
                    }
                    let pct = format!("{}%", (vol * 100.0).round() as i32);
                    let pw_txt = measure_w(&pct, 11.5, 600, dpi);
                    draw_text(&mut pm, dpi, &pct, ox + pw - 14.0 - pw_txt, oy + (ph - 15.0) / 2.0, 11.5, 600, (238, 244, 252), clip);
                }
                IslandMode::MediaCompact => {
                    if let Some(m) = &self.media {
                        draw_art_tile(&mut pm, scale, dpi, m.art.as_deref(), ox + 8.0, oy + (ph - 22.0) / 2.0, 22.0, clip);
                        let max_title_w = (pw - 38.0 - 42.0).max(20.0);
                        let title = fit_str(&m.title, max_title_w, 12.0, 600, dpi);
                        draw_text(&mut pm, dpi, &title, ox + 38.0, oy + (ph - 15.0) / 2.0, 12.0, 600, (242, 248, 255), clip);
                        draw_waveform(&mut pm, scale, ox + pw - 34.0, oy + ph / 2.0, m.playing, self.wave_phase, clip);
                    }
                }
                IslandMode::MediaExpanded => {
                    if let Some(m) = &self.media {
                        draw_art_tile(&mut pm, scale, dpi, m.art.as_deref(), ox + 14.0, oy + 15.0, 56.0, clip);
                        let max_title_w = (pw - 82.0 - 46.0).max(20.0);
                        let max_artist_w = (pw - 82.0 - 16.0).max(20.0);
                        let title = fit_str(&m.title, max_title_w, 13.5, 600, dpi);
                        let artist = fit_str(&m.artist, max_artist_w, 11.5, 400, dpi);
                        draw_text(&mut pm, dpi, &title, ox + 82.0, oy + 16.0, 13.5, 600, (246, 250, 255), clip);
                        draw_text(&mut pm, dpi, &artist, ox + 82.0, oy + 36.0, 11.5, 400, (152, 170, 194), clip);
                        draw_waveform(&mut pm, scale, ox + pw - 36.0, oy + 26.0, m.playing, self.wave_phase, clip);

                        // Transport controls: Prev / Play-Pause / Next
                        let btns = [
                            (HitId::Prev, "\u{E892}", ox + 82.0),
                            (HitId::PlayPause, if m.playing { "\u{E769}" } else { "\u{E768}" }, ox + 122.0),
                            (HitId::Next, "\u{E893}", ox + 162.0),
                        ];
                        for (id, glyph, bx) in btns {
                            let by = oy + 54.0;
                            let bw = 30.0;
                            let bh = 24.0;
                            self.hits.push(HitBox { id, x: bx, y: by, w: bw, h: bh });
                            let hov = self.hovered_btn == Some(id);
                            if hov || id == HitId::PlayPause {
                                if let Some(r) = gfx::rrect(bx, by, bw, bh, 7.0) {
                                    let mut p = Paint::default();
                                    p.anti_alias = true;
                                    p.set_color(if hov {
                                        rgba(CYAN.0, CYAN.1, CYAN.2, 220)
                                    } else {
                                        rgba(255, 255, 255, 22)
                                    });
                                    pm.fill_path(&r, &p, FillRule::Winding, scale, clip);
                                }
                            }
                            let fg = if hov { (10, 18, 28) } else { (244, 248, 255) };
                            draw_glyph(&mut pm, dpi, glyph, bx + 8.0, by + 4.5, 13.0, fg, clip);
                        }
                    }
                }
            }
        }

        // Top-center on primary monitor
        let mon = self.display.rect;
        let xpx = mon.left + (((screen_w - win_w as f64) / 2.0) * dpi_f64).round() as i32;
        let ypx = mon.top + ((self.cfg.island_top_gap - pad as f64) * dpi_f64).round() as i32;
        surf.present(self.hwnd, xpx, ypx);
        self.surface = Some(surf);
    }

    pub fn shutdown(&mut self) {
        ISLAND_STOP.store(true, Ordering::Relaxed);
        self.visible = false;
        self.awake = false;
        unsafe {
            let _ = KillTimer(self.hwnd, TIMER_POLL);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn target_dims(mode: IslandMode) -> (f64, f64, f64) {
    match mode {
        IslandMode::IdleMinimal => (116.0, 28.0, 14.0),
        IslandMode::IdleClock => (148.0, 34.0, 17.0),
        IslandMode::IdleWeather => (216.0, 34.0, 17.0),
        IslandMode::VolumeHud => (224.0, 36.0, 18.0),
        IslandMode::MediaCompact => (246.0, 38.0, 19.0),
        IslandMode::MediaExpanded => (344.0, 88.0, 24.0),
    }
}

fn draw_circle(pm: &mut tiny_skia::PixmapMut, scale: Transform, cx: f32, cy: f32, r: f32, c: Color, clip: Option<&Mask>) {
    if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color(c);
        pm.fill_path(&p, &paint, FillRule::Winding, scale, clip);
    }
}

fn draw_waveform(pm: &mut tiny_skia::PixmapMut, scale: Transform, x: f32, cy: f32, playing: bool, phase: f64, clip: Option<&Mask>) {
    for i in 0..4 {
        let h = if playing {
            let s = (phase + i as f64 * 1.15).sin() * 0.5 + 0.5;
            4.0 + (s as f32) * 10.0
        } else {
            4.0
        };
        if let Some(bar) = gfx::rrect(x + i as f32 * 5.0, cy - h / 2.0, 3.0, h, 1.5) {
            let mut p = Paint::default();
            p.anti_alias = true;
            p.set_color(rgba(CYAN_HI.0, CYAN_HI.1, CYAN_HI.2, if playing { 240 } else { 110 }));
            pm.fill_path(&bar, &p, FillRule::Winding, scale, clip);
        }
    }
}

fn draw_art_tile(pm: &mut tiny_skia::PixmapMut, scale: Transform, dpi: f32, art: Option<&Pixmap>, x: f32, y: f32, s: f32, clip: Option<&Mask>) {
    if let Some(img) = art {
        let tile_px = (s * dpi).round().max(1.0) as u32;
        // Center-crop ("cover") non-square thumbnails (e.g. 16:9 YouTube or portrait Shorts) inside a rounded square
        if let Some(mut tile) = Pixmap::new(tile_px, tile_px) {
            let (iw, ih) = (img.width().max(1) as f32, img.height().max(1) as f32);
            let k = (tile_px as f32 / iw).max(tile_px as f32 / ih);
            let tx = (tile_px as f32 - iw * k) * 0.5;
            let ty = (tile_px as f32 - ih * k) * 0.5;
            let tf = Transform::from_translate(tx, ty).pre_scale(k, k);
            let mask = gfx::rrect(0.0, 0.0, tile_px as f32, tile_px as f32, (s * 0.26) * dpi).and_then(|path| {
                let mut m = Mask::new(tile_px, tile_px)?;
                m.fill_path(&path, FillRule::Winding, true, Transform::identity());
                Some(m)
            });
            tile.draw_pixmap(0, 0, img.as_ref(), &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() }, tf, mask.as_ref());
            let dst_tf = Transform::from_translate((x * dpi).round(), (y * dpi).round());
            pm.draw_pixmap(0, 0, tile.as_ref(), &PixmapPaint { quality: FilterQuality::Nearest, ..Default::default() }, dst_tf, clip);
        }
    } else if let Some(r) = gfx::rrect(x, y, s, s, s * 0.26) {
        let mut p = Paint::default();
        p.anti_alias = true;
        p.set_color(rgba(CYAN.0, CYAN.1, CYAN.2, 70));
        pm.fill_path(&r, &p, FillRule::Winding, scale, clip);
        draw_glyph(pm, dpi, "\u{E8D6}", x + s * 0.25, y + s * 0.22, s * 0.5, CYAN_HI, clip);
    }
}

fn draw_text(pm: &mut tiny_skia::PixmapMut, dpi: f32, s: &str, x: f32, y: f32, size: f32, weight: i32, rgb: (u8, u8, u8), clip: Option<&Mask>) {
    let font = Font { face: gfx::ui_face(), px: (size * dpi).round() as i32, weight };
    let Some(txt) = gfx::text_ex(s, font, rgb) else { return };
    let tf = Transform::from_translate((x * dpi).round(), (y * dpi).round());
    pm.draw_pixmap(0, 0, txt.as_ref(), &PixmapPaint { quality: FilterQuality::Nearest, ..Default::default() }, tf, clip);
}

fn draw_glyph(pm: &mut tiny_skia::PixmapMut, dpi: f32, g: &str, x: f32, y: f32, size: f32, rgb: (u8, u8, u8), clip: Option<&Mask>) {
    let font = Font { face: "Segoe Fluent Icons", px: (size * dpi).round() as i32, weight: 400 };
    let Some(txt) = gfx::text_ex(g, font, rgb) else { return };
    let tf = Transform::from_translate((x * dpi).round(), (y * dpi).round());
    pm.draw_pixmap(0, 0, txt.as_ref(), &PixmapPaint { quality: FilterQuality::Nearest, ..Default::default() }, tf, clip);
}

fn measure_w(s: &str, size: f32, weight: i32, dpi: f32) -> f32 {
    let font = Font { face: gfx::ui_face(), px: (size * dpi).round() as i32, weight };
    gfx::measure(s, font).0 as f32 / dpi.max(0.5)
}

fn fit_str(s: &str, max_w: f32, size: f32, weight: i32, dpi: f32) -> String {
    if measure_w(s, size, weight, dpi) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let cand: String = chars[..mid].iter().copied().chain(Some('…')).collect();
        if measure_w(&cand, size, weight, dpi) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        "…".into()
    } else {
        chars[..lo].iter().copied().chain(Some('…')).collect()
    }
}

fn create_window() -> HWND {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("GlassShellIsland"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            w!("GlassShellIsland"),
            w!("GlassShell Dynamic Island"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            HWND::default(),
            HMENU::default(),
            hinst,
            None,
        )
        .unwrap_or_default()
    }
}

fn xy(l: LPARAM) -> (f32, f32) {
    ((l.0 & 0xFFFF) as i16 as f32, ((l.0 >> 16) & 0xFFFF) as i16 as f32)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if w.0 == TIMER_POLL => push(Ev::Island(IslandEv::Poll)),
        WM_MOUSEMOVE => {
            if !TRACKING.replace(true) {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                if TrackMouseEvent(&mut t).is_err() {
                    TRACKING.set(false);
                }
            }
            let (x, y) = xy(l);
            push(Ev::Island(IslandEv::MouseMove(x, y)));
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            TRACKING.set(false);
            PRESSED_IN.set(false);
            push(Ev::Island(IslandEv::MouseLeave));
            return LRESULT(0);
        }
        WM_LBUTTONDOWN => {
            PRESSED_IN.set(true);
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            if PRESSED_IN.replace(false) {
                let (x, y) = xy(l);
                push(Ev::Island(IslandEv::Click(x, y)));
            }
            return LRESULT(0);
        }
        WM_CAPTURECHANGED => {
            PRESSED_IN.set(false);
            return LRESULT(0);
        }
        WM_DPICHANGED => return LRESULT(0),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        _ => {}
    }
    DefWindowProcW(hwnd, msg, w, l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_smoothly_and_snaps_when_reduced_motion() {
        let mut s = Spring::new(100.0);
        s.target = 300.0;
        for _ in 0..80 {
            s.step(0.016, 19.0, false);
        }
        assert!((s.value - 300.0).abs() < 0.2, "got {}", s.value);
        assert!(s.settled());

        let mut snap = Spring::new(100.0);
        snap.target = 344.0;
        snap.step(0.016, 19.0, true);
        assert_eq!(snap.value, 344.0);
        assert!(snap.settled());
    }

    #[test]
    fn target_dimensions_scale_by_mode() {
        assert!(target_dims(IslandMode::MediaExpanded).0 > target_dims(IslandMode::MediaCompact).0);
        assert!(target_dims(IslandMode::MediaCompact).0 > target_dims(IslandMode::IdleMinimal).0);
    }
}
