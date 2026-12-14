//! Unique merged GlassShell Dock controller (Phase 2, Task 1 — Option A "Liquid Pill").
//!
//! Replaces Windows' stock taskbar (`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`) with ONE
//! floating, centered, rounded HyperGlass dock containing:
//! `[Start] [Pinned & Running Apps] | [Tray Overflow · Wi-Fi · Volume · Battery] [Clock] [Recycle Bin]`
//!
//! Safety:
//! - Acquires `gs_dock::TaskbarGuard`, which hides the stock taskbar AND writes
//!   `merged-dock.lock` so the independent `gs-guard` process immediately restores
//!   the taskbar if this dock process ever crashes or is `taskkill /f`ed.
//! - Reuses upstream's data plumbing (`pins`, `identity`, `tasklist`, `iconload`, `clock`,
//!   `sysstatus`) only — never upstream's 3-island visual renderer.
//! - Off by default (`glassshell.json`: `merged_dock_enabled: false`).

mod view;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc::unbounded;
use gpui_kit::*;
use gs_anim::{Animator, MotionPreset};
use gs_dock::{DockLayout, LaunchBounce, LiquidPillStyle, SlotKind, TaskbarGuard, compute_layout};
use rf_win::dock::iconload;
use rf_win::dock::layout::Rect;
use rf_win::dock::model::{ClickAction, DockApp, DockItem, IconSource, Place, click_action, merge};
use rf_win::dock::panel as geo;
use rf_win::sysstatus::network::Link;
use rf_win::sysstatus::{Subscription, audio, network, power};
use rf_win::tasklist::TaskWatch;

use super::super::backdrop;
use super::super::host::{self, Kind, MonId};
use view::MergedDockView;

/// Fast atomic flag read by `dock::host::apply_visibility` so upstream's 3 islands stay
/// hidden while our single merged dock is active.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// Maps each running window HWND -> its app's physical-pixel icon rect inside the merged dock
/// so Genie minimize/restore flies directly into the exact app icon.
static HWND_ICON_RECTS: OnceLock<Mutex<HashMap<isize, gs_window_fx::FxRect>>> = OnceLock::new();

fn icon_rect_map() -> &'static Mutex<HashMap<isize, gs_window_fx::FxRect>> {
    HWND_ICON_RECTS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn dock_icon_rect_for_hwnd(hwnd: isize) -> Option<gs_window_fx::FxRect> {
    if !is_active() {
        return None;
    }
    icon_rect_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&hwnd)
        .copied()
}

pub(crate) fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct StatusInfo {
    pub wifi_on: bool,
    pub ethernet: bool,
    pub volume: f32,
    pub muted: bool,
    pub battery_pct: Option<u8>,
    pub charging: bool,
    pub clock_time: String,
    pub clock_date: String,
}

enum DockMsg {
    TasksChanged,
    Audio { volume: f32, muted: bool },
    Network { wifi_on: bool, ethernet: bool },
    Battery { pct: Option<u8>, charging: bool },
    IconLoaded { key: String, img: Arc<RenderImage> },
    BinIconLoaded(Arc<RenderImage>),
}

struct MergedDock {
    window: WindowHandle<MergedDockView>,
    hwnd: isize,
    /// Hides `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` and writes `merged-dock.lock`.
    /// Restores automatically on `Drop`.
    taskbar_guard: Option<TaskbarGuard>,
    apps: Vec<DockApp>,
    icons: HashMap<String, Arc<RenderImage>>,
    loading_icons: HashSet<String>,
    bin_icon: Option<Arc<RenderImage>>,
    status: StatusInfo,
    pointer_x: Option<f32>,
    presence: Animator,
    bounces: HashMap<String, LaunchBounce>,
    shown: bool,
    hidden_for_fullscreen: bool,
    frame: Rect,
    scale: f32,
    mon_width_logical: f32,
    tx: futures::channel::mpsc::UnboundedSender<DockMsg>,
    _task_watch: Option<TaskWatch>,
    _audio_sub: Subscription,
    _net_sub: Subscription,
    _pwr_sub: Subscription,
    _pump: Task<()>,
    _clock_task: Task<()>,
    _guard_task: Task<()>,
}

impl Global for MergedDock {}

fn dock_mut(cx: &mut App) -> Option<&mut MergedDock> {
    if cx.has_global::<MergedDock>() {
        Some(cx.global_mut::<MergedDock>())
    } else {
        None
    }
}

