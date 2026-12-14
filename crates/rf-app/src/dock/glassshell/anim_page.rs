//! Settings -> Animations page for GlassShell (Phase 2, Task 2).
//!
//! Controls stored in `glassshell.json` and applied live without restart:
//! - Master on/off toggle
//! - Separate toggles: dock magnification, launch bounce, Island morph, minimize genie, close animation
//! - Speed slider (0.5x to 2.0x)
//! - Respects Windows "Animation effects" (`SPI_GETCLIENTAREAANIMATION`): shows a clear
//!   banner and forces all animations off when Windows reduced motion is active.

use gpui_kit::assets::IconName as L;
use gpui_kit::component::{Icon, h_flex, v_flex};
use gpui_kit::*;
use gs_anim::{MAX_SPEED, MIN_SPEED, clamp_speed};

use super::{AnimationConfig, config_path, load_config_from, mutate_config_live};
use crate::settings_view::{card, section, switch};
use crate::theme::Palette;

const SPEED_STEP: f32 = 0.25;
const SPEED_PRESETS: [(&str, f32); 3] = [("Slow", 0.5), ("Classic", 1.0), ("Fast", 2.0)];

/// Builds all Settings cards for the "Animations" page.
pub(crate) fn page(p: &Palette, _cx: &mut App) -> Vec<AnyElement> {
    let cfg = load_config_from(&config_path());
    let anim = cfg.animations;
    let windows_anim_on = rf_win::sysparams::client_area_animation();
    let master_effective = windows_anim_on && anim.enabled;

    let mut rows: Vec<AnyElement> = Vec::new();

    if !windows_anim_on {
        rows.push(reduced_motion_banner(p));
    }

    rows.push(section(p, "Motion"));

    // Master on/off toggle.
    let enabled_now = anim.enabled;
    rows.push(card(
        p,
        L::WandSparkles,
        "Enable animations",
        Some("Master switch for all GlassShell spring motion. Overridden when Windows 'Animation effects' is off."),
        switch("gs-anim-master", p, enabled_now, move |_, cx| {
            mutate_config_live(cx, |c| c.animations.enabled = !enabled_now);
        }),
    ));

    // Speed slider (0.5x to 2.0x).
    rows.push(speed_card(p, &anim, master_effective));

    rows.push(section(p, "Effects"));

    let mag = anim.dock_magnification;
    rows.push(card(
        p,
        L::PanelBottom,
        "Dock magnification",
        Some("Smooth spring icon scaling when hovering over the dock."),
        switch("gs-anim-mag", p, mag && master_effective, move |_, cx| {
            mutate_config_live(cx, |c| c.animations.dock_magnification = !mag);
        }),
    ));

    let bounce = anim.launch_bounce;
    rows.push(card(
        p,
        L::ArrowUp,
        "Launch bounce",
        Some("Spring hop on a dock icon when launching an app."),
        switch("gs-anim-bounce", p, bounce && master_effective, move |_, cx| {
            mutate_config_live(cx, |c| c.animations.launch_bounce = !bounce);
        }),
    ));

    let island = anim.island_morph;
    rows.push(card(
        p,
        L::Sparkles,
        "Dynamic Island morph",
        Some("Spring pill expansion and collapse for top-center Dynamic Island alerts."),
        switch("gs-anim-island", p, island && master_effective, move |_, cx| {
            mutate_config_live(cx, |c| c.animations.island_morph = !island);
        }),
    ));

    let genie = anim.minimize_genie;
    rows.push(card(
        p,
        L::Minimize2,
        "Minimize genie effect",
        Some("Magic-lamp warp when minimizing windows into the dock (falls back to scale+fade if capture is unavailable)."),
        switch("gs-anim-genie", p, genie && master_effective, move |_, cx| {
            mutate_config_live(cx, |c| c.animations.minimize_genie = !genie);
        }),
    ));

    let close = anim.close_animation;
    rows.push(card(
        p,
        L::X,
        "Close animation",
        Some("macOS-style subtle scale-down and fade-out when closing windows."),
        switch("gs-anim-close", p, close && master_effective, move |_, cx| {
            mutate_config_live(cx, |c| c.animations.close_animation = !close);
        }),
    ));

    rows
}

