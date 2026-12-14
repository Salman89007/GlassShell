//! Top-center Dynamic Island controller (Phase 1B).
//!
//! Architecture:
//! - One fixed-size transparent GPUI popup window (`gs_island::max_frame_size()`),
//!   positioned top-center on the primary monitor (`top + TOP_MARGIN_LOGICAL`).
//! - Inside that fixed window, only the pill shape morphs using `gs_anim::RectAnimator`
//!   (`MotionPreset::Morph`) + `PopupGlass` + `rf_win::dock::hit::set_region`, so clicks
//!   outside the pill pass straight through to windows underneath and the OS window never
//!   resizes mid-spring.
//! - Idle CPU/GPU = 0: frames run only while the spring is moving (`!at_rest`), the Core
//!   Audio peak meter runs ONLY while music plays, and at most ONE background timer is
//!   scheduled to `IslandModel::tick()`'s next deadline.
//! - Respects Windows' "Animation effects" setting via `gs_anim::MotionPolicy`.
//! - Automatically hides when the primary monitor enters fullscreen.

mod meter;
mod sources;
mod view;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use gs_anim::{Animator, MotionPolicy, MotionPreset, RectAnimator};
use gs_island::{
    BatteryState, BluetoothState, IslandModel, IslandView, MediaState, NotificationState,
    PillSize, VolumeState, WeatherState, max_frame_size,
};
use rf_win::dock::layout::Rect;
use rf_win::dock::panel as geo;
use rf_win::sysstatus::media::{Artwork, Transport};

use super::super::backdrop;
use super::super::host::{self, Kind, MonId};
use view::TopIslandView;

/// Distance from the top edge of the primary monitor to the top of the host frame (logical px).
pub const TOP_MARGIN_LOGICAL: f32 = 8.0;
/// Top padding inside the host frame so overshoot/shadow never clips (logical px).
pub const FRAME_TOP_PAD: f32 = 4.0;

/// Events handled by the top-center Island.
#[derive(Clone, Debug)]
pub enum IslandEvent {
    Expand,
    Collapse,
    StartTimer { duration_ms: u64, label: String },
    PauseTimer,
    ResumeTimer,
    AddTimerMs(u64),
    CancelTimer,
    Media(Option<MediaState>),
    AudioLevel(f32),
    Weather(Option<WeatherState>),
    Volume(VolumeState),
    Battery(BatteryState),
    Bluetooth(BluetoothState),
    Notification(NotificationState),
    Tick,
}

struct TopIsland {
    window: WindowHandle<TopIslandView>,
    hwnd: isize,
    model: IslandModel,
    motion: RectAnimator,
    radius: Animator,
    shown: bool,
    hidden_for_fullscreen: bool,
    frame: Rect,
    scale: f32,
    wave_phase: u32,
    timer: Option<Task<()>>,
    _fs_watch: Option<Task<()>>,
    sources: Option<sources::Sources>,
}

impl Global for TopIsland {}

fn island_mut(cx: &mut App) -> Option<&mut TopIsland> {
    if cx.has_global::<TopIsland>() {
        Some(cx.global_mut::<TopIsland>())
    } else {
        None
    }
}

/// Computes the fixed host window rectangle (device px) centered at the top of `monitor_rect`.
pub(crate) fn frame_rect_top_center(monitor_rect: Rect, scale: f32) -> Rect {
    let s = scale.max(0.5);
    let (fw_log, fh_log) = max_frame_size();
    let fw = (fw_log * s).round() as i32;
    let fh = (fh_log * s).round() as i32;
    let top_margin = (TOP_MARGIN_LOGICAL * s).round() as i32;
    let mid_x = (monitor_rect.left + monitor_rect.right) / 2;
    let left = mid_x - fw / 2;
    let top = monitor_rect.top + top_margin;
    Rect::new(left, top, left + fw, top + fh)
}

/// Computes `(x, y, w, h)` in window-local logical px for a pill of `size`, centered
/// horizontally inside `max_frame_size()` and anchored at `FRAME_TOP_PAD`.
pub(crate) fn pill_rect_in_frame(size: PillSize) -> (f32, f32, f32, f32) {
    let (fw, _) = max_frame_size();
    let x = ((fw - size.width) / 2.0).max(0.0);
    (x, FRAME_TOP_PAD, size.width, size.height)
}

/// Starts or stops the top-center Island based on `glassshell.json`'s `island_enabled`.
pub(crate) fn on_settings(enabled: bool, cx: &mut App) {
    match (enabled, cx.has_global::<TopIsland>()) {
        (true, false) => start(cx),
        (false, true) => stop(cx),
        (true, true) => refresh(cx),
        (false, false) => {}
    }
}

fn primary_monitor_rect(cx: &App) -> Option<(f32, Rect)> {
    let (scale, work) = host::monitor_work(cx)?;
    let mon = host::dock_monitors(cx)
        .into_iter()
        .find(|(id, _)| id.is_home())
        .map(|(_, info)| info.rect)
        .unwrap_or(work);
    Some((scale, mon))
}