/// Starts or stops the merged dock based on `glassshell.json`'s `merged_dock_enabled`.
pub(crate) fn on_settings(enabled: bool, cx: &mut App) {
    let was = is_active();
    match (enabled, cx.has_global::<MergedDock>()) {
        (true, false) => start(cx),
        (false, true) => stop(cx),
        (true, true) => refresh_window(cx),
        (false, false) => {}
    }
    if was != is_active() {
        host::refresh_all_visibility(cx);
    }
}

fn primary_monitor(cx: &App) -> Option<(f32, Rect)> {
    let (scale, work) = host::monitor_work(cx)?;
    let mon = host::dock_monitors(cx)
        .into_iter()
        .find(|(id, _)| id.is_home())
        .map(|(_, info)| info.rect)
        .unwrap_or(work);
    Some((scale.max(0.5), mon))
}

/// Computes the centered bottom host rectangle (device px) for the Liquid Pill dock.
pub(crate) fn host_rect_bottom_center(
    monitor_rect: Rect,
    host_width_logical: f32,
    scale: f32,
) -> Rect {
    let s = scale.max(0.5);
    let st = LiquidPillStyle::DEFAULT;
    let w = (host_width_logical * s).round() as i32;
    let h = (st.host_height() * s).round() as i32;
    let bottom_gap = (st.float_bottom * s).round() as i32;
    let mid_x = (monitor_rect.left + monitor_rect.right) / 2;
    let left = mid_x - w / 2;
    let bottom = monitor_rect.bottom - bottom_gap;
    Rect::new(left, bottom - h, left + w, bottom)
}

fn start(cx: &mut App) {
    if cx.has_global::<MergedDock>() {
        return;
    }
    let Some((scale, mon_rect)) = primary_monitor(cx) else {
        return;
    };
    let mon_w_log = mon_rect.width() as f32 / scale;
    let init_w = 640.0f32.min(mon_w_log);
    let frame = host_rect_bottom_center(mon_rect, init_w, scale);
    let st = LiquidPillStyle::DEFAULT;

    let Some(window) = super::super::popup_win::open_hidden(
        (init_w, st.host_height()),
        None,
        frame,
        scale,
        |_| {},
        |window, cx| MergedDockView::new(window, cx),
        cx,
    ) else {
        return;
    };
    let hwnd = window.read_with(cx, |v, _| v.hwnd()).unwrap_or(0);

    // Hide Windows' stock taskbar and arm gs-guard's crash watchdog.
    let guard = TaskbarGuard::acquire(&super::data_dir());
    ACTIVE.store(true, Ordering::Relaxed);

    let (tx, mut rx) = unbounded::<DockMsg>();

    // Watch task window events via upstream's tasklist hook.
    let task_tx = tx.clone();
    let task_watch = rf_win::tasklist::watch(move |_changes| {
        let _ = task_tx.unbounded_send(DockMsg::TasksChanged);
    })
    .ok();

    // Event-driven system status subscriptions (reused from rf-win).
    let audio_tx = tx.clone();
    let audio_sub = audio::subscribe(move |snap| {
        if snap.available {
            let _ = audio_tx.unbounded_send(DockMsg::Audio {
                volume: snap.volume,
                muted: snap.muted,
            });
        }
    });

    let net_tx = tx.clone();
    let net_sub = network::subscribe(move |snap| {
        let (wifi_on, ethernet) = match &snap.link {
            Link::Ethernet => (false, true),
            Link::WiFi { .. } | Link::Cellular | Link::Other => (true, false),
            Link::Disconnected => (false, false),
        };
        let _ = net_tx.unbounded_send(DockMsg::Network { wifi_on, ethernet });
    });

    let pwr_tx = tx.clone();
    let pwr_sub = power::subscribe(move |snap| {
        let pct = snap.present.then_some(snap.percent).flatten();
        let _ = pwr_tx.unbounded_send(DockMsg::Battery {
            pct,
            charging: snap.on_ac,
        });
    });

    let init_clock = rf_win::dock::clock::system_lines(false);
    let mut init_status = StatusInfo {
        clock_time: init_clock.time,
        clock_date: init_clock.date,
        ..Default::default()
    };
    let pwr_now = power::read();
    init_status.battery_pct = pwr_now.present.then_some(pwr_now.percent).flatten();
    init_status.charging = pwr_now.on_ac;

    // Pump async messages onto the UI thread.
    let pump = cx.spawn(async move |cx| {
        while let Some(msg) = rx.next().await {
            cx.update(|cx| handle_msg(msg, cx));
        }
    });

    // Minute-aligned clock updater (1 wakeup per minute -> ~0% CPU).
    let clock_task = cx.spawn(async move |cx| loop {
        let t = rf_win::dock::clock::local_time();
        let wait = u64::from(rf_win::dock::clock::ms_until_next_minute(&t)).max(500);
        cx.background_executor()
            .timer(Duration::from_millis(wait))
            .await;
        let lines = rf_win::dock::clock::system_lines(false);
        cx.update(|cx| {
            if let Some(d) = dock_mut(cx) {
                d.status.clock_time = lines.time;
                d.status.clock_date = lines.date;
                let w = d.window;
                let _ = w.update(cx, |_, _, cx| cx.notify());
            }
        });
    });

    // Lightweight 1.5s heartbeat: hides dock in fullscreen and keeps Explorer's taskbar hidden.
    let guard_task = cx.spawn(async move |cx| loop {
        cx.background_executor()
            .timer(Duration::from_millis(1500))
            .await;
        cx.update(heartbeat);
    });

    let now = backdrop::now_ms() as f64;
    let mut presence = Animator::with_eps(0.0, MotionPreset::Magnify, 0.002);
    presence.snap(0.0, now);

    cx.set_global(MergedDock {
        window,
        hwnd,
        taskbar_guard: Some(guard),
        apps: Vec::new(),
        icons: HashMap::new(),
        loading_icons: HashSet::new(),
        bin_icon: None,
        status: init_status,
        pointer_x: None,
        presence,
        bounces: HashMap::new(),
        shown: false,
        hidden_for_fullscreen: false,
        frame,
        scale,
        mon_width_logical: mon_w_log,
        tx,
        _task_watch: task_watch,
        _audio_sub: audio_sub,
        _net_sub: net_sub,
        _pwr_sub: pwr_sub,
        _pump: pump,
        _clock_task: clock_task,
        _guard_task: guard_task,
    });

    log::info!("glassshell: unique merged Liquid Pill dock started");
    reload_apps_async(cx);
    load_bin_icon_async(cx);
    refresh_window(cx);
}

