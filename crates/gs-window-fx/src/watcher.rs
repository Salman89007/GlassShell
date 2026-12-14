//! System-wide `SetWinEventHook` watcher for Genie minimize/restore (Task 3) and
//! macOS-style scale+fade close animation (Task 4).
//!
//! Safety & non-blocking guarantees:
//! - Runs on a dedicated background Win32 thread with its own message loop (`GetMessageW`).
//! - Caches recent normal window bitmaps (`BitmapCache`, 16-entry LRU) on foreground/move-end
//!   AND refreshes the active foreground window every 400 ms while `close_enabled` is on so a
//!   fresh pre-close snapshot exists BEFORE the window closes and disappears.
//! - Suppresses DWM's stock minimize transition (`DWMWA_TRANSITIONS_FORCEDISABLED`) only on
//!   eligible non-fullscreen, non-shell windows, and restores `DWMWA_TRANSITIONS_FORCEDISABLED = 0`
//!   on EVERY touched window when disabled or dropped.
//! - Skips fullscreen windows, shell windows, and uncapturable (elevated/DRM) windows silently.
//! - Runs each D3D11 overlay on a short worker thread so real minimize/restore/close is
//!   NEVER blocked or delayed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gs_anim::MotionPolicy;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW, GetWindowLongPtrW,
    GWL_EXSTYLE, IsIconic, IsWindow, IsWindowVisible, MSG, PostThreadMessageW, TranslateMessage,
    WM_QUIT, WS_EX_TOOLWINDOW,
};

use crate::capture::{
    CapturedBitmap, capture_window_bgra, set_transitions_disabled, window_visual_rect,
};
use crate::genie::FxRect;
use crate::overlay::{play_genie_animation, play_scale_fade_animation};

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_MOVESIZEEND: u32 = 0x000B;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

const MAX_CACHED_BITMAPS: usize = 16;
/// Active foreground snapshot refresh interval while `close_enabled` is on.
const CLOSE_SNAPSHOT_EVERY: Duration = Duration::from_millis(400);
/// Maximum snapshot age accepted for a close animation (prevents stale ghost frames).
pub const MAX_CLOSE_SNAPSHOT_AGE_MS: u64 = 120_000;

fn clock_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Live configuration read by the watcher thread without restarting hooks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FxConfig {
    pub genie_enabled: bool,
    pub close_enabled: bool,
    pub speed: f32,
}

impl Default for FxConfig {
    fn default() -> Self {
        Self {
            genie_enabled: false,
            close_enabled: false,
            speed: 1.0,
        }
    }
}

/// Callback that returns the screen physical rect of the dock icon belonging to `hwnd`.
pub type TargetLookup = Arc<dyn Fn(isize) -> Option<FxRect> + Send + Sync>;

#[derive(Clone)]
struct CachedEntry {
    bmp: CapturedBitmap,
    captured_at_ms: u64,
}

/// Small LRU cache of recently captured window bitmaps so minimize/restore/close are instant.
#[derive(Default)]
pub struct BitmapCache {
    order: VecDeque<isize>,
    map: HashMap<isize, CachedEntry>,
    cap: usize,
}

impl BitmapCache {
    pub fn new(cap: usize) -> Self {
        Self {
            order: VecDeque::with_capacity(cap),
            map: HashMap::with_capacity(cap),
            cap: cap.max(1),
        }
    }

    pub fn insert(&mut self, hwnd: isize, bmp: CapturedBitmap, now_ms: u64) {
        if self.map.contains_key(&hwnd) {
            self.order.retain(|&h| h != hwnd);
        } else if self.order.len() >= self.cap
            && let Some(oldest) = self.order.pop_front()
        {
            self.map.remove(&oldest);
        }
        self.order.push_back(hwnd);
        self.map.insert(
            hwnd,
            CachedEntry {
                bmp,
                captured_at_ms: now_ms,
            },
        );
    }

    pub fn get(&self, hwnd: isize) -> Option<CapturedBitmap> {
        self.map.get(&hwnd).map(|e| e.bmp.clone())
    }

