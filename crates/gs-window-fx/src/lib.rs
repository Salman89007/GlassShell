//! GlassShell GPU-accelerated window effects (`gs-window-fx`):
//! - Task 3: macOS-style Genie / Magic-Lamp minimize & restore (`genie.rs`, `overlay.rs`)
//! - Task 4: macOS-style subtle scale-down + fade-out close animation
//!
//! Safety rules:
//! - Never modifies system files (`C:\Windows` / `System32`).
//! - Never blocks or delays the real minimize/close of any window.
//! - If capture or GPU overlay fails (UWP, elevated, fullscreen game), falls back
//!   to plain scale+fade or silent no-op while letting Windows proceed normally.

pub mod capture;
pub mod genie;
pub mod overlay;
pub mod watcher;

pub use capture::{CapturedBitmap, capture_window_bgra, set_transitions_disabled};
pub use genie::{FxRect, GenieVertex, build_genie_mesh, build_scale_fade_quad};
pub use overlay::{OverlayStats, play_genie_animation, play_scale_fade_animation};
pub use watcher::{FxConfig, TargetLookup, WindowFxWatcher};