fn stop(cx: &mut App) {
    ACTIVE.store(false, Ordering::Relaxed);
    icon_rect_map()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if !cx.has_global::<MergedDock>() {
        return;
    }
    let mut dock = cx.remove_global::<MergedDock>();
    if let Some(mut g) = dock.taskbar_guard.take() {
        g.release();
    }
    let hwnd = dock.hwnd;
    let _ = dock.window.update(cx, |v, window, cx| {
        v.on_hidden(window, cx);
        window.remove_window();
    });
    cx.spawn(async move |_| geo::hide(hwnd)).detach();
    log::info!("glassshell: unique merged Liquid Pill dock stopped; stock taskbar restored");
}

fn heartbeat(cx: &mut App) {
    let fs = host::is_fullscreen_on(MonId::HOME, cx);
    let mut changed = false;
    if let Some(d) = dock_mut(cx) {
        if let Some(g) = d.taskbar_guard.as_ref() {
            g.ensure_hidden();
        }
        if d.hidden_for_fullscreen != fs {
            d.hidden_for_fullscreen = fs;
            changed = true;
        }
    }
    if changed {
        refresh_window(cx);
    }
}

fn handle_msg(msg: DockMsg, cx: &mut App) {
    match msg {
        DockMsg::TasksChanged => reload_apps_async(cx),
        DockMsg::Audio { volume, muted } => {
            if let Some(d) = dock_mut(cx) {
                d.status.volume = volume;
                d.status.muted = muted;
                let w = d.window;
                let _ = w.update(cx, |_, _, cx| cx.notify());
            }
        }
        DockMsg::Network { wifi_on, ethernet } => {
            if let Some(d) = dock_mut(cx) {
                d.status.wifi_on = wifi_on;
                d.status.ethernet = ethernet;
                let w = d.window;
                let _ = w.update(cx, |_, _, cx| cx.notify());
            }
        }
        DockMsg::Battery { pct, charging } => {
            if let Some(d) = dock_mut(cx) {
                d.status.battery_pct = pct;
                d.status.charging = charging;
                let w = d.window;
                let _ = w.update(cx, |_, _, cx| cx.notify());
            }
        }
        DockMsg::IconLoaded { key, img } => {
            if let Some(d) = dock_mut(cx) {
                d.loading_icons.remove(&key);
                d.icons.insert(key, img);
                let w = d.window;
                let _ = w.update(cx, |_, _, cx| cx.notify());
            }
        }
        DockMsg::BinIconLoaded(img) => {
            if let Some(d) = dock_mut(cx) {
                d.bin_icon = Some(img);
                let w = d.window;
                let _ = w.update(cx, |_, _, cx| cx.notify());
            }
        }
    }
}