    /// Pops the cached bitmap for a closing window ONLY if it is fresher than `max_age_ms`.
    /// Removes the entry either way so a close animation can never fire twice.
    pub fn take_fresh_for_close(
        &mut self,
        hwnd: isize,
        now_ms: u64,
        max_age_ms: u64,
    ) -> Option<CapturedBitmap> {
        self.order.retain(|&h| h != hwnd);
        let entry = self.map.remove(&hwnd)?;
        if now_ms.saturating_sub(entry.captured_at_ms) <= max_age_ms {
            Some(entry.bmp)
        } else {
            None
        }
    }
}

/// Window classes that must NEVER receive Genie suppression or overlay animation.
pub fn is_excluded_class(class: &str) -> bool {
    matches!(
        class,
        "" | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Progman"
            | "WorkerW"
            | "Windows.UI.Core.CoreWindow"
            | "MultitaskingViewFrame"
            | "ForegroundStaging"
            | "GlassShellWindowFxOverlay"
            | "GlassShellGuardTray"
    ) || class.starts_with("GlassShell")
}

/// Returns `true` if `win` covers the entire monitor (borderless/exclusive fullscreen).
pub fn is_fullscreen_rect(win: FxRect, mon: FxRect) -> bool {
    win.left <= mon.left + 1.0
        && win.top <= mon.top + 1.0
        && win.right >= mon.right - 1.0
        && win.bottom >= mon.bottom - 1.0
}

struct SharedState {
    config: Mutex<FxConfig>,
    cache: Mutex<BitmapCache>,
    suppressed: Mutex<HashSet<isize>>,
    target_lookup: TargetLookup,
    animating: AtomicBool,
    stop: AtomicBool,
}

static ACTIVE_STATE: Mutex<Option<Arc<SharedState>>> = Mutex::new(None);

/// Running background `SetWinEventHook` watcher; stops cleanly and restores all
/// `DWMWA_TRANSITIONS_FORCEDISABLED` flags on `Drop`.
pub struct WindowFxWatcher {
    state: Arc<SharedState>,
    thread_id: Arc<AtomicU32>,
    hook_handle: Option<JoinHandle<()>>,
    refresh_handle: Option<JoinHandle<()>>,
}

impl WindowFxWatcher {
    pub fn start(initial: FxConfig, target_lookup: TargetLookup) -> Self {
        let state = Arc::new(SharedState {
            config: Mutex::new(initial),
            cache: Mutex::new(BitmapCache::new(MAX_CACHED_BITMAPS)),
            suppressed: Mutex::new(HashSet::new()),
            target_lookup,
            animating: AtomicBool::new(false),
            stop: AtomicBool::new(false),
        });
        *ACTIVE_STATE.lock().unwrap_or_else(|e| e.into_inner()) = Some(state.clone());

        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = thread_id.clone();
        let st_bg = state.clone();

        let hook_handle = thread::Builder::new()
            .name("gs-window-fx".into())
            .spawn(move || run_hook_thread(st_bg, tid_bg))
            .ok();

        let st_ref = state.clone();
        let refresh_handle = thread::Builder::new()
            .name("gs-window-fx-snap".into())
            .spawn(move || run_foreground_snapshot_loop(st_ref))
            .ok();

        Self {
            state,
            thread_id,
            hook_handle,
            refresh_handle,
        }
    }

    /// Updates live animation toggles & speed without restarting the hook thread.
    pub fn update_config(&self, cfg: FxConfig) {
        let mut g = self.state.config.lock().unwrap_or_else(|e| e.into_inner());
        let genie_turned_off = g.genie_enabled && !cfg.genie_enabled;
        *g = cfg;
        drop(g);
        if genie_turned_off {
            restore_all_suppressed(&self.state);
        }
    }
}

impl Drop for WindowFxWatcher {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        *ACTIVE_STATE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let tid = self.thread_id.load(Ordering::SeqCst);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, Default::default(), Default::default());
            }
        }
        if let Some(h) = self.hook_handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.refresh_handle.take() {
            let _ = h.join();
        }
        restore_all_suppressed(&self.state);
    }
}

fn restore_all_suppressed(state: &SharedState) {
    let hwnds: Vec<isize> = {
        let mut set = state.suppressed.lock().unwrap_or_else(|e| e.into_inner());
        set.drain().collect()
    };
    for raw in hwnds {
        let hwnd = HWND(raw as *mut _);
        if unsafe { IsWindow(Some(hwnd)).as_bool() } {
            let _ = set_transitions_disabled(hwnd, false);
        }
    }
}

