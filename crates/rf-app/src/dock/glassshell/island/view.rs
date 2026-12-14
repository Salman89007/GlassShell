//! GPUI view for GlassShell's top-center Dynamic Island (Phase 1B).
//!
//! Draws the morphing HyperGlass pill inside the fixed popup window and updates the
//! Win32 hit-test region (`rf_win::dock::hit::set_region`) so clicks beside the pill
//! pass through to applications underneath.
//!
//! Frame pacing: calls `window.request_animation_frame()` ONLY while `moving == true`.
//! Once `gs_anim::RectAnimator` reaches rest, zero redraw frames are requested.

use std::sync::Arc;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gs_island::{IslandContent, IslandForm, MediaState, NotificationState, TimerState, format_mm_ss};
use rf_win::sysstatus::media::Transport;

use super::super::super::panel_parts::Look;
use super::IslandEvent;
use super::meter::waveform_bars;
use crate::glass_watch::{self, PopupGlass};

pub struct TopIslandView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    focus: FocusHandle,
    _activation: Option<Subscription>,
    /// Last `(shape, radius)` sent to HyperGlass + Win32 region (device px).
    sent: Option<([f32; 4], f32)>,
    /// Cached album artwork `RenderImage` keyed by `Artwork::id` (decoded once per track).
    cover: Option<(u64, Arc<RenderImage>)>,
}

impl TopIslandView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Clicking another window collapses the expanded card automatically.
        let activation = cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() && super::is_expanded(cx) {
                cx.defer(|cx| super::apply(IslandEvent::Collapse, cx));
            }
        });
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            focus: cx.focus_handle(),
            _activation: Some(activation),
            sent: None,
            cover: None,
        }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub fn on_shown(&mut self, dark: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.sent = None;
        if self.popup.is_none() {
            let (shape, radius) = super::pill_now(cx).map_or(
                ([0.0, 0.0, 120.0, 32.0], 16.0),
                |(r, rad, _, s)| ([r[0] * s, r[1] * s, r[2] * s, r[3] * s], rad * s),
            );
            self.popup = Some(PopupGlass::start_dock_panel_shaped(
                self.hwnd, dark, shape, radius,
            ));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| {
                this.popup.as_mut()
            }));
        }
        cx.notify();
    }

    pub fn on_hidden(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = false;
        self.popup = None;
        self._watch = None;
        self.sent = None;
        cx.notify();
    }

    fn resolve_cover(&mut self) -> Option<Arc<RenderImage>> {
        let art = super::current_artwork()?;
        if self.cover.as_ref().map(|c| c.0) != Some(art.id) {
            self.cover = super::super::super::control_centre::art_image(&art)
                .map(|img| (art.id, img));
        }
        self.cover.as_ref().map(|c| c.1.clone())
    }

    /// Updates HyperGlass shape and click-through region only when the pill actually moved.
    fn sync_shape(&mut self, shape: [f32; 4], radius: f32, dark: bool, cx: &mut Context<Self>) {
        let key = (shape, radius);
        if self.sent == Some(key) {
            return;
        }
        self.sent = Some(key);
        let hwnd = self.hwnd;
        cx.spawn(async move |_, _| {
            rf_win::glass::set_options(
                hwnd,
                rf_win::glass::GlassOptions {
                    dark,
                    radius_px: Some(radius),
                    cut_corners: true,
                    shape: Some(shape),
                    shadow: None,
                },
            );
            let mut rc = windows::Win32::Foundation::RECT::default();
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                    windows::Win32::Foundation::HWND(hwnd as *mut _),
                    &mut rc,
                )
            };
            rf_win::dock::hit::set_region(
                hwnd,
                &rf_win::dock::hit::parts(
                    shape,
                    radius,
                    &[],
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                ),
            );
        })
        .detach();
    }
}

#[derive(Clone, Copy)]
struct Ink {
    text: Hsla,
    quiet: Hsla,
    accent: Hsla,
    capsule: Hsla,
    border: Hsla,
    surface: Hsla,
}

