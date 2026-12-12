//! `glass-dwm`: Safe-First Windows 11 DWM snapshot and restore engine.
//!
//! All `unsafe` Win32 FFI calls are isolated here so `glass-core` stays 100% safe Rust.
//! Build order rule: `restore` (snapshot + `restore_all`) is built and verified
//! BEFORE any visual-effect theme applier exists.

pub mod restore;
pub mod win32;
