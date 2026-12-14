//! Named spring presets and reduced-motion policy.
//!
//! Why presets instead of ad-hoc numbers: every UI surface feels like one coherent OS
//! rather than unrelated animations, and flipping Windows' "Animation effects" switch
//! turns all presets into instant jumps (0 ms) in one place.

use rf_win::dock::spring::{MAX_BOUNCE, Spring};

/// Parameters for one damped spring.
/// - `duration_ms == 0.0` means "reduced motion / instant jump".
/// - `bounce` is clamped to `0.0..=MAX_BOUNCE` (0.0 = critically damped, no overshoot).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringSpec {
    pub duration_ms: f32,
    pub bounce: f32,
}

impl SpringSpec {
    /// Instant jump (used when Windows "reduce animations" is enabled).
    pub const INSTANT: Self = Self {
        duration_ms: 0.0,
        bounce: 0.0,
    };

    pub const fn new(duration_ms: f32, bounce: f32) -> Self {
        Self {
            duration_ms,
            bounce,
        }
    }

    pub fn is_instant(self) -> bool {
        !self.duration_ms.is_finite() || self.duration_ms <= 0.0
    }

    /// Converts this spec into an `rf_win` closed-form `Spring`, or `None` if instant.
    pub fn to_spring(self) -> Option<Spring> {
        if self.is_instant() {
            return None;
        }
        let bounce = if self.bounce.is_finite() {
            self.bounce.clamp(0.0, MAX_BOUNCE)
        } else {
            0.0
        };
        Some(Spring::new(self.duration_ms, bounce))
    }
}

/// Shared motion presets used across GlassShell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MotionPreset {
    /// Quick, crisp feedback (toggles, button clicks, compact pop-ins).
    Snappy,
    /// Critically damped, zero overshoot (panel open/close, fades).
    Smooth,
    /// Organic shape morphing with subtle overshoot (Dynamic Island pill resize).
    Morph,
    /// Dock icon magnification enter/leave (matches `rf_win::dock::magnify::FADE_MS`).
    Magnify,
    /// Subtle, fast pointer hover highlight.
    Hover,
}

impl MotionPreset {
    /// Default (full-motion) spring parameters for this preset.
    pub const fn spec(self) -> SpringSpec {
        match self {
            MotionPreset::Snappy => SpringSpec::new(200.0, 0.12),
            MotionPreset::Smooth => SpringSpec::new(280.0, 0.0),
            MotionPreset::Morph => SpringSpec::new(320.0, 0.14),
            MotionPreset::Magnify => SpringSpec::new(160.0, 0.15),
            MotionPreset::Hover => SpringSpec::new(140.0, 0.0),
        }
    }

    /// Integer millisecond duration (convenience for `rf_win::dock::magnify::Presence`).
    pub const fn duration_ms_u32(self) -> u32 {
        self.spec().duration_ms as u32
    }
}

/// Allowed range for the user animation speed multiplier (`0.5x` = half speed, `2.0x` = twice as fast).
pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 2.0;

/// Clamps `speed` into [`MIN_SPEED`]..=[`MAX_SPEED`] (non-finite values fall back to `1.0`).
pub fn clamp_speed(speed: f32) -> f32 {
    if speed.is_finite() {
        speed.clamp(MIN_SPEED, MAX_SPEED)
    } else {
        1.0
    }
}

/// Controls whether animations run or jump immediately to their target, and at what speed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionPolicy {
    /// `true` when Windows "Animation effects" is OFF (or user chose reduced motion).
    pub reduced: bool,
    /// Speed multiplier in `0.5..=2.0` (`2.0` = half duration / twice as fast).
    pub speed: f32,
}

impl Default for MotionPolicy {
    fn default() -> Self {
        Self::FULL
    }
}

impl MotionPolicy {
    pub const FULL: Self = Self {
        reduced: false,
        speed: 1.0,
    };
    pub const REDUCED: Self = Self {
        reduced: true,
        speed: 1.0,
    };

    pub const fn new(reduced: bool) -> Self {
        Self {
            reduced,
            speed: 1.0,
        }
    }

    /// Creates a policy with an explicit speed multiplier (clamped to `0.5..=2.0`).
    pub fn with_speed(reduced: bool, speed: f32) -> Self {
        Self {
            reduced,
            speed: clamp_speed(speed),
        }
    }

