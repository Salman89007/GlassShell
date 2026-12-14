//! Pure single-capsule layout engine for GlassShell's merged dock (`gs-dock`).
//!
//! Layout order inside ONE floating Liquid Pill capsule:
//! `[Start] [Pinned & Running Apps...] | [Tray Overflow · Wi-Fi · Volume · Battery] [Clock] [Recycle Bin]`
//!
//! Pure arithmetic (no Win32 or GPUI): given the slot list, optional pointer X,
//! magnification presence, and monitor logical width, computes exact rects for every
//! slot, the glass plate, and the floating tooltip anchor.

use crate::style::{LiquidPillStyle, magnify_scale_and_lift};

/// Logical category of each item in the merged dock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotKind {
    Start,
    App {
        index: usize,
        running: bool,
        focused: bool,
    },
    Divider,
    TrayOverflow,
    StatusCluster,
    Clock,
    RecycleBin,
}

impl SlotKind {
    /// Base resting width (logical px) for this slot kind.
    pub fn rest_width(&self, style: LiquidPillStyle) -> f32 {
        match self {
            SlotKind::Start | SlotKind::App { .. } | SlotKind::RecycleBin => style.icon_base,
            SlotKind::Divider => 9.0,
            SlotKind::TrayOverflow => 28.0,
            SlotKind::StatusCluster => 82.0,
            SlotKind::Clock => 68.0,
        }
    }

    /// Whether hovering this slot participates in icon magnification + lift.
    pub fn magnifies(&self) -> bool {
        matches!(
            self,
            SlotKind::Start | SlotKind::App { .. } | SlotKind::RecycleBin
        )
    }
}

/// Computed position & visual scale of one slot in host-window logical coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct SlotRect {
    pub kind: SlotKind,
    /// Left edge inside the host window (logical px).
    pub x: f32,
    /// Current rendered width (magnified for icon slots).
    pub width: f32,
    /// Visual scale factor (`1.0` at rest, up to `1.48` under pointer).
    pub scale: f32,
    /// Upward lift above baseline (logical px).
    pub lift_y: f32,
}

/// Complete computed geometry for one frame of the merged dock.
#[derive(Clone, Debug, PartialEq)]
pub struct DockLayout {
    /// Host window width (logical px, fits max magnified width + margin).
    pub host_width: f32,
    /// Host window height (logical px = `hover_headroom + plate_height`).
    pub host_height: f32,
    /// Glass capsule plate `[x, y, w, h]` inside the host window (logical px).
    pub plate: [f32; 4],
    /// Computed slots left-to-right.
    pub slots: Vec<SlotRect>,
    /// Index of the slot currently under `pointer_x`, if any.
    pub hovered: Option<usize>,
    /// Floating tooltip anchor `(center_x, bottom_y)` in host-window logical px.
    pub tooltip_anchor: Option<(f32, f32)>,
}