impl Render for TopIslandView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some((pill, rad, moving, scale)) = super::pill_now(cx).filter(|_| self.shown) else {
            return div().size_full().into_any_element();
        };
        if moving {
            // Keep smooth 60/120/240 Hz frames ONLY while the spring is moving.
            window.request_animation_frame();
        }

        let Some(middle) =
            super::super::super::host::island_glass(super::super::super::host::Kind::Middle, cx)
        else {
            return div().size_full().into_any_element();
        };
        let (pal, _) = super::super::super::host::frame_palette(&middle, window);
        let look = Look::of(pal);

        self.sync_shape(
            [
                pill[0] * scale,
                pill[1] * scale,
                pill[2] * scale,
                pill[3] * scale,
            ],
            rad * scale,
            look.dark,
            cx,
        );

        let plain = self.popup.as_ref().is_none_or(|g| g.fallback());
        let fill = glass_watch::dock_panel_fill(look.dark, plain);
        let ink = Ink {
            text: look.pal.text().hsla(),
            quiet: look.pal.text_secondary().hsla(),
            accent: look.accent,
            capsule: if look.dark {
                gpui_kit::black().opacity(0.42)
            } else {
                gpui_kit::white().opacity(0.42)
            },
            border: if look.dark {
                gpui_kit::white().opacity(0.14)
            } else {
                gpui_kit::black().opacity(0.10)
            },
            surface: if look.dark {
                gpui_kit::white().opacity(0.10)
            } else {
                gpui_kit::black().opacity(0.08)
            },
        };

        let Some(view) = super::current_view(cx) else {
            return div().size_full().into_any_element();
        };
        let cover = matches!(view.content, IslandContent::Media(_))
            .then(|| self.resolve_cover())
            .flatten();
        let phase = super::wave_phase(cx);

        let body = match view.form {
            IslandForm::Expanded => render_expanded(&view.content, cover, phase, ink, cx),
            IslandForm::Idle | IslandForm::Compact => {
                render_compact(&view.content, cover, phase, ink)
            }
        };

        div()
            .id("gs-top-island")
            .relative()
            .size_full()
            .text_size(px(12.5))
            .text_color(ink.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.defer(|cx| super::apply(IslandEvent::Collapse, cx));
                }
            }))
            // Glass pill backdrop + subtle Windows 12 specular border
            .child(
                div()
                    .absolute()
                    .left(px(pill[0]))
                    .top(px(pill[1]))
                    .w(px(pill[2]))
                    .h(px(pill[3]))
                    .rounded(px(rad))
                    .border_1()
                    .border_color(ink.border)
                    .bg(fill)
                    .bg(ink.capsule),
            )
            // Interactive pill content
            .child(
                div()
                    .id("gs-top-island-body")
                    .absolute()
                    .left(px(pill[0]))
                    .top(px(pill[1]))
                    .w(px(pill[2]))
                    .h(px(pill[3]))
                    .rounded(px(rad))
                    .overflow_hidden()
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            if super::is_expanded(cx) {
                                cx.defer(|cx| super::apply(IslandEvent::Collapse, cx));
                            } else {
                                // Only take keyboard focus on Expand so Escape collapses it.
                                rf_win::window::bring_to_front_quietly(this.hwnd);
                                window.focus(&this.focus, cx);
                                cx.defer(|cx| super::apply(IslandEvent::Expand, cx));
                            }
                        }),
                    )
                    .child(body),
            )
            .into_any_element()
    }
}

/// Five vertical bars driven by the real Core Audio output peak level.
fn render_waveform(level: f32, playing: bool, phase: u32, max_h: f32, ink: Ink) -> AnyElement {
    let bars = waveform_bars(level, playing, phase);
    let mut row = h_flex().gap(px(2.)).items_center().h(px(max_h));
    for h_norm in bars {
        let bar_h = (h_norm * max_h).max(3.0);
        row = row.child(
            div()
                .w(px(2.5))
                .h(px(bar_h))
                .rounded_full()
                .bg(if playing { ink.accent } else { ink.quiet }),
        );
    }
    row.into_any_element()
}