/// Keeps a fresh pre-close snapshot of the active foreground window while `close_enabled` is on.
/// Sleeps completely idle when `close_enabled` is false.
fn run_foreground_snapshot_loop(state: Arc<SharedState>) {
    while !state.stop.load(Ordering::Relaxed) {
        let close_on = state
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close_enabled;
        if close_on {
            let fg = unsafe { GetForegroundWindow() };
            if !fg.0.is_null() && is_eligible_window(fg) {
                if let Some(bmp) = capture_window_bgra(fg) {
                    state
                        .cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(fg.0 as isize, bmp, clock_ms());
                }
            }
        }
        thread::sleep(CLOSE_SNAPSHOT_EVERY);
    }
}

fn run_hook_thread(state: Arc<SharedState>, tid_out: Arc<AtomicU32>) {
    unsafe {
        let tid = GetCurrentThreadId();
        tid_out.store(tid, Ordering::SeqCst);

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let h_fg = SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(win_event_proc),
            0,
            0,
            flags,
        );
        let h_move = SetWinEventHook(
            EVENT_SYSTEM_MOVESIZEEND,
            EVENT_SYSTEM_MOVESIZEEND,
            None,
            Some(win_event_proc),
            0,
            0,
            flags,
        );
        let h_min = SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(win_event_proc),
            0,
            0,
            flags,
        );
        let h_destroy = SetWinEventHook(
            EVENT_OBJECT_DESTROY,
            EVENT_OBJECT_DESTROY,
            None,
            Some(win_event_proc),
            0,
            0,
            flags,
        );

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        for h in [h_fg, h_move, h_min, h_destroy] {
            if !h.is_invalid() {
                let _ = UnhookWinEvent(h);
            }
        }
        restore_all_suppressed(&state);
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only top-level windows (OBJID_WINDOW == 0, CHILDID_SELF == 0).
    if hwnd.0.is_null() || id_object != 0 || id_child != 0 {
        return;
    }
    let Some(state) = ACTIVE_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    else {
        return;
    };
    let cfg = *state.config.lock().unwrap_or_else(|e| e.into_inner());
    if !cfg.genie_enabled && !cfg.close_enabled {
        return;
    }

    match event {
        EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MOVESIZEEND => {
            if !is_eligible_window(hwnd) {
                return;
            }
            let raw = hwnd.0 as isize;
            if cfg.genie_enabled && set_transitions_disabled(hwnd, true) {
                state
                    .suppressed
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(raw);
            }
            // Capture snapshot asynchronously so we never stall the hook thread.
            let st_cap = state.clone();
            thread::spawn(move || {
                let h = HWND(raw as *mut _);
                if unsafe { IsWindow(Some(h)).as_bool() && !IsIconic(h).as_bool() }
                    && let Some(bmp) = capture_window_bgra(h)
                {
                    st_cap
                        .cache
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(raw, bmp, clock_ms());
                }
            });
        }
        EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND => {
            if !cfg.genie_enabled {
                return;
            }
            let reverse = event == EVENT_SYSTEM_MINIMIZEEND;
            let raw = hwnd.0 as isize;
            if is_excluded_class(&window_class(hwnd)) {
                return;
            }
            if state
                .animating
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let policy = MotionPolicy::from_system_with_speed(true, cfg.speed);
            if policy.reduced {
                state.animating.store(false, Ordering::SeqCst);
                return;
            }
            let st_anim = state.clone();
            thread::spawn(move || {
                let h = HWND(raw as *mut _);
                let bmp = st_anim
                    .cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(raw)
                    .or_else(|| if !reverse { capture_window_bgra(h) } else { None });
                if let Some(bmp) = bmp {
                    let target = (st_anim.target_lookup)(raw)
                        .unwrap_or_else(|| fallback_dock_rect_for_window(h));
                    if play_genie_animation(&bmp, target, reverse, policy).is_err() {
                        // Fallback: plain scale+fade (never blocks minimize/restore).
                        let _ = play_scale_fade_animation(&bmp, policy);
                    }
                }
                st_anim.animating.store(false, Ordering::SeqCst);
            });
        }
        EVENT_OBJECT_DESTROY => {
            let raw = hwnd.0 as isize;
            state
                .suppressed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&raw);
            let bmp = state
                .cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take_fresh_for_close(raw, clock_ms(), MAX_CLOSE_SNAPSHOT_AGE_MS);
            if !cfg.close_enabled {
                return;
            }
            let Some(bmp) = bmp else {
                // Window wasn't eligible or couldn't be captured -> silent fallback.
                return;
            };
            let policy = MotionPolicy::from_system_with_speed(true, cfg.speed);
            if policy.reduced {
                return;
            }
            if state
                .animating
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let st_close = state.clone();
            thread::spawn(move || {
                // macOS-style subtle scale-down (1.0 -> 0.92) + fade-out using pre-close capture.
                let _ = play_scale_fade_animation(&bmp, policy);
                st_close.animating.store(false, Ordering::SeqCst);
            });
        }
        _ => {}
    }
}