/// Fetches pinned + running apps on a background thread (never blocks UI thread).
fn reload_apps_async(cx: &mut App) {
    cx.spawn(async move |cx| {
        let apps = cx
            .background_executor()
            .spawn(async {
                let pins = rf_win::dock::pins::read_pins();
                let groups = rf_win::dock::identity::running_groups();
                let fg = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize
                };
                merge(&pins, groups, fg)
                    .into_iter()
                    .filter_map(|item| match item {
                        DockItem::App(a) => Some(a),
                        _ => None,
                    })
                    .collect::<Vec<DockApp>>()
            })
            .await;
        cx.update(|cx| {
            let mut to_load: Vec<(String, Vec<IconSource>)> = Vec::new();
            let tx = {
                let Some(d) = dock_mut(cx) else { return };
                d.apps = apps;
                for app in &d.apps {
                    if !d.icons.contains_key(&app.key) && d.loading_icons.insert(app.key.clone()) {
                        to_load.push((app.key.clone(), app.icon_chain()));
                    }
                }
                d.tx.clone()
            };
            if !to_load.is_empty() {
                cx.background_executor()
                    .spawn(async move {
                        for (key, chain) in to_load {
                            if let Some(img) = load_render_image(&chain, 96) {
                                let _ = tx.unbounded_send(DockMsg::IconLoaded { key, img });
                            }
                        }
                    })
                    .detach();
            }
            refresh_window(cx);
        });
    })
    .detach();
}

fn load_bin_icon_async(cx: &mut App) {
    let Some(tx) = cx.try_global::<MergedDock>().map(|d| d.tx.clone()) else {
        return;
    };
    cx.background_executor()
        .spawn(async move {
            let src = rf_win::dock::model::recycle_bin_icon(false)
                .unwrap_or_else(|| Place::RecycleBin.icon_source());
            if let Some(img) = load_render_image(&[src], 96) {
                let _ = tx.unbounded_send(DockMsg::BinIconLoaded(img));
            }
        })
        .detach();
}

