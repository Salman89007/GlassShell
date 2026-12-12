//! `glass-core`: pure-Rust (100% safe, zero Win32 FFI) foundation for GlassShell.
//!
//! Modules:
//! - `config`: theme settings, data directory paths, and atomic JSON helpers.
//! - `logger`: rotating local file logger (`logs/glassshell.log`).

pub mod config;
pub mod logger;
