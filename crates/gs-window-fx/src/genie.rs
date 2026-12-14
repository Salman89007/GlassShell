//! Pure math for the macOS Genie (Magic-Lamp) mesh warp and scale+fade fallback.
//!
//! How the Genie warp works (two overlapping phases over progress `t` in `0.0..=1.0`):
//! 1. **Pinch (`0.0..=0.55`):** The left and right edges curve smoothly into S-shaped
//!    cubic Bezier funnels connecting the window's top corners to the dock icon's
//!    left/right edges.
//! 2. **Slide (`0.22..=1.0`):** Every horizontal row slides downward along those two
//!    side curves until the entire window is sucked cleanly into `dst` (the dock icon).
//!
//! Reverse restore simply evaluates the same function at `1.0 - t`.

/// Screen-space rectangle in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FxRect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl FxRect {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(self) -> f32 {
        (self.right - self.left).max(1.0)
    }

    pub fn height(self) -> f32 {
        (self.bottom - self.top).max(1.0)
    }
}

/// One vertex of the warped window mesh (NDC or pixel coordinates + texture UVs + alpha).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GenieVertex {
    pub x: f32,
    pub y: f32,
    pub u: f32,
    pub v: f32,
    pub alpha: f32,
}

/// Smoothstep `3u^2 - 2u^3` clamped to `0..=1`.
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if (edge1 - edge0).abs() < 1e-6 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let u = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

/// Evaluates an S-curve connecting `start` (at `s=0`) to `end` (at `s=1`) with zero
/// horizontal slope at both ends — produces the classic macOS magic-lamp neck.
fn lamp_curve(start: f32, end: f32, s: f32) -> f32 {
    let u = s.clamp(0.0, 1.0);
    // Cubic Hermite with zero tangents (cos-like smooth pinch).
    let ease = 0.5 - 0.5 * (std::f32::consts::PI * u).cos();
    start + (end - start) * ease
}

/// Builds a triangle-list mesh (`6 * rows * cols` vertices) for the Genie warp at
/// progress `t` (`0.0` = full `src` window, `1.0` = tucked inside `dst` dock icon).
/// Coordinates are returned in screen physical pixels.
pub fn build_genie_mesh(
    src: FxRect,
    dst: FxRect,
    t: f32,
    rows: usize,
    cols: usize,
) -> Vec<GenieVertex> {
    let rows = rows.max(2);
    let cols = cols.max(1);
    let t = t.clamp(0.0, 1.0);

    // Phase 1: funnel edges bend toward dock icon (`0.0 -> 0.55`).
    let bend = smoothstep(0.0, 0.55, t);
    // Phase 2: window slides vertically along the funnel (`0.18 -> 1.0`).
    let slide = smoothstep(0.18, 1.0, t);
    // Subtle fade only in the very final 10% as it tucks behind the dock icon.
    let alpha = 1.0 - smoothstep(0.88, 1.0, t);

    // Total vertical travel from top of source window to bottom of dock icon.
    let top_y = src.top + (dst.top - src.top) * slide;
    let bot_y = src.bottom + (dst.bottom - src.bottom) * smoothstep(0.0, 0.72, t);

    // Precompute grid points `(rows + 1) x (cols + 1)`.
    let mut grid = Vec::with_capacity((rows + 1) * (cols + 1));
    let funnel_top = src.top;
    let funnel_bot = dst.bottom.max(src.bottom);
    let funnel_span = (funnel_bot - funnel_top).max(1.0);

    for r in 0..=rows {
        let v = r as f32 / rows as f32;
        let y = top_y + (bot_y - top_y) * v;

        // Normalized position of this row along the vertical funnel (`0` at src.top, `1` at dst.bottom).
        let s = ((y - funnel_top) / funnel_span).clamp(0.0, 1.0);

        let curve_left = lamp_curve(src.left, dst.left, s);
        let curve_right = lamp_curve(src.right, dst.right, s);

        let left_x = src.left + (curve_left - src.left) * bend;
        let right_x = src.right + (curve_right - src.right) * bend;

        // At `t == 1.0`, snap cleanly to `dst` bounds so there is zero residual sliver.
        let final_blend = smoothstep(0.92, 1.0, t);
        let lx = left_x + (dst.left - left_x) * final_blend;
        let rx = right_x + (dst.right - right_x) * final_blend;

        for c in 0..=cols {
            let u = c as f32 / cols as f32;
            let x = lx + (rx - lx) * u;
            grid.push(GenieVertex { x, y, u, v, alpha });
        }
    }

    // Emit triangle list (2 triangles = 6 vertices per cell).
    let stride = cols + 1;
    let mut verts = Vec::with_capacity(rows * cols * 6);
    for r in 0..rows {
        for c in 0..cols {
            let tl = grid[r * stride + c];
            let tr = grid[r * stride + c + 1];
            let bl = grid[(r + 1) * stride + c];
            let br = grid[(r + 1) * stride + c + 1];
            verts.extend_from_slice(&[tl, tr, bl, tr, br, bl]);
        }
    }
    verts
}

