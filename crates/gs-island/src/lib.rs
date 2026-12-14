//! Pure Rust state machine for GlassShell's top-center Dynamic Island (`gs-island`).
//!
//! No Win32, no GPUI, no system clock calls: time (`now_ms: u64`) is always an
//! explicit argument, so priority, expiry, timer countdowns, and pill sizes are
//! 100% deterministic and unit tested.

pub mod priority;
pub mod state;
pub mod timer;

pub use priority::{IslandModel, IslandView};
pub use state::{
    BatteryState, BluetoothState, IslandContent, IslandForm, IslandKind, MediaState,
    NotificationState, PillSize, TimerState, VolumeState, WeatherState, max_frame_size, pill_size,
};
pub use timer::{CountdownTimer, format_mm_ss};