fn load_render_image(chain: &[IconSource], px: u32) -> Option<Arc<RenderImage>> {
    let bgra = iconload::load_one(chain, px).ok()?;
    let buf = image::RgbaImage::from_raw(bgra.width, bgra.height, bgra.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// Builds the ordered slot list for our single merged Liquid Pill dock.
fn build_slots(apps: &[DockApp]) -> Vec<SlotKind> {
    let mut slots = Vec::with_capacity(apps.len() + 6);
    slots.push(SlotKind::Start);
    for (idx, app) in apps.iter().enumerate() {
        slots.push(SlotKind::App {
            index: idx,
            running: app.running(),
            focused: app.active,
        });
    }
    slots.push(SlotKind::Divider);
    slots.push(SlotKind::TrayOverflow);
    slots.push(SlotKind::StatusCluster);
    slots.push(SlotKind::Clock);
    slots.push(SlotKind::RecycleBin);
    slots
}

/// Snapshot passed to `MergedDockView::render`.
pub(crate) struct RenderSnapshot {
    pub layout: DockLayout,
    pub apps: Vec<DockApp>,
    pub icons: HashMap<String, Arc<RenderImage>>,
    pub bin_icon: Option<Arc<RenderImage>>,
    pub status: StatusInfo,
    pub bounce_offsets: HashMap<String, f32>,
    pub animating: bool,
    pub scale: f32,
}

pub(crate) fn snapshot_for_render(cx: &mut App) -> Option<RenderSnapshot> {
    let now = backdrop::now_ms() as f64;
    let d = dock_mut(cx)?;
    if !d.shown {
        return None;
    }
    let slots = build_slots(&d.apps);
    let pres = d.presence.value_at(now);
    let mut animating = !d.presence.at_rest(now);
    let mut bounce_offsets = HashMap::new();
    d.bounces.retain(|key, b| {
        let offset = b.sample(now);
        let rest = b.at_rest(now);
        if !rest || offset > 0.01 {
            bounce_offsets.insert(key.clone(), offset);
            animating = true;
            true
        } else {
            false
        }
    });
    let layout = compute_layout(
        &slots,
        d.pointer_x,
        pres,
        d.mon_width_logical,
        LiquidPillStyle::DEFAULT,
    );
    Some(RenderSnapshot {
        layout,
        apps: d.apps.clone(),
        icons: d.icons.clone(),
        bin_icon: d.bin_icon.clone(),
        status: d.status.clone(),
        bounce_offsets,
        animating,
        scale: d.scale.max(0.5),
    })
}

pub(crate) fn on_pointer_move(x_logical: f32, cx: &mut App) {
    let now = backdrop::now_ms() as f64;
    let policy = super::dock_magnification_policy(crate::settings::animations());
    let Some(d) = dock_mut(cx) else { return };
    let entering = d.pointer_x.is_none();
    d.pointer_x = Some(x_logical);
    if entering {
        d.presence.set_target(1.0, now, policy);
    }
    let w = d.window;
    let _ = w.update(cx, |_, _, cx| cx.notify());
}

pub(crate) fn on_pointer_leave(cx: &mut App) {
    let now = backdrop::now_ms() as f64;
    let policy = super::dock_magnification_policy(crate::settings::animations());
    let Some(d) = dock_mut(cx) else { return };
    d.pointer_x = None;
    d.presence.set_target(0.0, now, policy);
    let w = d.window;
    let _ = w.update(cx, |_, _, cx| cx.notify());
}

pub(crate) fn on_app_click(index: usize, cx: &mut App) {
    let now = backdrop::now_ms() as f64;
    let anim_cfg = super::current_animations();
    let bounce_policy = gs_anim::MotionPolicy::from_system_with_speed(
        anim_cfg.enabled && anim_cfg.launch_bounce,
        anim_cfg.clamped_speed(),
    );

    let app = {
        let Some(d) = dock_mut(cx) else { return };
        let Some(app) = d.apps.get(index).cloned() else {
            return;
        };
        if !app.running() {
            let b = d
                .bounces
                .entry(app.key.clone())
                .or_insert_with(LaunchBounce::idle);
            b.trigger(now, bounce_policy);
            let w = d.window;
            let _ = w.update(cx, |_, _, cx| cx.notify());
        }
        app
    };

    cx.background_executor()
        .spawn(async move {
            let fg = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize
            };
            let fg_min = rf_win::dock::winops::is_minimized(fg);
            match click_action(&app.windows, fg, fg_min) {
                ClickAction::Start => {
                    if let Some(launch) = &app.launch {
                        let _ = rf_win::dock::launch::start(launch);
                    }
                }
                ClickAction::Raise(hwnd) => {
                    rf_win::window::bring_to_front_quietly(hwnd);
                    unsafe {
                        let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
                        if windows::Win32::UI::WindowsAndMessaging::IsIconic(h).as_bool() {
                            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                                h,
                                windows::Win32::UI::WindowsAndMessaging::SW_RESTORE,
                            );
                        }
                        let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h);
                    }
                }
                ClickAction::Minimize(hwnd) => unsafe {
                    let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
                    let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                        h,
                        windows::Win32::UI::WindowsAndMessaging::SW_MINIMIZE,
                    );
                },
            }
        })
        .detach();
}

pub(crate) fn on_start_click(cx: &mut App) {
    cx.background_executor()
        .spawn(async { send_win_chord(None) })
        .detach();
}

pub(crate) fn on_tray_overflow_click(cx: &mut App) {
    // Win+B focuses system tray overflow; also cleanly opens quick tray when stock taskbar is hidden.
    cx.background_executor()
        .spawn(async { send_win_chord(Some(0x42)) }) // VK_B
        .detach();
}

pub(crate) fn on_status_click(cx: &mut App) {
    // Win+A opens Windows Quick Settings (Wi-Fi, Bluetooth, Volume, Brightness).
    cx.background_executor()
        .spawn(async { send_win_chord(Some(0x41)) }) // VK_A
        .detach();
}