fn is_eligible_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }
        if is_excluded_class(&window_class(hwnd)) {
            return false;
        }
        if let (Some(win_rc), Some(mon_rc)) = (window_visual_rect(hwnd), monitor_rect_of(hwnd))
            && is_fullscreen_rect(win_rc, mon_rc)
        {
            return false;
        }
        true
    }
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

fn monitor_rect_of(hwnd: HWND) -> Option<FxRect> {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if hmon.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(hmon, &mut info).as_bool() {
            return None;
        }
        let r: RECT = info.rcMonitor;
        Some(FxRect::new(
            r.left as f32,
            r.top as f32,
            r.right as f32,
            r.bottom as f32,
        ))
    }
}

/// Fallback bottom-center dock target rect if the app has no icon rect in the merged dock.
fn fallback_dock_rect_for_window(hwnd: HWND) -> FxRect {
    let mon = monitor_rect_of(hwnd).unwrap_or(FxRect::new(0.0, 0.0, 1920.0, 1080.0));
    let cx = (mon.left + mon.right) * 0.5;
    FxRect::new(cx - 24.0, mon.bottom - 62.0, cx + 24.0, mon.bottom - 14.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_bmp(w: u32) -> CapturedBitmap {
        CapturedBitmap {
            width: w,
            height: 10,
            rect: FxRect::new(0.0, 0.0, w as f32, 10.0),
            bgra: vec![255; (w * 10 * 4) as usize],
        }
    }

    #[test]
    fn bitmap_cache_evicts_least_recently_inserted_entry() {
        let mut cache = BitmapCache::new(2);
        cache.insert(1, mk_bmp(10), 100);
        cache.insert(2, mk_bmp(20), 200);
        assert!(cache.get(1).is_some());
        cache.insert(3, mk_bmp(30), 300);
        assert!(cache.get(1).is_none(), "oldest evicted");
        assert!(cache.get(2).is_some());
        assert!(cache.get(3).is_some());
    }

    #[test]
    fn close_cache_pops_fresh_snapshot_once_and_rejects_stale_snapshot() {
        let mut cache = BitmapCache::new(4);
        cache.insert(10, mk_bmp(100), 1_000);
        cache.insert(20, mk_bmp(200), 1_000);

        // Fresh snapshot returned once, then removed so close never fires twice.
        assert!(cache.take_fresh_for_close(10, 1_500, 5_000).is_some());
        assert!(cache.take_fresh_for_close(10, 1_600, 5_000).is_none());

        // Stale snapshot rejected and cleaned up.
        assert!(cache.take_fresh_for_close(20, 20_000, 5_000).is_none());
        assert!(cache.get(20).is_none());
    }

    #[test]
    fn excluded_classes_and_fullscreen_detection_are_strict() {
        assert!(is_excluded_class("Shell_TrayWnd"));
        assert!(is_excluded_class("GlassShellWindowFxOverlay"));
        assert!(!is_excluded_class("Chrome_WidgetWin_1"));

        let mon = FxRect::new(0.0, 0.0, 1920.0, 1080.0);
        assert!(is_fullscreen_rect(mon, mon));
        assert!(!is_fullscreen_rect(FxRect::new(100.0, 100.0, 900.0, 700.0), mon));
    }
}
