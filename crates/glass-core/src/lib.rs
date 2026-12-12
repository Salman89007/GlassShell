//! `glass-core`: pure-Rust (100% safe, zero Win32 FFI) foundation for GlassShell.
//!
//! Modules:
//! - `config`: theme settings, data directory paths, and atomic JSON helpers.
//! - `logger`: rotating local file logger (`logs/glassshell.log`).
//! - `snapshot`: window DWM snapshot model and HWND identity checks.
//! - `safety`: single-instance PID+start-time lock and 3-in-60s crash-loop watchdog.

pub mod config;
pub mod logger;
pub mod safety;
pub mod snapshot;