pub(crate) fn on_clock_click(cx: &mut App) {
    // Win+N opens Windows Notification Center & Calendar.
    cx.background_executor()
        .spawn(async { send_win_chord(Some(0x4E)) }) // VK_N
        .detach();
}

pub(crate) fn on_volume_scroll(delta_y: f32, cx: &mut App) {
    let next = {
        let Some(d) = dock_mut(cx) else { return };
        let step = if delta_y > 0.0 { 0.04 } else { -0.04 };
        (d.status.volume + step).clamp(0.0, 1.0)
    };
    cx.background_executor()
        .spawn(async move { audio::set_volume(next) })
        .detach();
}

pub(crate) fn on_recycle_bin_click(cx: &mut App) {
    cx.background_executor()
        .spawn(async {
            let wide: Vec<u16> = "shell:RecycleBinFolder\0".encode_utf16().collect();
            let verb: Vec<u16> = "open\0".encode_utf16().collect();
            unsafe {
                let _ = windows::Win32::UI::Shell::ShellExecuteW(
                    None,
                    windows::core::PCWSTR(verb.as_ptr()),
                    windows::core::PCWSTR(wide.as_ptr()),
                    windows::core::PCWSTR::null(),
                    windows::core::PCWSTR::null(),
                    windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
                );
            }
        })
        .detach();
}

fn send_win_chord(vk: Option<u16>) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
        VIRTUAL_KEY, VK_LWIN,
    };
    let mk = |k: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: k,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    };
    let mut seq = vec![mk(VK_LWIN, false)];
    if let Some(code) = vk {
        let k = VIRTUAL_KEY(code);
        seq.push(mk(k, false));
        seq.push(mk(k, true));
    }
    seq.push(mk(VK_LWIN, true));
    unsafe {
        let _ = SendInput(&seq, std::mem::size_of::<INPUT>() as i32);
    }
}

fn refresh_window(cx: &mut App) {
    let Some((scale, mon_rect)) = primary_monitor(cx) else {
        return;
    };
    let dark = host::island_glass(Kind::Middle, cx).is_some_and(|g| g.borrow().dark());
    let mon_w_log = mon_rect.width() as f32 / scale;

    let Some(d) = dock_mut(cx) else { return };
    d.scale = scale;
    d.mon_width_logical = mon_w_log;
    let slots = build_slots(&d.apps);
    let lay = compute_layout(&slots, None, 0.0, mon_w_log, LiquidPillStyle::DEFAULT);
    let frame = host_rect_bottom_center(mon_rect, lay.host_width, scale);

    // Publish each running window's exact dock-icon rect (physical screen px) for Genie animations.
    {
        let st = LiquidPillStyle::DEFAULT;
        let mut map = icon_rect_map().lock().unwrap_or_else(|e| e.into_inner());
        map.clear();
        for slot in &lay.slots {
            if let SlotKind::App { index, .. } = slot.kind
                && let Some(app) = d.apps.get(index)
            {
                let top_log = lay.plate[1] + (st.plate_height - slot.width) * 0.5;
                let left = frame.left as f32 + slot.x * scale;
                let top = frame.top as f32 + top_log * scale;
                let size = slot.width * scale;
                let rect = gs_window_fx::FxRect::new(left, top, left + size, top + size);
                for &win_hwnd in &app.windows {
                    map.insert(win_hwnd, rect);
                }
            }
        }
    }

    let want_visible = !d.hidden_for_fullscreen;
    let hwnd = d.hwnd;
    let window = d.window;

    if !want_visible {
        if d.shown {
            d.shown = false;
            cx.spawn(async move |_| geo::hide(hwnd)).detach();
            let _ = window.update(cx, |v, window, cx| v.on_hidden(window, cx));
        }
        return;
    }

    let need_place = !d.shown || d.frame != frame;
    let first_show = !d.shown;
    d.frame = frame;
    d.shown = true;

    if need_place {
        cx.spawn(async move |cx| {
            if first_show {
                rf_win::window::set_dark_mode(hwnd, dark);
                rf_win::dock::grow::set_frameless(hwnd, true);
            }
            geo::show_at(hwnd, frame);
            if first_show {
                cx.update(|cx| {
                    let _ = window.update(cx, |v, window, cx| v.on_shown(dark, window, cx));
                });
            }
        })
        .detach();
    }
    let _ = window.update(cx, |_, _, cx| cx.notify());
}