fn start(cx: &mut App) {
    if cx.has_global::<TopIsland>() {
        return;
    }
    let Some((scale, mon_rect)) = primary_monitor_rect(cx) else {
        return;
    };
    let frame = frame_rect_top_center(mon_rect, scale);
    let Some(window) = super::super::popup_win::open_hidden(
        max_frame_size(),
        None,
        frame,
        scale,
        |cx| apply(IslandEvent::Collapse, cx),
        |window, cx| TopIslandView::new(window, cx),
        cx,
    ) else {
        return;
    };
    let hwnd = window.read_with(cx, |v, _| v.hwnd()).unwrap_or(0);
    let now = backdrop::now_ms();
    let model = IslandModel::new();
    let init_view = model.view(now);
    let (px, py, pw, ph) = pill_rect_in_frame(init_view.size);
    let mut motion = RectAnimator::new(px, py, pw, ph, MotionPreset::Morph);
    motion.snap(px, py, pw, ph, now as f64);
    let mut radius = Animator::with_eps(init_view.size.radius, MotionPreset::Morph, 0.25);
    radius.snap(init_view.size.radius, now as f64);

    // Lightweight 1-second fullscreen watcher so the pill never floats over games/videos.
    let fs_watch = cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_secs(1)).await;
        cx.update(check_fullscreen);
    });

    cx.set_global(TopIsland {
        window,
        hwnd,
        model,
        motion,
        radius,
        shown: false,
        hidden_for_fullscreen: false,
        frame,
        scale,
        wave_phase: 0,
        timer: None,
        _fs_watch: Some(fs_watch),
        sources: None,
    });

    // Start live SMTC, weather, audio, battery, Bluetooth, and toast subscriptions.
    let started_sources = sources::start(cx);
    if let Some(i) = island_mut(cx) {
        i.sources = Some(started_sources);
    }

    log::info!("glassshell: top-center Dynamic Island started");
    refresh(cx);
}

fn stop(cx: &mut App) {
    if !cx.has_global::<TopIsland>() {
        return;
    }
    let island = cx.remove_global::<TopIsland>();
    let hwnd = island.hwnd;
    let _ = island.window.update(cx, |v, window, cx| {
        v.on_hidden(window, cx);
        window.remove_window();
    });
    cx.spawn(async move |_| geo::hide(hwnd)).detach();
    log::info!("glassshell: top-center Dynamic Island stopped");
}

fn check_fullscreen(cx: &mut App) {
    let fs = host::is_fullscreen_on(MonId::HOME, cx);
    let changed = cx
        .try_global::<TopIsland>()
        .is_some_and(|i| i.hidden_for_fullscreen != fs);
    if !changed {
        return;
    }
    if let Some(i) = island_mut(cx) {
        i.hidden_for_fullscreen = fs;
        if fs {
            i.model.collapse(backdrop::now_ms());
        }
    }
    refresh(cx);
}

/// Sends SMTC transport command (Previous / PlayPause / Next) to the active media session.
pub(crate) fn send_transport(t: Transport, cx: &App) {
    if let Some(src) = cx.try_global::<TopIsland>().and_then(|i| i.sources.as_ref()) {
        src.transport(t);
    }
}

/// Latest decoded album artwork for the playing track (cached as `RenderImage` by `view.rs`).
pub(crate) fn current_artwork() -> Option<Arc<Artwork>> {
    sources::current_artwork()
}

pub(crate) fn wave_phase(cx: &App) -> u32 {
    cx.try_global::<TopIsland>().map_or(0, |i| i.wave_phase)
}

/// Applies an event to the Island model and updates the spring/window.
pub(crate) fn apply(event: IslandEvent, cx: &mut App) {
    let now = backdrop::now_ms();
    let Some(i) = island_mut(cx) else {
        return;
    };
    match event {
        IslandEvent::Expand => i.model.expand(now),
        IslandEvent::Collapse => i.model.collapse(now),
        IslandEvent::StartTimer { duration_ms, label } => {
            i.model.start_timer(duration_ms, label, now);
            i.model.collapse(now);
        }
        IslandEvent::PauseTimer => i.model.pause_timer(now),
        IslandEvent::ResumeTimer => i.model.resume_timer(now),
        IslandEvent::AddTimerMs(ms) => i.model.add_timer_ms(ms, now),
        IslandEvent::CancelTimer => {
            i.model.cancel_timer();
            i.model.collapse(now);
        }
        IslandEvent::Media(m) => i.model.set_media(m, now),
        IslandEvent::AudioLevel(lvl) => {
            // Fast path: audio peak updates only repaint the waveform bars; no layout/spring reset.
            i.model.set_media_audio_level(lvl);
            i.wave_phase = i.wave_phase.wrapping_add(1);
            let win = i.window;
            let _ = win.update(cx, |_, _, cx| cx.notify());
            return;
        }
        IslandEvent::Weather(w) => i.model.set_weather(w),
        IslandEvent::Volume(v) => i.model.push_volume(v, now),
        IslandEvent::Battery(b) => i.model.push_battery(b, now),
        IslandEvent::Bluetooth(bt) => i.model.push_bluetooth(bt, now),
        IslandEvent::Notification(n) => i.model.push_notification(n, now),
        IslandEvent::Tick => {}
    }
    refresh(cx);
}

