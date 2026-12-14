#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Unified `GlassShell.exe` entry point.
//!
//! One executable for the user, with crash-critical services (`--guard` and `--dock`)
//! still running in independent OS processes spawned from `std::env::current_exe()`.

mod dispatch;

use std::os::windows::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};

use dispatch::{Route, route_args};
use gs_guard::restore::DOCK_PIPE_APP;

const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match route_args(&args) {
        Route::Guard(a) | Route::Restore(a) | Route::GuardStatus(a) => gs_guard::cli::run_cli(a),
        Route::DirectLook => {
            rf_app::look::app::main();
            ExitCode::SUCCESS
        }
        Route::AppDirect => {
            rf_app::main();
            ExitCode::SUCCESS
        }
        Route::AppWithShell => {
            ensure_shell_services();
            rf_app::main();
            ExitCode::SUCCESS
        }
    }
}

/// Ensures the independent safety guard (`--guard`) and dock host (`--dock`) are running
/// using this same executable. Both enforce single-instance locks, so repeated launches
/// are cheap and never create duplicates.
fn ensure_shell_services() {
    if env_truthy("GLASSSHELL_NO_AUTOSTART") {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };

    // 1. Always start the independent tray guard & crash watchdog first.
    spawn_detached(&exe, "--guard");

    // 2. Start the dock host unless disabled by env or already answering on its control pipe.
    if !env_truthy("RUSTYFILES_NO_DOCK") && !rf_win::single_instance::send_to(DOCK_PIPE_APP, "ping")
    {
        spawn_detached(&exe, "--dock");
    }
}

fn spawn_detached(exe: &std::path::Path, arg: &str) {
    let _ = Command::new(exe)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn();
}

fn env_truthy(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty() && v != "0")
}