fn reduced_motion_banner(p: &Palette) -> AnyElement {
    h_flex()
        .w_full()
        .px(px(14.))
        .py(px(10.))
        .gap(px(10.))
        .items_center()
        .rounded(px(8.))
        .border_1()
        .border_color(p.accent.opacity(0.45))
        .bg(p.accent.opacity(0.12))
        .child(Icon::new(L::Info).size(px(16.)).text_color(p.accent))
        .child(
            div()
                .flex_1()
                .text_size(px(12.5))
                .text_color(p.text)
                .child("Windows 'Animation effects' is turned off (Settings -> Accessibility -> Visual effects). All animations are forced off until it is re-enabled."),
        )
        .into_any_element()
}

fn speed_card(p: &Palette, anim: &AnimationConfig, active: bool) -> AnyElement {
    let speed = anim.clamped_speed();
    let frac = ((speed - MIN_SPEED) / (MAX_SPEED - MIN_SPEED)).clamp(0.0, 1.0);
    let label = format!("{speed:.2}x");
    let card_bg = p.card_bg;
    let border = p.border;
    let accent = p.accent;
    let text = p.text;
    let muted = p.text_secondary;
    let track_bg = p.hover;

    let step_btn = |id: &'static str, glyph: &'static str, delta: f32| {
        let next = clamp_speed(((speed + delta) * 4.0).round() / 4.0);
        div()
            .id(id)
            .w(px(28.))
            .h(px(26.))
            .rounded(px(6.))
            .bg(track_bg)
            .hover(move |s| s.bg(accent.opacity(0.24)))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(text)
            .child(glyph)
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                mutate_config_live(cx, |c| c.animations.speed = next);
            })
    };

    let mut chips = h_flex().gap(px(8.)).items_center().flex_wrap();
    for (idx, (name, preset)) in SPEED_PRESETS.iter().copied().enumerate() {
        let selected = (speed - preset).abs() < 0.01;
        let chip_id: SharedString = format!("gs-anim-spd-{idx}").into();
        chips = chips.child(
            div()
                .id(chip_id)
                .px(px(12.))
                .py(px(5.))
                .rounded_full()
                .cursor_pointer()
                .text_size(px(12.))
                .font_weight(if selected {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::NORMAL
                })
                .bg(if selected { accent } else { track_bg })
                .text_color(if selected { gpui_kit::white() } else { text })
                .hover(move |s| {
                    s.bg(if selected {
                        accent
                    } else {
                        accent.opacity(0.22)
                    })
                })
                .child(format!("{name} ({preset}x)"))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    mutate_config_live(cx, |c| c.animations.speed = preset);
                }),
        );
    }

    v_flex()
        .w_full()
        .p(px(14.))
        .gap(px(10.))
        .rounded(px(8.))
        .border_1()
        .border_color(border)
        .bg(card_bg)
        .opacity(if active { 1.0 } else { 0.55 })
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(
                    h_flex()
                        .gap(px(10.))
                        .items_center()
                        .child(Icon::new(L::Gauge).size(px(16.)).text_color(text))
                        .child(
                            v_flex()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(text)
                                        .child("Animation speed"),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(muted)
                                        .child("Scale all spring durations from 0.5x (slower) to 2.0x (faster). Applies live."),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .items_center()
                        .child(step_btn("gs-anim-spd-minus", "−", -SPEED_STEP))
                        .child(
                            div()
                                .w(px(46.))
                                .text_center()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(accent)
                                .child(label),
                        )
                        .child(step_btn("gs-anim-spd-plus", "+", SPEED_STEP)),
                ),
        )
        // Visual slider track
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded_full()
                .bg(track_bg)
                .child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(accent)
                        .w(relative(frac)),
                ),
        )
        // Direct speed chips (0.5x .. 2.0x)
        .child(chips)
        .into_any_element()
}