/// Computes the merged dock layout for `slots` on a monitor of `monitor_width` logical px.
/// `pointer_x` is relative to the host window's left edge (or `None` when pointer is outside).
pub fn compute_layout(
    slots: &[SlotKind],
    pointer_x: Option<f32>,
    presence: f32,
    monitor_width: f32,
    style: LiquidPillStyle,
) -> DockLayout {
    let max_plate_w = (monitor_width - 32.0).max(240.0);
    let slot_stride = style.icon_base + style.icon_gap;

    // 1. Compute resting centers first so magnification is a smooth function of pointer X.
    let mut rest_widths: Vec<f32> = slots.iter().map(|s| s.rest_width(style)).collect();
    let rest_inner_w: f32 =
        rest_widths.iter().sum::<f32>() + style.icon_gap * slots.len().saturating_sub(1) as f32;
    let rest_plate_w = rest_inner_w + style.plate_pad_x * 2.0;

    // If too many apps are open for the monitor, shrink icon slots proportionally.
    let squeeze = if rest_plate_w > max_plate_w && rest_inner_w > 0.0 {
        ((max_plate_w - style.plate_pad_x * 2.0) / rest_inner_w).clamp(0.55, 1.0)
    } else {
        1.0
    };
    if squeeze < 1.0 {
        for (w, kind) in rest_widths.iter_mut().zip(slots.iter()) {
            if kind.magnifies() {
                *w *= squeeze;
            }
        }
    }

    // Reserve fixed symmetrical host width so the OS window does not jump horizontally while magnifying.
    let grow_slack = (style.icon_base * (style.magnify_peak - 1.0) * 3.2).ceil();
    let host_width = (rest_plate_w + grow_slack).min(monitor_width.max(260.0));
    let host_height = style.host_height();

    // Resting start X centered inside host_width.
    let rest_plate_w_squeezed: f32 = rest_widths.iter().sum::<f32>()
        + style.icon_gap * slots.len().saturating_sub(1) as f32
        + style.plate_pad_x * 2.0;
    let rest_start_x = (host_width - rest_plate_w_squeezed) / 2.0 + style.plate_pad_x;

    let mut rest_centers = Vec::with_capacity(slots.len());
    let mut cursor = rest_start_x;
    for &rw in &rest_widths {
        rest_centers.push(cursor + rw / 2.0);
        cursor += rw + style.icon_gap;
    }

    // 2. Apply parabolic magnification & upward lift around pointer_x.
    let mut widths = Vec::with_capacity(slots.len());
    let mut scales = Vec::with_capacity(slots.len());
    let mut lifts = Vec::with_capacity(slots.len());

    let effective_presence = if pointer_x.is_some() {
        presence.clamp(0.0, 1.0)
    } else {
        0.0
    };

    for ((kind, &rw), &rc) in slots.iter().zip(&rest_widths).zip(&rest_centers) {
        if kind.magnifies() && effective_presence > 0.0 {
            let px = pointer_x.unwrap_or(rc);
            let dist_slots = (px - rc) / (slot_stride * squeeze).max(1.0);
            let (scale, lift) = magnify_scale_and_lift(dist_slots, effective_presence, style);
            widths.push(rw * scale);
            scales.push(scale);
            lifts.push(lift);
        } else {
            widths.push(rw);
            scales.push(1.0);
            lifts.push(0.0);
        }
    }

    // 3. Lay out slots centered inside host_width and size the glass plate around them.
    let total_inner: f32 =
        widths.iter().sum::<f32>() + style.icon_gap * slots.len().saturating_sub(1) as f32;
    let plate_w = (total_inner + style.plate_pad_x * 2.0).min(host_width);
    let plate_x = ((host_width - plate_w) / 2.0).max(0.0);
    let plate_y = style.hover_headroom;

    let mut out = Vec::with_capacity(slots.len());
    let mut x = plate_x + style.plate_pad_x;
    let mut hovered = None;
    for i in 0..slots.len() {
        let w = widths[i];
        if let Some(px) = pointer_x
            && px >= x - style.icon_gap * 0.5
            && px <= x + w + style.icon_gap * 0.5
        {
            hovered = Some(i);
        }
        out.push(SlotRect {
            kind: slots[i].clone(),
            x,
            width: w,
            scale: scales[i],
            lift_y: lifts[i],
        });
        x += w + style.icon_gap;
    }

    // Floating tooltip anchor centered above hovered slot.
    let tooltip_anchor = hovered.and_then(|idx| {
        let s = &out[idx];
        if matches!(s.kind, SlotKind::Divider) {
            return None;
        }
        let icon_top = plate_y + (style.plate_height - s.width).min(10.0) - s.lift_y;
        Some((s.x + s.width / 2.0, (icon_top - style.tooltip_gap).max(2.0)))
    });

    DockLayout {
        host_width,
        host_height,
        plate: [plate_x, plate_y, plate_w, style.plate_height],
        slots: out,
        hovered,
        tooltip_anchor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_slots() -> Vec<SlotKind> {
        vec![
            SlotKind::Start,
            SlotKind::App {
                index: 0,
                running: true,
                focused: true,
            },
            SlotKind::App {
                index: 1,
                running: true,
                focused: false,
            },
            SlotKind::App {
                index: 2,
                running: false,
                focused: false,
            },
            SlotKind::Divider,
            SlotKind::TrayOverflow,
            SlotKind::StatusCluster,
            SlotKind::Clock,
            SlotKind::RecycleBin,
        ]
    }

    #[test]
    fn rest_layout_is_centered_and_all_slots_stay_inside_plate() {
        let st = LiquidPillStyle::DEFAULT;
        let lay = compute_layout(&sample_slots(), None, 0.0, 1920.0, st);
        assert_eq!(lay.hovered, None);
        assert_eq!(lay.tooltip_anchor, None);

        let plate_left = lay.plate[0];
        let plate_right = lay.plate[0] + lay.plate[2];
        assert!(((plate_left + plate_right) / 2.0 - lay.host_width / 2.0).abs() < 0.05);
        for s in &lay.slots {
            assert_eq!(s.scale, 1.0);
            assert_eq!(s.lift_y, 0.0);
            assert!(s.x >= plate_left && s.x + s.width <= plate_right + 0.5);
        }
    }

    #[test]
    fn hovering_an_app_widens_plate_magnifies_icons_and_places_tooltip() {
        let st = LiquidPillStyle::DEFAULT;
        let slots = sample_slots();
        let rest = compute_layout(&slots, None, 0.0, 1920.0, st);
        let app1_center = rest.slots[2].x + rest.slots[2].width / 2.0;

        let mag = compute_layout(&slots, Some(app1_center), 1.0, 1920.0, st);
        assert!(mag.plate[2] > rest.plate[2], "plate widens smoothly under magnification");
        assert!(mag.slots[2].scale > 1.4, "hovered app peaks near 1.48x");
        assert!(mag.slots[2].lift_y > 5.0, "hovered app lifts upward");
        assert_eq!(mag.slots[6].scale, 1.0, "status cluster does not magnify");
        assert_eq!(mag.hovered, Some(2));
        assert!(mag.tooltip_anchor.is_some());
    }
}
