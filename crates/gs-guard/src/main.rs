//! Standalone `gs-guard` entry point (also embedded into unified `GlassShell.exe`).

use std::process::ExitCode;

fn main() -> ExitCode {
    gs_guard::cli::run_cli(std::env::args().skip(1))
}