fn render_compact(
    content: &IslandContent,
    cover: Option<Arc<RenderImage>>,
    phase: u32,
    ink: Ink,
) -> AnyElement {
    match content {
        IslandContent::Idle => h_flex()
            .size_full()
            .px(px(14.))
            .gap(px(8.))
            .items_center()
            .justify_center()
            .child(div().size(px(7.)).rounded_full().bg(ink.accent))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(ink.quiet)
                    .child("GlassShell"),
            )
            .into_any_element(),
        IslandContent::Weather(w) => h_flex()
            .size_full()
            .px(px(12.))
            .gap(px(6.))
            .items_center()
            .justify_center()
            .child(div().text_size(px(13.)).child(w.glyph.to_string()))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{}°", w.temp_c.round() as i32)),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(ink.quiet)
                    .child(w.condition.clone()),
            )
            .into_any_element(),
        IslandContent::Timer(t) => render_timer_compact(t, ink),
        IslandContent::Media(m) => {
            let art_el = match cover {
                Some(img) => gpui_kit::img(img)
                    .size(px(24.))
                    .flex_shrink_0()
                    .rounded(px(6.))
                    .into_any_element(),
                None => div()
                    .size(px(24.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(ink.accent.opacity(0.22))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(L::Music).size(px(13.)).text_color(ink.accent))
                    .into_any_element(),
            };
            h_flex()
                .size_full()
                .px(px(8.))
                .pr(px(12.))
                .gap(px(8.))
                .items_center()
                .child(art_el)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(m.title.clone()),
                )
                .child(render_waveform(m.audio_level, m.playing, phase, 16.0, ink))
                .into_any_element()
        }
        IslandContent::Volume(v) => h_flex()
            .size_full()
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .child(
                Icon::new(if v.muted { L::VolumeX } else { L::Volume2 })
                    .size(px(14.))
                    .text_color(ink.accent),
            )
            .child(
                div()
                    .flex_1()
                    .h(px(5.))
                    .rounded_full()
                    .bg(ink.surface)
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .bg(ink.accent)
                            .w(relative(if v.muted {
                                0.0
                            } else {
                                v.level.clamp(0.0, 1.0)
                            })),
                    ),
            )
            .child(
                div()
                    .w(px(34.))
                    .text_right()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!(
                        "{}%",
                        (v.level.clamp(0.0, 1.0) * 100.0).round() as i32
                    )),
            )
            .into_any_element(),
        IslandContent::Battery(b) => h_flex()
            .size_full()
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .justify_center()
            .child(
                Icon::new(if b.plugged {
                    L::BatteryCharging
                } else {
                    L::BatteryLow
                })
                .size(px(14.))
                .text_color(ink.accent),
            )
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(format!("{}%", b.percent)),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(ink.quiet)
                    .child(if b.plugged {
                        "Charging"
                    } else if b.low {
                        "Low Battery"
                    } else {
                        "Battery"
                    }),
            )
            .into_any_element(),
        IslandContent::Bluetooth(bt) => h_flex()
            .size_full()
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .justify_center()
            .child(Icon::new(L::Headphones).size(px(14.)).text_color(ink.accent))
            .child(
                div()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(bt.device_name.clone()),
            )
            .children(bt.battery.map(|p| {
                div()
                    .text_size(px(11.))
                    .text_color(ink.quiet)
                    .child(format!("{p}%"))
            }))
            .into_any_element(),
        IslandContent::Notification(n) => h_flex()
            .size_full()
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .child(Icon::new(L::Bell).size(px(14.)).text_color(ink.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(n.title.clone()),
            )
            .into_any_element(),
    }
}

