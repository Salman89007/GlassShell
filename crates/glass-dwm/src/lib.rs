//! `glass-dwm`: Safe-First Windows 11 DWM snapshot, restore, and theme engine.
//!
//! All `unsafe` Win32 FFI calls are isolated here so `glass-core` stays 100% safe Rust.

pub mod hook;
pub mod restore;
pub mod theme;
pub mod win32;