/// Builds a 2-triangle quad for a plain macOS-style scale+fade effect
/// (used for close animation in Task 4, and as the fallback when Genie capture/mesh is off).
/// `scale` e.g. `1.0 -> 0.92`, `alpha` e.g. `1.0 -> 0.0`.
pub fn build_scale_fade_quad(src: FxRect, scale: f32, alpha: f32) -> [GenieVertex; 6] {
    let cx = (src.left + src.right) * 0.5;
    let cy = (src.top + src.bottom) * 0.5;
    let hw = src.width() * 0.5 * scale.max(0.01);
    let hh = src.height() * 0.5 * scale.max(0.01);
    let a = alpha.clamp(0.0, 1.0);

    let tl = GenieVertex { x: cx - hw, y: cy - hh, u: 0.0, v: 0.0, alpha: a };
    let tr = GenieVertex { x: cx + hw, y: cy - hh, u: 1.0, v: 0.0, alpha: a };
    let bl = GenieVertex { x: cx - hw, y: cy + hh, u: 0.0, v: 1.0, alpha: a };
    let br = GenieVertex { x: cx + hw, y: cy + hh, u: 1.0, v: 1.0, alpha: a };
    [tl, tr, bl, tr, br, bl]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn genie_mesh_matches_source_at_t0_pinches_midway_and_lands_in_dst_at_t1() {
        let src = FxRect::new(200.0, 100.0, 1000.0, 700.0);
        let dst = FxRect::new(920.0, 1020.0, 968.0, 1068.0);

        let v0 = build_genie_mesh(src, dst, 0.0, 16, 4);
        assert_eq!(v0.len(), 16 * 4 * 6);
        let min_x0 = v0.iter().map(|v| v.x).fold(f32::INFINITY, f32::min);
        let max_x0 = v0.iter().map(|v| v.x).fold(f32::NEG_INFINITY, f32::max);
        let min_y0 = v0.iter().map(|v| v.y).fold(f32::INFINITY, f32::min);
        let max_y0 = v0.iter().map(|v| v.y).fold(f32::NEG_INFINITY, f32::max);
        assert!((min_x0 - src.left).abs() < 0.01);
        assert!((max_x0 - src.right).abs() < 0.01);
        assert!((min_y0 - src.top).abs() < 0.01);
        assert!((max_y0 - src.bottom).abs() < 0.01);

        // Midway (t = 0.5): bottom row must be narrower than top row (magic-lamp funnel).
        let v_mid = build_genie_mesh(src, dst, 0.5, 16, 4);
        let top_row_w = v_mid
            .iter()
            .filter(|v| v.v < 0.01)
            .map(|v| v.x)
            .fold(f32::NEG_INFINITY, f32::max)
            - v_mid
                .iter()
                .filter(|v| v.v < 0.01)
                .map(|v| v.x)
                .fold(f32::INFINITY, f32::min);
        let bot_row_w = v_mid
            .iter()
            .filter(|v| v.v > 0.99)
            .map(|v| v.x)
            .fold(f32::NEG_INFINITY, f32::max)
            - v_mid
                .iter()
                .filter(|v| v.v > 0.99)
                .map(|v| v.x)
                .fold(f32::INFINITY, f32::min);
        assert!(
            bot_row_w < top_row_w * 0.5,
            "expected pinched bottom: top={top_row_w} bot={bot_row_w}"
        );

        // At t = 1.0: entire mesh sits cleanly inside dst bounds.
        let v1 = build_genie_mesh(src, dst, 1.0, 16, 4);
        for v in &v1 {
            assert!(v.x >= dst.left - 0.1 && v.x <= dst.right + 0.1);
            assert!(v.y >= dst.top - 0.1 && v.y <= dst.bottom + 0.1);
        }
    }

    #[test]
    fn scale_fade_quad_shrinks_around_center() {
        let src = FxRect::new(100.0, 100.0, 500.0, 300.0);
        let q = build_scale_fade_quad(src, 0.9, 0.5);
        assert!((q[0].x - 120.0).abs() < 0.01);
        assert!((q[1].x - 480.0).abs() < 0.01);
        assert_eq!(q[0].alpha, 0.5);
    }
}