fn render_timer_compact(t: &TimerState, ink: Ink) -> AnyElement {
    h_flex()
        .size_full()
        .px(px(12.))
        .gap(px(8.))
        .items_center()
        .justify_between()
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(Icon::new(L::Clock).size(px(14.)).text_color(ink.accent))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(ink.quiet)
                        .child(if t.finished {
                            "Done".to_string()
                        } else {
                            t.label.clone()
                        }),
                ),
        )
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if t.finished { ink.accent } else { ink.text })
                .child(format_mm_ss(t.remaining_ms)),
        )
        .into_any_element()
}

fn render_expanded(
    content: &IslandContent,
    cover: Option<Arc<RenderImage>>,
    phase: u32,
    ink: Ink,
    cx: &mut Context<TopIslandView>,
) -> AnyElement {
    match content {
        IslandContent::Media(m) => render_media_expanded(m, cover, phase, ink, cx),
        IslandContent::Timer(t) => render_timer_expanded(t, ink, cx),
        IslandContent::Notification(n) => render_notification_expanded(n, ink),
        IslandContent::Idle | IslandContent::Weather(_) => render_quick_panel(content, ink, cx),
        other => v_flex()
            .size_full()
            .p(px(16.))
            .items_center()
            .justify_center()
            .gap(px(8.))
            .child(render_compact(other, None, phase, ink))
            .into_any_element(),
    }
}

fn render_media_expanded(
    m: &MediaState,
    cover: Option<Arc<RenderImage>>,
    phase: u32,
    ink: Ink,
    cx: &mut Context<TopIslandView>,
) -> AnyElement {
    let art_el = match cover {
        Some(img) => gpui_kit::img(img)
            .size(px(48.))
            .flex_shrink_0()
            .rounded(px(10.))
            .into_any_element(),
        None => div()
            .size(px(48.))
            .flex_shrink_0()
            .rounded(px(10.))
            .bg(ink.accent.opacity(0.20))
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(L::Music).size(px(22.)).text_color(ink.accent))
            .into_any_element(),
    };

    let ctrl_btn = |id: &'static str, icon: L, t: Transport, primary: bool, cx: &mut Context<TopIslandView>| {
        let d = if primary { 38.0 } else { 32.0 };
        div()
            .id(id)
            .size(px(d))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(primary, |b| b.bg(gpui_kit::white()))
            .when(!primary, |b| b.bg(ink.surface))
            .hover(move |s| {
                s.bg(if primary {
                    gpui_kit::white().opacity(0.85)
                } else {
                    ink.accent.opacity(0.28)
                })
            })
            .child(Icon::new(icon).size(px(if primary { 17. } else { 15. })).text_color(
                if primary {
                    gpui_kit::black()
                } else {
                    ink.text
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    super::send_transport(t, cx);
                }),
            )
    };

    let subtitle = if !m.artist.is_empty() && !m.app.is_empty() {
        format!("{} · {}", m.artist, m.app)
    } else if !m.artist.is_empty() {
        m.artist.clone()
    } else {
        m.app.clone()
    };

    v_flex()
        .size_full()
        .p(px(16.))
        .justify_between()
        .child(
            h_flex()
                .gap(px(12.))
                .items_center()
                .child(art_el)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(14.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(m.title.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.5))
                                .text_color(ink.quiet)
                                .child(subtitle),
                        ),
                )
                .child(render_waveform(m.audio_level, m.playing, phase, 22.0, ink)),
        )
        .child(
            h_flex()
                .gap(px(16.))
                .items_center()
                .justify_center()
                .child(ctrl_btn("gs-m-prev", L::SkipBack, Transport::Previous, false, cx))
                .child(ctrl_btn(
                    "gs-m-toggle",
                    if m.playing { L::Pause } else { L::Play },
                    Transport::PlayPause,
                    true,
                    cx,
                ))
                .child(ctrl_btn("gs-m-next", L::SkipForward, Transport::Next, false, cx)),
        )
        .into_any_element()
}

