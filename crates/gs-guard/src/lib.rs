//! GlassShell safety guard & kill switch (`gs-guard`).
//!
//! Runs as a tiny, independent Win32 tray process alongside rustyfiles' `--dock`.
//! Provides:
//! - Global hotkey **Ctrl+Alt+Shift+R** and tray menu **"Restore Windows"**
//! - Single-instance lock (PID + process start time) & crash counter safe mode
//! - Rotating local log (window class names only, never window titles)
//! - `glassshell.json` feature toggles (all off by default)

pub mod cli;
pub mod config;
pub mod dock_watchdog;
pub mod logger;
pub mod restore;
pub mod safety;
pub mod tray;
