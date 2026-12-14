//! Framerate-independent spring `Animator` for single values and 2D rectangles.
//!
//! How it stays identical on 60 Hz, 120 Hz, and 240 Hz monitors:
//! Instead of integrating velocity step-by-step (which drifts with `dt`), we store
//! the segment's starting position `from`, starting velocity `vel`, target `to`,
//! and start timestamp `started_ms`, then evaluate the exact closed-form spring at
//! `now_ms - started_ms`.
//!
//! When `set_target()` is called mid-flight, we sample the exact `(value, velocity)`
//! at `now_ms` and start a new segment from there — zero position jump, continuous
//! velocity. Once `now_ms - started_ms >= settle_ms`, `at_rest()` returns `true`
//! so the UI stops scheduling redraws (0% idle CPU/GPU).

use crate::presets::{MotionPolicy, MotionPreset, SpringSpec};

/// Default settle threshold (in value units; e.g. 0.25 px for pixel coordinates,
/// or use `0.001` for normalized 0..1 opacity/scale).
pub const DEFAULT_REST_EPS: f32 = 0.001;

/// Upper cap on settle time so degenerate parameters can never spin forever.
const MAX_SETTLE_MS: f64 = 10_000.0;

/// Animates one `f32` value smoothly toward a target using a closed-form spring.
#[derive(Clone, Copy, Debug)]
pub struct Animator {
    preset: MotionPreset,
    eps: f32,
    spec: SpringSpec,
    from: f32,
    vel: f32,
    target: f32,
    started_ms: f64,
    settle_ms: f64,
}

impl Animator {
    /// Creates an animator resting at `initial` with `DEFAULT_REST_EPS`.
    pub fn new(initial: f32, preset: MotionPreset) -> Self {
        Self::with_eps(initial, preset, DEFAULT_REST_EPS)
    }

    /// Creates an animator resting at `initial` with a custom settle epsilon
    /// (for example `0.25` for logical pixels, `0.001` for 0..1 factors).
    pub fn with_eps(initial: f32, preset: MotionPreset, eps: f32) -> Self {
        Self {
            preset,
            eps: eps.abs().max(1e-6),
            spec: preset.spec(),
            from: initial,
            vel: 0.0,
            target: initial,
            started_ms: 0.0,
            settle_ms: 0.0,
        }
    }

    /// Immediately jumps to `value` with zero velocity (no animation).
    pub fn snap(&mut self, value: f32, now_ms: f64) {
        self.from = value;
        self.vel = 0.0;
        self.target = value;
        self.started_ms = now_ms;
        self.settle_ms = 0.0;
    }

    /// Changes the target at `now_ms`, preserving current position and velocity.
    /// If `policy.reduced` is `true`, snaps immediately to `new_target` (0 frames).
    pub fn set_target(&mut self, new_target: f32, now_ms: f64, policy: MotionPolicy) {
        let spec = policy.resolve(self.preset);
        if spec.is_instant() {
            self.spec = spec;
            self.snap(new_target, now_ms);
            return;
        }
        if (self.target - new_target).abs() <= 1e-6 && self.spec == spec {
            return;
        }
        let (x, v) = self.state_at(now_ms);
        self.spec = spec;
        self.from = x;
        self.vel = v;
        self.target = new_target;
        self.started_ms = now_ms;
        self.settle_ms = match spec.to_spring() {
            Some(s) => f64::from(s.settle_ms(x - new_target, v, self.eps)).min(MAX_SETTLE_MS),
            None => 0.0,
        };
    }

    /// Changes the preset used for subsequent motions (takes effect on next `set_target`).
    pub fn set_preset(&mut self, preset: MotionPreset) {
        self.preset = preset;
    }

    /// Current target value.
    pub fn target(&self) -> f32 {
        self.target
    }

    /// Returns `(value, velocity_per_ms)` at `now_ms`.
    pub fn state_at(&self, now_ms: f64) -> (f32, f32) {
        let elapsed = (now_ms - self.started_ms).max(0.0);
        if self.settle_ms <= 0.0 || elapsed >= self.settle_ms {
            return (self.target, 0.0);
        }
        let Some(spring) = self.spec.to_spring() else {
            return (self.target, 0.0);
        };
        let (err, vel) = spring.at(self.from - self.target, self.vel, elapsed as f32);
        (self.target + err, vel)
    }

    /// Current animated value at `now_ms`.
    pub fn value_at(&self, now_ms: f64) -> f32 {
        self.state_at(now_ms).0
    }

    /// `true` once the spring has settled at `target` and no more frames are needed.
    pub fn at_rest(&self, now_ms: f64) -> bool {
        self.settle_ms <= 0.0 || (now_ms - self.started_ms) >= self.settle_ms
    }

    /// Remaining milliseconds until `at_rest` becomes `true` (0.0 if already at rest).
    pub fn remaining_ms(&self, now_ms: f64) -> f64 {
        if self.settle_ms <= 0.0 {
            return 0.0;
        }
        (self.settle_ms - (now_ms - self.started_ms).max(0.0)).max(0.0)
    }
}

/// Convenience animator for a rectangle `(x, y, width, height)` in logical pixels
/// (used for Dynamic Island pill morphing). Settle epsilon is `0.25` px.
#[derive(Clone, Copy, Debug)]
pub struct RectAnimator {
    pub x: Animator,
    pub y: Animator,
    pub w: Animator,
    pub h: Animator,
}