/// Snapshot of the current model view for `TopIslandView::render`.
pub(crate) fn current_view(cx: &App) -> Option<IslandView> {
    let i = cx.try_global::<TopIsland>()?;
    Some(i.model.view(backdrop::now_ms()))
}

pub(crate) fn is_expanded(cx: &App) -> bool {
    cx.try_global::<TopIsland>()
        .is_some_and(|i| i.model.is_expanded())
}

/// Returns `(rect_logical [x, y, w, h], radius_logical, still_moving, scale)` for rendering.
pub(crate) fn pill_now(cx: &App) -> Option<([f32; 4], f32, bool, f32)> {
    let i = cx.try_global::<TopIsland>().filter(|i| i.shown)?;
    let now = backdrop::now_ms() as f64;
    let (x, y, w, h) = i.motion.rect_at(now);
    let r = i.radius.value_at(now).max(4.0);
    let moving = !i.motion.at_rest(now) || !i.radius.at_rest(now);
    Some(([x, y, w, h], r, moving, i.scale.max(0.5)))
}

fn refresh(cx: &mut App) {
    let now = backdrop::now_ms();
    let policy = MotionPolicy::new(!crate::settings::animations());
    let Some((scale, mon_rect)) = primary_monitor_rect(cx) else {
        return;
    };
    let frame = frame_rect_top_center(mon_rect, scale);
    let dark = host::island_glass(Kind::Middle, cx).is_some_and(|g| g.borrow().dark());

    let Some(i) = island_mut(cx) else {
        return;
    };
    let next_wake = i.model.tick(now);
    let view = i.model.view(now);
    let (tx, ty, tw, th) = pill_rect_in_frame(view.size);
    i.motion.set_target(tx, ty, tw, th, now as f64, policy);
    i.radius
        .set_target(view.size.radius, now as f64, policy);

    let want_visible = !i.hidden_for_fullscreen;
    let hwnd = i.hwnd;
    let window = i.window;

    if !want_visible {
        if i.shown {
            i.shown = false;
            // Hide on the message loop (never synchronously inside an app update).
            cx.spawn(async move |_| geo::hide(hwnd)).detach();
            let _ = window.update(cx, |v, window, cx| v.on_hidden(window, cx));
        }
        schedule_wake(next_wake, cx);
        return;
    }

    let need_place = !i.shown || i.frame != frame || (i.scale - scale).abs() > 0.01;
    let first_show = !i.shown;
    i.frame = frame;
    i.scale = scale;
    i.shown = true;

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
    schedule_wake(next_wake, cx);
}

/// Schedules ONE timer to `next_wake`, or cancels any pending timer if `None` (0 idle wakeups).
fn schedule_wake(next_wake: Option<u64>, cx: &mut App) {
    let Some(at) = next_wake else {
        if let Some(i) = island_mut(cx) {
            i.timer = None;
        }
        return;
    };
    let wait = at.saturating_sub(backdrop::now_ms()) + 8;
    let task = cx.spawn(async move |cx| {
        cx.background_executor()
            .timer(Duration::from_millis(wait))
            .await;
        cx.update(|cx| apply(IslandEvent::Tick, cx));
    });
    if let Some(i) = island_mut(cx) {
        i.timer = Some(task);
    }
}

#[cfg(test)]
mod tests {
    use super::{FRAME_TOP_PAD, TOP_MARGIN_LOGICAL, frame_rect_top_center, pill_rect_in_frame};
    use gs_island::{IslandForm, IslandKind, max_frame_size, pill_size};
    use rf_win::dock::layout::Rect;

    #[test]
    fn frame_is_horizontally_centered_at_top_of_monitor() {
        // 1920x1080 monitor at 100% DPI
        let mon = Rect::new(0, 0, 1920, 1080);
        let f = frame_rect_top_center(mon, 1.0);
        let (fw, fh) = max_frame_size();
        assert_eq!(f.width(), fw as i32);
        assert_eq!(f.height(), fh as i32);
        assert_eq!(f.top, TOP_MARGIN_LOGICAL as i32);
        assert_eq!((f.left + f.right) / 2, 960);
    }

    #[test]
    fn pill_is_centered_inside_frame_and_anchored_near_top() {
        let idle = pill_size(IslandKind::Idle, IslandForm::Idle);
        let (x, y, w, h) = pill_rect_in_frame(idle);
        let (fw, _) = max_frame_size();
        assert!(((x + w / 2.0) - fw / 2.0).abs() < 0.01);
        assert_eq!(y, FRAME_TOP_PAD);
        assert_eq!(w, idle.width);
        assert_eq!(h, idle.height);
    }
}