fn render_notification_expanded(n: &NotificationState, ink: Ink) -> AnyElement {
    v_flex()
        .size_full()
        .p(px(16.))
        .gap(px(6.))
        .justify_center()
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(Icon::new(L::Bell).size(px(13.)).text_color(ink.accent))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(ink.quiet)
                        .child(n.app_name.clone()),
                ),
        )
        .child(
            div()
                .truncate()
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(n.title.clone()),
        )
        .when(!n.body.is_empty(), |col| {
            col.child(
                div()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(ink.quiet)
                    .child(n.body.clone()),
            )
        })
        .into_any_element()
}

fn render_quick_panel(
    content: &IslandContent,
    ink: Ink,
    cx: &mut Context<TopIslandView>,
) -> AnyElement {
    let chip = |id: &'static str, text: &'static str, secs: u64, cx: &mut Context<TopIslandView>| {
        div()
            .id(id)
            .px(px(12.))
            .py(px(6.))
            .rounded_full()
            .bg(ink.surface)
            .hover(move |s| s.bg(ink.accent.opacity(0.28)))
            .cursor_pointer()
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .child(text)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.defer(move |cx| {
                        super::apply(
                            IslandEvent::StartTimer {
                                duration_ms: secs * 1000,
                                label: format!("Timer {text}"),
                            },
                            cx,
                        )
                    });
                }),
            )
    };

    let header = match content {
        IslandContent::Weather(w) => format!(
            "{} {}° · {} ({})",
            w.glyph,
            w.temp_c.round() as i32,
            w.condition,
            w.city
        ),
        _ => "Quick Timer".to_string(),
    };

    v_flex()
        .size_full()
        .p(px(16.))
        .justify_between()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(13.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(header),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(ink.quiet)
                        .child("Esc to close"),
                ),
        )
        .child(
            h_flex()
                .gap(px(8.))
                .items_center()
                .justify_center()
                .child(chip("gs-t-1m", "1 min", 60, cx))
                .child(chip("gs-t-5m", "5 min", 300, cx))
                .child(chip("gs-t-15m", "15 min", 900, cx)),
        )
        .into_any_element()
}

fn render_timer_expanded(
    t: &TimerState,
    ink: Ink,
    cx: &mut Context<TopIslandView>,
) -> AnyElement {
    let running = t.running;
    let action_btn = |id: &'static str,
                      label: &'static str,
                      accent_fill: bool,
                      ev: IslandEvent,
                      cx: &mut Context<TopIslandView>| {
        div()
            .id(id)
            .px(px(12.))
            .py(px(6.))
            .rounded_full()
            .bg(if accent_fill { ink.accent } else { ink.surface })
            .text_color(if accent_fill { gpui_kit::white() } else { ink.text })
            .cursor_pointer()
            .text_size(px(12.))
            .font_weight(FontWeight::MEDIUM)
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    let ev = ev.clone();
                    cx.defer(move |cx| super::apply(ev, cx));
                }),
            )
    };

    v_flex()
        .size_full()
        .p(px(16.))
        .justify_between()
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(ink.quiet)
                        .child(if t.finished {
                            "Timer finished".to_string()
                        } else {
                            t.label.clone()
                        }),
                )
                .child(
                    div()
                        .text_size(px(22.))
                        .font_weight(FontWeight::BOLD)
                        .child(format_mm_ss(t.remaining_ms)),
                ),
        )
        .child(
            h_flex()
                .gap(px(8.))
                .justify_center()
                .child(action_btn(
                    "gs-timer-toggle",
                    if running { "Pause" } else { "Resume" },
                    true,
                    if running {
                        IslandEvent::PauseTimer
                    } else {
                        IslandEvent::ResumeTimer
                    },
                    cx,
                ))
                .child(action_btn(
                    "gs-timer-plus1",
                    "+1 min",
                    false,
                    IslandEvent::AddTimerMs(60_000),
                    cx,
                ))
                .child(action_btn(
                    "gs-timer-cancel",
                    "Cancel",
                    false,
                    IslandEvent::CancelTimer,
                    cx,
                )),
        )
        .into_any_element()
}
