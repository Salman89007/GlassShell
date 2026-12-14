//! GPUI renderer for GlassShell's unique merged dock (Option A — "Liquid Pill").
//!
//! Visual design:
//! - One floating, centered HyperGlass capsule (`22 px` radius, `10 px` float) sharing
//!   the exact `42%` glass tint and crisp `1 px` top specular rim of the Dynamic Island.
//! - Original 4-tile geometric Start mark, magnified + lifted app icons (`1.48x` peak,
//!   `6 px` lift) with launch bounce, glowing pill running indicators (`10x3 px` active /
//!   `4x3 px` idle), floating mini-glass tooltip above hovered icons, vertical glass
//!   divider, system tray cluster (overflow, Wi-Fi, Volume, Battery), live Clock, and
//!   Recycle Bin.
//! - Zero idle frames: calls `window.request_animation_frame()` ONLY while `animating`.

use std::sync::Arc;

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;
use gs_dock::{LiquidPillStyle, SlotKind, SlotRect};

use super::super::super::panel_parts::Look;
use super::StatusInfo;
use crate::glass_watch::{self, PopupGlass};

pub struct MergedDockView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    sent: Option<([f32; 4], f32)>,
}

impl MergedDockView {
    pub fn new(window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            sent: None,
        }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub fn on_shown(&mut self, dark: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.sent = None;
        if self.popup.is_none() {
            let st = LiquidPillStyle::DEFAULT;
            let init_shape = [0.0, st.hover_headroom, 600.0, st.plate_height];
            self.popup = Some(PopupGlass::start_dock_panel_shaped(
                self.hwnd,
                dark,
                init_shape,
                st.plate_radius,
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

    fn sync_glass_and_region(
        &mut self,
        plate_dev: [f32; 4],
        radius_dev: f32,
        dark: bool,
        cx: &mut Context<Self>,
    ) {
        let key = (plate_dev, radius_dev);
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
                    radius_px: Some(radius_dev),
                    cut_corners: true,
                    shape: Some(plate_dev),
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
            // Include the plate + hover headroom strip above the plate in hit region so
            // lifted icons remain clickable while left/right margins stay click-through.
            let extra = [[
                plate_dev[0],
                (plate_dev[1] - 20.0).max(0.0),
                plate_dev[2],
                24.0,
            ]];
            rf_win::dock::hit::set_region(
                hwnd,
                &rf_win::dock::hit::parts(
                    plate_dev,
                    radius_dev,
                    &extra,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                ),
            );
        })
        .detach();
    }
}

#[derive(Clone, Copy)]
struct PillInk {
    text: Hsla,
    quiet: Hsla,
    accent: Hsla,
    capsule: Hsla,
    top_rim: Hsla,
    border: Hsla,
    divider: Hsla,
    surface: Hsla,
    tooltip_bg: Hsla,
}

impl Render for MergedDockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown {
            return div().size_full().into_any_element();
        }
        let Some(snap) = super::snapshot_for_render(cx) else {
            return div().size_full().into_any_element();
        };
        if snap.animating {
            window.request_animation_frame();
        }

        let Some(middle) =
            super::super::super::host::island_glass(super::super::super::host::Kind::Middle, cx)
        else {
            return div().size_full().into_any_element();
        };
        let (pal, _) = super::super::super::host::frame_palette(&middle, window);
        let look = Look::of(pal);
        let st = LiquidPillStyle::DEFAULT;
        let p = snap.layout.plate;
        let s = snap.scale;

        self.sync_glass_and_region(
            [p[0] * s, p[1] * s, p[2] * s, p[3] * s],
            st.plate_radius * s,
            look.dark,
            cx,
        );

        let plain = self.popup.as_ref().is_none_or(|g| g.fallback());
        let fill = glass_watch::dock_panel_fill(look.dark, plain);
        let ink = PillInk {
            text: look.pal.text().hsla(),
            quiet: look.pal.text_secondary().hsla(),
            accent: look.accent,
            capsule: if look.dark {
                gpui_kit::black().opacity(st.glass_tint_alpha)
            } else {
                gpui_kit::white().opacity(st.glass_tint_alpha)
            },
            top_rim: if look.dark {
                gpui_kit::white().opacity(st.top_specular_alpha_dark)
            } else {
                gpui_kit::white().opacity(st.top_specular_alpha_light)
            },
            border: if look.dark {
                gpui_kit::white().opacity(0.14)
            } else {
                gpui_kit::black().opacity(0.11)
            },
            divider: if look.dark {
                gpui_kit::white().opacity(0.16)
            } else {
                gpui_kit::black().opacity(0.14)
            },
            surface: if look.dark {
                gpui_kit::white().opacity(0.10)
            } else {
                gpui_kit::black().opacity(0.08)
            },
            tooltip_bg: if look.dark {
                gpui_kit::black().opacity(0.76)
            } else {
                gpui_kit::white().opacity(0.86)
            },
        };

        let mut root = div()
            .id("gs-merged-dock")
            .relative()
            .size_full()
            .text_color(ink.text)
            .on_mouse_move(cx.listener(|_, ev: &MouseMoveEvent, _, cx| {
                let x: f32 = ev.position.x.into();
                cx.defer(move |cx| super::on_pointer_move(x, cx));
            }))
            .on_hover(cx.listener(|_, hovering: &bool, _, cx| {
                if !hovering {
                    cx.defer(super::on_pointer_leave);
                }
            }));

        // 1. Liquid Pill glass capsule plate + crisp 1 px top specular rim
        root = root.child(
            div()
                .absolute()
                .left(px(p[0]))
                .top(px(p[1]))
                .w(px(p[2]))
                .h(px(p[3]))
                .rounded(px(st.plate_radius))
                .border_1()
                .border_color(ink.border)
                .bg(fill)
                .bg(ink.capsule)
                .overflow_hidden()
                .child(
                    // Crisp top glass highlight catching overhead light
                    div()
                        .absolute()
                        .left(px(14.))
                        .right(px(14.))
                        .top(px(0.))
                        .h(px(1.))
                        .bg(ink.top_rim),
                ),
        );

        // 2. Render every slot at its exact magnified/lifted position
        for (slot_idx, slot) in snap.layout.slots.iter().enumerate() {
            let bounce = match &slot.kind {
                SlotKind::App { index, .. } => snap
                    .apps
                    .get(*index)
                    .and_then(|a| snap.bounce_offsets.get(&a.key))
                    .copied()
                    .unwrap_or(0.0),
                _ => 0.0,
            };
            root = root.child(render_slot(
                slot_idx,
                slot,
                p[1],
                bounce,
                st,
                &snap.apps,
                &snap.icons,
                snap.bin_icon.as_ref(),
                &snap.status,
                ink,
                cx,
            ));
        }

        // 3. Floating mini-glass tooltip above the hovered icon
        if let (Some(hov), Some((tx, ty))) = (snap.layout.hovered, snap.layout.tooltip_anchor)
            && let Some(label) = tooltip_label(&snap.layout.slots[hov].kind, &snap.apps, &snap.status)
        {
            let est_w = (label.chars().count() as f32 * 7.0 + 20.0).clamp(56.0, 210.0);
            let left = (tx - est_w / 2.0).clamp(4.0, (snap.layout.host_width - est_w - 4.0).max(4.0));
            let top = (ty - 24.0).max(2.0);
            root = root.child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(est_w))
                    .h(px(24.))
                    .px(px(9.))
                    .rounded(px(st.tooltip_radius))
                    .border_1()
                    .border_color(ink.border)
                    .bg(ink.tooltip_bg)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ink.text)
                            .child(label),
                    ),
            );
        }

        root.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn render_slot(
    slot_idx: usize,
    slot: &SlotRect,
    plate_y: f32,
    bounce_y: f32,
    st: LiquidPillStyle,
    apps: &[rf_win::dock::model::DockApp],
    icons: &std::collections::HashMap<String, Arc<RenderImage>>,
    bin_icon: Option<&Arc<RenderImage>>,
    status: &StatusInfo,
    ink: PillInk,
    cx: &mut Context<MergedDockView>,
) -> AnyElement {
    match &slot.kind {
        SlotKind::Start => {
            let icon_h = slot.width;
            let top = plate_y + (st.plate_height - icon_h) / 2.0 - slot.lift_y;
            div()
                .id("gs-md-start")
                .absolute()
                .left(px(slot.x))
                .top(px(top))
                .size(px(icon_h))
                .rounded(px(11.))
                .bg(ink.accent.opacity(0.18))
                .border_1()
                .border_color(ink.accent.opacity(0.35))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(render_start_emblem(ink.accent, (icon_h * 0.44).max(16.0)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                        cx.defer(super::on_start_click);
                    }),
                )
                .into_any_element()
        }
        SlotKind::App {
            index,
            running,
            focused,
        } => {
            let idx = *index;
            let icon_h = slot.width;
            let top = plate_y + (st.plate_height - icon_h) / 2.0 - 2.0 - slot.lift_y - bounce_y;
            let app = apps.get(idx);
            let img = app.and_then(|a| icons.get(&a.key)).cloned();
            let letter = app
                .and_then(|a| a.name.chars().next())
                .unwrap_or('A')
                .to_uppercase()
                .to_string();

            let visual = match img {
                Some(pic) => gpui_kit::img(pic)
                    .size(px(icon_h))
                    .rounded(px(10.))
                    .into_any_element(),
                None => div()
                    .size(px(icon_h))
                    .rounded(px(10.))
                    .bg(ink.surface)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(letter)
                    .into_any_element(),
            };

            let ind_w = if *focused {
                st.indicator_active_w
            } else {
                st.indicator_idle_w
            };
            let ind_y = plate_y + st.plate_height - 6.0;
            let ind_left_in_col = ((slot.width - ind_w) / 2.0).max(0.0);

            let id: SharedString = format!("gs-md-app-{slot_idx}").into();
            // Confine each slot strictly to its own horizontal column so earlier icons stay clickable.
            let mut col = div()
                .absolute()
                .left(px(slot.x))
                .top(px(0.))
                .w(px(slot.width))
                .h_full();
            col = col.child(
                div()
                    .id(id)
                    .absolute()
                    .left(px(0.))
                    .top(px(top))
                    .size(px(icon_h))
                    .cursor_pointer()
                    .child(visual)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.defer(move |cx| super::on_app_click(idx, cx));
                        }),
                    ),
            );
            if *running {
                col = col.child(
                    div()
                        .absolute()
                        .left(px(ind_left_in_col))
                        .top(px(ind_y))
                        .w(px(ind_w))
                        .h(px(st.indicator_h))
                        .rounded_full()
                        .bg(if *focused { ink.accent } else { ink.quiet }),
                );
            }
            col.into_any_element()
        }
        SlotKind::Divider => div()
            .absolute()
            .left(px(slot.x + slot.width / 2.0))
            .top(px(plate_y + 14.0))
            .w(px(1.))
            .h(px(st.plate_height - 28.0))
            .bg(ink.divider)
            .into_any_element(),
        SlotKind::TrayOverflow => div()
            .id("gs-md-tray")
            .absolute()
            .left(px(slot.x))
            .top(px(plate_y + (st.plate_height - 30.0) / 2.0))
            .w(px(slot.width))
            .h(px(30.))
            .rounded(px(8.))
            .hover(move |s| s.bg(ink.surface))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .child(Icon::new(L::ChevronUp).size(px(14.)).text_color(ink.quiet))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                    cx.defer(super::on_tray_overflow_click);
                }),
            )
            .into_any_element(),
        SlotKind::StatusCluster => {
            let net_icon = if status.ethernet {
                L::Globe
            } else if status.wifi_on {
                L::Wifi
            } else {
                L::WifiOff
            };
            let vol_icon = if status.muted || status.volume <= 0.01 {
                L::VolumeX
            } else {
                L::Volume2
            };
            let bat_icon = if status.charging {
                L::BatteryCharging
            } else {
                L::Battery
            };

            div()
                .id("gs-md-status")
                .absolute()
                .left(px(slot.x))
                .top(px(plate_y + (st.plate_height - 34.0) / 2.0))
                .w(px(slot.width))
                .h(px(34.))
                .px(px(6.))
                .rounded(px(10.))
                .hover(move |s| s.bg(ink.surface))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    h_flex()
                        .gap(px(7.))
                        .items_center()
                        .child(Icon::new(net_icon).size(px(14.)).text_color(ink.text))
                        .child(Icon::new(vol_icon).size(px(14.)).text_color(ink.text))
                        .children(status.battery_pct.map(|_| {
                            Icon::new(bat_icon).size(px(14.)).text_color(if status.charging {
                                ink.accent
                            } else {
                                ink.text
                            })
                        })),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                        cx.defer(super::on_status_click);
                    }),
                )
                .on_scroll(cx.listener(|_, ev: &ScrollEvent, _, cx| {
                    let dy = match ev.delta {
                        ScrollDelta::Lines(pt) => pt.y,
                        ScrollDelta::Pixels(pt) => {
                            let y: f32 = pt.y.into();
                            y
                        }
                    };
                    cx.defer(move |cx| super::on_volume_scroll(dy, cx));
                }))
                .into_any_element()
        }
        SlotKind::Clock => div()
            .id("gs-md-clock")
            .absolute()
            .left(px(slot.x))
            .top(px(plate_y + (st.plate_height - 36.0) / 2.0))
            .w(px(slot.width))
            .h(px(36.))
            .rounded(px(10.))
            .hover(move |s| s.bg(ink.surface))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .items_center()
                    .justify_center()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(ink.text)
                            .child(status.clock_time.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(ink.quiet)
                            .child(status.clock_date.clone()),
                    ),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| {
                    cx.stop_propagation();
                    cx.defer(super::on_clock_click);
                }),
            )
            .into_any_element(),
        SlotKind::RecycleBin => {
            let icon_h = slot.width;
            let top = plate_y + (st.plate_height - icon_h) / 2.0 - slot.lift_y;
            let visual = match bin_icon {
                Some(pic) => gpui_kit::img(pic.clone())
                    .size(px(icon_h))
                    .rounded(px(10.))
                    .into_any_element(),
                None => div()
                    .size(px(icon_h))
                    .rounded(px(10.))
                    .bg(ink.surface)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::new(L::Trash).size(px(18.)).text_color(ink.text))
                    .into_any_element(),
            };
            div()
                .id("gs-md-bin")
                .absolute()
                .left(px(slot.x))
                .top(px(top))
                .size(px(icon_h))
                .cursor_pointer()
                .child(visual)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|_, _, _, cx| {
                        cx.stop_propagation();
                        cx.defer(super::on_recycle_bin_click);
                    }),
                )
                .into_any_element()
        }
    }
}

