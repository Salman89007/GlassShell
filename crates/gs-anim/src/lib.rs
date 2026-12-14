//! Shared spring-physics animation configuration for GlassShell (`gs-anim`).
//!
//! Built directly on upstream's exact closed-form damped spring (`rf_win::dock::spring::Spring`),
//! so every GlassShell surface (dock magnification, Dynamic Island morph, hover, panels)
//! shares one motion feel, runs identically at 60 / 120 / 240 Hz, and respects Windows'
//! "Animation effects" (reduced motion) setting.

pub mod animator;
pub mod presets;

pub use animator::{Animator, DEFAULT_REST_EPS, RectAnimator};
pub use presets::{MAX_SPEED, MIN_SPEED, MotionPolicy, MotionPreset, SpringSpec, clamp_speed};