    /// Reads Windows' `SPI_GETCLIENTAREAANIMATION` setting via `rf_win`.
    pub fn from_system() -> Self {
        Self::with_speed(!rf_win::sysparams::client_area_animation(), 1.0)
    }

    /// Combines Windows' "Animation effects" setting with app-level toggles and speed.
    /// If Windows "reduce animations" is active, animations are ALWAYS forced off.
    pub fn from_system_with_speed(enabled: bool, speed: f32) -> Self {
        let windows_on = rf_win::sysparams::client_area_animation();
        Self::with_speed(!(windows_on && enabled), speed)
    }

    /// Returns the effective `SpringSpec` for `preset`: instant when reduced,
    /// or `duration_ms / speed` when active.
    pub fn resolve(self, preset: MotionPreset) -> SpringSpec {
        if self.reduced {
            return SpringSpec::INSTANT;
        }
        let base = preset.spec();
        let spd = clamp_speed(self.speed);
        SpringSpec::new(base.duration_ms / spd, base.bounce)
    }

    /// Convenience for `rf_win::dock::magnify::Presence`: returns `(duration_ms, bounce)`.
    /// When reduced, returns `(0, 0.0)` so magnification snaps cleanly without frames.
    pub fn magnify_params(self) -> (u32, f32) {
        if self.reduced {
            (0, 0.0)
        } else {
            let s = self.resolve(MotionPreset::Magnify);
            (s.duration_ms.round().max(1.0) as u32, s.bounce)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_motion_presets_are_valid_and_within_bounce_limit() {
        let all = [
            MotionPreset::Snappy,
            MotionPreset::Smooth,
            MotionPreset::Morph,
            MotionPreset::Magnify,
            MotionPreset::Hover,
        ];
        for preset in all {
            let spec = MotionPolicy::FULL.resolve(preset);
            assert!(spec.duration_ms >= 100.0 && spec.duration_ms <= 500.0);
            assert!(spec.bounce >= 0.0 && spec.bounce <= MAX_BOUNCE);
            assert!(!spec.is_instant());
            assert!(spec.to_spring().is_some());
        }
        assert_eq!(MotionPreset::Smooth.spec().bounce, 0.0);
        assert_eq!(MotionPreset::Hover.spec().bounce, 0.0);
    }

    #[test]
    fn reduced_motion_forces_instant_spec_for_every_preset() {
        let all = [
            MotionPreset::Snappy,
            MotionPreset::Smooth,
            MotionPreset::Morph,
            MotionPreset::Magnify,
            MotionPreset::Hover,
        ];
        for preset in all {
            let spec = MotionPolicy::REDUCED.resolve(preset);
            assert_eq!(spec, SpringSpec::INSTANT);
            assert!(spec.is_instant());
            assert!(spec.to_spring().is_none());
        }
        assert_eq!(MotionPolicy::REDUCED.magnify_params(), (0, 0.0));
    }

    #[test]
    fn speed_multiplier_scales_duration_and_clamps_bounds() {
        let base = MotionPreset::Morph.spec().duration_ms;
        let fast = MotionPolicy::with_speed(false, 2.0).resolve(MotionPreset::Morph);
        let slow = MotionPolicy::with_speed(false, 0.5).resolve(MotionPreset::Morph);
        assert!((fast.duration_ms - base / 2.0).abs() < 0.01);
        assert!((slow.duration_ms - base * 2.0).abs() < 0.01);

        // Clamping out-of-range and NaN values.
        assert_eq!(clamp_speed(10.0), MAX_SPEED);
        assert_eq!(clamp_speed(0.05), MIN_SPEED);
        assert_eq!(clamp_speed(f32::NAN), 1.0);

        // Reduced motion still overrides any speed to instant.
        assert_eq!(
            MotionPolicy::with_speed(true, 2.0).resolve(MotionPreset::Morph),
            SpringSpec::INSTANT
        );
        assert_eq!(MotionPolicy::with_speed(false, 2.0).magnify_params().0, 80);
    }

    #[test]
    fn system_policy_call_does_not_panic() {
        let _ = MotionPolicy::from_system();
    }
}
