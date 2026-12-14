//! "Liquid Pill" visual identity & motion curves for GlassShell's merged dock.
//!
//! Deliberately distinct from rustyfiles' 3-island dock:
//! - One seamless floating glass capsule (`22 px` radius, floating `10 px` above screen bottom)
//! - Matches our approved Dynamic Island's HyperGlass material (`42%` tint + `1 px` top specular rim)
//! - Parabolic magnification arc (`1.48x` peak + `6 px` upward lift over 2 neighbor slots each side)
//! - Pill-bar running indicators (`10 x 3 px` active accent bar, `4 x 3 px` muted background bar)
//! - Floating mini-glass tooltip (`10 px` radius) and `12 px` damped spring launch bounce

use gs_anim::{Animator, MotionPolicy, MotionPreset};

/// Visual geometry tokens for the "Liquid Pill" merged dock (logical px).
#[derive(Clone, Copy, Debug)]
pub struct LiquidPillStyle {
    pub plate_radius: f32,
    pub plate_height: f32,
    pub float_bottom: f32,
    pub plate_pad_x: f32,
    /// Extra transparent headroom above the plate inside the host window so magnified
    /// icons, launch bounce, and floating tooltips never clip.
    pub hover_headroom: f32,
    pub icon_base: f32,
    pub icon_gap: f32,
    pub magnify_peak: f32,
    pub magnify_lift_px: f32,
    pub magnify_reach_slots: f32,
    pub bounce_height_px: f32,
    pub indicator_active_w: f32,
    pub indicator_idle_w: f32,
    pub indicator_h: f32,
    pub tooltip_radius: f32,
    pub tooltip_gap: f32,
    /// Matches Dynamic Island's HyperGlass tint opacity so both read as one system.
    pub glass_tint_alpha: f32,
    pub top_specular_alpha_dark: f32,
    pub top_specular_alpha_light: f32,
}

impl LiquidPillStyle {
    pub const DEFAULT: Self = Self {
        plate_radius: 22.0,
        plate_height: 60.0,
        float_bottom: 10.0,
        plate_pad_x: 12.0,
        hover_headroom: 44.0,
        icon_base: 40.0,
        icon_gap: 8.0,
        magnify_peak: 1.48,
        magnify_lift_px: 6.0,
        magnify_reach_slots: 2.0,
        bounce_height_px: 12.0,
        indicator_active_w: 10.0,
        indicator_idle_w: 4.0,
        indicator_h: 3.0,
        tooltip_radius: 10.0,
        tooltip_gap: 8.0,
        glass_tint_alpha: 0.42,
        top_specular_alpha_dark: 0.18,
        top_specular_alpha_light: 0.35,
    };

    /// Total logical height of the transparent host window (headroom + plate).
    pub const fn host_height(self) -> f32 {
        self.hover_headroom + self.plate_height
    }
}

/// Parabolic magnification & upward-lift curve (distinct from rustyfiles' raised cosine).
///
/// - `dist_slots`: horizontal distance from the pointer to the slot's rest center, in slots.
/// - `presence`: `0.0..=1.0` hover spring presence (from `gs_anim::Animator`).
/// Returns `(scale, lift_px)` where `scale` is in `1.0..=style.magnify_peak` and
/// `lift_px` is in `0.0..=style.magnify_lift_px`.
pub fn magnify_scale_and_lift(
    dist_slots: f32,
    presence: f32,
    style: LiquidPillStyle,
) -> (f32, f32) {
    let p = presence.clamp(0.0, 1.0);
    if p <= 0.0 || !dist_slots.is_finite() {
        return (1.0, 0.0);
    }
    let reach = style.magnify_reach_slots.max(0.1);
    let u = (dist_slots.abs() / reach).min(1.0);
    // Smooth quartic-parabolic falloff: `(1 - u^2)^2` — zero slope at u=0 and u=1,
    // crisper central focus than a cosine bell.
    let weight = (1.0 - u * u).powi(2) * p;
    let scale = 1.0 + (style.magnify_peak - 1.0) * weight;
    let lift = style.magnify_lift_px * weight;
    (scale, lift)
}

/// Damped spring launch hop for a clicked dock icon (`12 px` up, then settles back to 0).
#[derive(Clone, Copy, Debug)]
pub struct LaunchBounce {
    anim: Animator,
    rising_until_ms: f64,
    peak_px: f32,
    policy: MotionPolicy,
}

impl LaunchBounce {
    pub fn idle() -> Self {
        Self {
            anim: Animator::with_eps(0.0, MotionPreset::Snappy, 0.15),
            rising_until_ms: 0.0,
            peak_px: LiquidPillStyle::DEFAULT.bounce_height_px,
            policy: MotionPolicy::FULL,
        }
    }

    /// Triggers a single crisp spring hop at `now_ms`. No-op if `policy.reduced` is true.
    pub fn trigger(&mut self, now_ms: f64, policy: MotionPolicy) {
        self.policy = policy;
        if policy.reduced {
            self.anim.snap(0.0, now_ms);
            self.rising_until_ms = 0.0;
            return;
        }
        let rise_ms = (110.0 / f64::from(policy.speed.clamp(0.5, 2.0))).max(40.0);
        self.rising_until_ms = now_ms + rise_ms;
        self.anim.set_target(self.peak_px, now_ms, policy);
    }

    /// Returns current upward bounce offset in logical px (`>= 0.0`) and updates
    /// the return leg once the crest is passed.
    pub fn sample(&mut self, now_ms: f64) -> f32 {
        if self.rising_until_ms > 0.0 && now_ms >= self.rising_until_ms {
            self.rising_until_ms = 0.0;
            self.anim.set_target(0.0, now_ms, self.policy);
        }
        self.anim.value_at(now_ms).max(0.0)
    }

    pub fn at_rest(&self, now_ms: f64) -> bool {
        self.rising_until_ms == 0.0 && self.anim.at_rest(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parabolic_magnification_peaks_under_pointer_and_vanishes_at_reach() {
        let st = LiquidPillStyle::DEFAULT;
        let (s0, l0) = magnify_scale_and_lift(0.0, 1.0, st);
        assert!((s0 - st.magnify_peak).abs() < 1e-5);
        assert!((l0 - st.magnify_lift_px).abs() < 1e-5);

        let (s1, l1) = magnify_scale_and_lift(1.0, 1.0, st);
        assert!(s1 > 1.0 && s1 < s0);
        assert!(l1 > 0.0 && l1 < l0);

        let (s_far, l_far) = magnify_scale_and_lift(st.magnify_reach_slots, 1.0, st);
        assert_eq!((s_far, l_far), (1.0, 0.0));
    }

    #[test]
    fn launch_bounce_hops_and_settles_to_zero_and_respects_reduced_motion() {
        let mut b = LaunchBounce::idle();
        b.trigger(100.0, MotionPolicy::FULL);
        assert!(!b.at_rest(120.0));
        let mid = b.sample(180.0);
        assert!(mid > 3.0, "should rise during hop: {mid}");

        // After crest + settle window, returns cleanly to rest at 0.
        let _ = b.sample(220.0);
        assert_eq!(b.sample(2000.0), 0.0);
        assert!(b.at_rest(2000.0));

        // Reduced motion never bounces.
        b.trigger(3000.0, MotionPolicy::REDUCED);
        assert!(b.at_rest(3000.0));
        assert_eq!(b.sample(3050.0), 0.0);
    }
}
