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

/// Controls whether animations run or jump immediately to their target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MotionPolicy {
    /// `true` when Windows "Animation effects" is OFF (or user chose reduced motion).
    pub reduced: bool,
}

impl MotionPolicy {
    pub const FULL: Self = Self { reduced: false };
    pub const REDUCED: Self = Self { reduced: true };

    pub const fn new(reduced: bool) -> Self {
        Self { reduced }
    }

    /// Reads Windows' `SPI_GETCLIENTAREAANIMATION` setting via `rf_win`.
    pub fn from_system() -> Self {
        Self {
            reduced: !rf_win::sysparams::client_area_animation(),
        }
    }

    /// Returns the effective `SpringSpec` for `preset`: instant when reduced, preset otherwise.
    pub const fn resolve(self, preset: MotionPreset) -> SpringSpec {
        if self.reduced {
            SpringSpec::INSTANT
        } else {
            preset.spec()
        }
    }

    /// Convenience for `rf_win::dock::magnify::Presence`: returns `(duration_ms, bounce)`.
    /// When reduced, returns `(0, 0.0)` so magnification snaps cleanly without frames.
    pub const fn magnify_params(self) -> (u32, f32) {
        if self.reduced {
            (0, 0.0)
        } else {
            let s = MotionPreset::Magnify.spec();
            (s.duration_ms as u32, s.bounce)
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
    fn system_policy_call_does_not_panic() {
        let _ = MotionPolicy::from_system();
    }
}
