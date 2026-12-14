//! GlassShell unique merged dock (`gs-dock`) — Option A "Liquid Pill".
//!
//! Provides:
//! - `style`: Liquid Pill visual tokens (matching our Dynamic Island's HyperGlass material),
//!   parabolic icon magnification + upward lift curve, and damped launch bounce physics.
//! - `layout`: Pure single-capsule layout engine for
//!   `[Start] [Pinned & Running Apps] | [Tray · Wi-Fi · Volume · Battery] [Clock] [Recycle Bin]`.
//! - `taskbar`: Runtime-only `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` hide/restore RAII guard
//!   plus `merged-dock.lock` PID handshake for `gs-guard`'s crash watchdog.

pub mod layout;
pub mod style;
pub mod taskbar;

pub use layout::{DockLayout, SlotKind, SlotRect, compute_layout};
pub use style::{LaunchBounce, LiquidPillStyle, magnify_scale_and_lift};
pub use taskbar::{DockPidRecord, TaskbarGuard, hide_stock_taskbars, show_stock_taskbars};