impl RectAnimator {
    const PIXEL_EPS: f32 = 0.25;

    pub fn new(x: f32, y: f32, w: f32, h: f32, preset: MotionPreset) -> Self {
        Self {
            x: Animator::with_eps(x, preset, Self::PIXEL_EPS),
            y: Animator::with_eps(y, preset, Self::PIXEL_EPS),
            w: Animator::with_eps(w, preset, Self::PIXEL_EPS),
            h: Animator::with_eps(h, preset, Self::PIXEL_EPS),
        }
    }

    pub fn snap(&mut self, x: f32, y: f32, w: f32, h: f32, now_ms: f64) {
        self.x.snap(x, now_ms);
        self.y.snap(y, now_ms);
        self.w.snap(w, now_ms);
        self.h.snap(h, now_ms);
    }

    pub fn set_target(&mut self, x: f32, y: f32, w: f32, h: f32, now_ms: f64, policy: MotionPolicy) {
        self.x.set_target(x, now_ms, policy);
        self.y.set_target(y, now_ms, policy);
        self.w.set_target(w, now_ms, policy);
        self.h.set_target(h, now_ms, policy);
    }

    pub fn rect_at(&self, now_ms: f64) -> (f32, f32, f32, f32) {
        (
            self.x.value_at(now_ms),
            self.y.value_at(now_ms),
            self.w.value_at(now_ms),
            self.h.value_at(now_ms),
        )
    }

    pub fn at_rest(&self, now_ms: f64) -> bool {
        self.x.at_rest(now_ms)
            && self.y.at_rest(now_ms)
            && self.w.at_rest(now_ms)
            && self.h.at_rest(now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_path_at_60_120_and_240_hz() {
        // Sampling at 60 Hz, 120 Hz, or 240 Hz must produce the exact same value
        // at common timestamps (no step-size drift).
        let mut a60 = Animator::new(0.0, MotionPreset::Morph);
        let mut a120 = Animator::new(0.0, MotionPreset::Morph);
        let mut a240 = Animator::new(0.0, MotionPreset::Morph);

        a60.set_target(100.0, 0.0, MotionPolicy::FULL);
        a120.set_target(100.0, 0.0, MotionPolicy::FULL);
        a240.set_target(100.0, 0.0, MotionPolicy::FULL);

        // Compare every 50 ms (exact multiples of 1/60s aren't needed because closed-form
        // depends only on `now_ms`, not how many intermediate frames were polled).
        for step in 0..=12 {
            let t = step as f64 * 50.0;
            let v60 = a60.value_at(t);
            let v120 = a120.value_at(t);
            let v240 = a240.value_at(t);
            assert!((v60 - v120).abs() < 1e-6, "t={t}: {v60} vs {v120}");
            assert!((v120 - v240).abs() < 1e-6, "t={t}: {v120} vs {v240}");
        }

        // Must be settled and report exact target after settle window.
        assert!(a120.at_rest(2000.0));
        assert_eq!(a120.value_at(2000.0), 100.0);
        assert_eq!(a120.remaining_ms(2000.0), 0.0);
    }

    #[test]
    fn mid_flight_retarget_has_no_position_jump_and_preserves_momentum() {
        let mut anim = Animator::new(0.0, MotionPreset::Smooth);
        anim.set_target(100.0, 0.0, MotionPolicy::FULL);

        // Halfway up at t = 60 ms, reverse back to 0.
        let (x_before, v_before) = anim.state_at(60.0);
        assert!(x_before > 20.0 && x_before < 80.0);
        assert!(v_before > 0.0, "should be moving upward");

        anim.set_target(0.0, 60.0, MotionPolicy::FULL);
        let (x_at_turn, v_at_turn) = anim.state_at(60.0);
        assert!((x_at_turn - x_before).abs() < 1e-4, "no jump at retarget");
        assert!((v_at_turn - v_before).abs() < 1e-4, "velocity preserved");

        // 2 ms later it is still rising slightly due to momentum, then returns to 0.
        let (x_next, _) = anim.state_at(62.0);
        assert!(x_next > x_at_turn, "carries momentum smoothly");
        assert!(anim.at_rest(2000.0));
        assert_eq!(anim.value_at(2000.0), 0.0);
    }

    #[test]
    fn reduced_motion_jumps_instantly_and_is_immediately_at_rest() {
        let mut anim = Animator::new(0.0, MotionPreset::Morph);
        anim.set_target(250.0, 100.0, MotionPolicy::REDUCED);

        assert!(anim.at_rest(100.0));
        assert_eq!(anim.value_at(100.0), 250.0);
        assert_eq!(anim.remaining_ms(100.0), 0.0);
    }

    #[test]
    fn rect_animator_morphs_and_settles() {
        let mut r = RectAnimator::new(500.0, 8.0, 120.0, 32.0, MotionPreset::Morph);
        assert!(r.at_rest(0.0));

        r.set_target(400.0, 8.0, 320.0, 80.0, 10.0, MotionPolicy::FULL);
        assert!(!r.at_rest(50.0));

        let (_, _, w_mid, h_mid) = r.rect_at(120.0);
        assert!(w_mid > 120.0 && h_mid > 32.0);

        assert!(r.at_rest(2000.0));
        assert_eq!(r.rect_at(2000.0), (400.0, 8.0, 320.0, 80.0));
    }
}