/// Original 4-tile rounded geometric Start mark (no Apple/Microsoft copyrighted asset).
fn render_start_emblem(color: Hsla, size_px: f32) -> AnyElement {
    let tile = ((size_px - 3.0) / 2.0).max(5.0);
    let sq = |alpha: f32| div().size(px(tile)).rounded(px(2.5)).bg(color.opacity(alpha));
    v_flex()
        .gap(px(2.5))
        .child(h_flex().gap(px(2.5)).child(sq(1.0)).child(sq(0.78)))
        .child(h_flex().gap(px(2.5)).child(sq(0.78)).child(sq(0.58)))
        .into_any_element()
}

fn tooltip_label(
    kind: &SlotKind,
    apps: &[rf_win::dock::model::DockApp],
    status: &StatusInfo,
) -> Option<String> {
    match kind {
        SlotKind::Start => Some("Start".to_string()),
        SlotKind::App { index, .. } => apps.get(*index).map(|a| a.name.clone()),
        SlotKind::Divider => None,
        SlotKind::TrayOverflow => Some("System Tray".to_string()),
        SlotKind::StatusCluster => {
            let vol = (status.volume.clamp(0.0, 1.0) * 100.0).round() as i32;
            match status.battery_pct {
                Some(b) => Some(format!("Vol {vol}% · Bat {b}%")),
                None => Some(format!("Volume {vol}%")),
            }
        }
        SlotKind::Clock => Some(format!("{} · {}", status.clock_time, status.clock_date)),
        SlotKind::RecycleBin => Some("Recycle Bin".to_string()),
    }
}
