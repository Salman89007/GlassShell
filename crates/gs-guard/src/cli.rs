//! Reusable CLI entry point for `gs-guard` (invoked both by standalone `gs-guard.exe`
//! and by unified `GlassShell.exe --guard` / `--restore` / `--guard-status`).

use std::path::PathBuf;
use std::process::ExitCode;

use crate::config::{DataPaths, load_config};
use crate::dock_watchdog::DockWatchdog;
use crate::logger::{Logger, append_emergency_line};
use crate::restore::{DOCK_PIPE_APP, process_start_time_100ns, restore_windows};
use crate::safety::{
    LockInfo, StartupOutcome, evaluate_startup, now_unix_secs, read_lock, recent_crash_count,
};
use crate::tray;

#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    Run,
    Restore,
    Status,
    Help,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Cli {
    pub mode: Mode,
    pub data_dir: Option<PathBuf>,
}

pub fn parse_args<I>(args: I) -> Result<Cli, String>
where
    I: IntoIterator<Item = String>,
{
    let mut mode = Mode::Run;
    let mut data_dir = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--guard" => mode = Mode::Run,
            "--restore" => mode = Mode::Restore,
            "--status" | "--guard-status" => mode = Mode::Status,
            "--help" | "-h" => mode = Mode::Help,
            "--data-dir" => {
                let val = iter
                    .next()
                    .ok_or_else(|| "--data-dir requires a path".to_string())?;
                data_dir = Some(PathBuf::from(val));
            }
            other => return Err(format!("Unknown flag: {other}")),
        }
    }
    Ok(Cli { mode, data_dir })
}

fn print_usage() {
    eprintln!("Usage: GlassShell [--guard | --restore | --guard-status | --help] [--data-dir <path>]");
}

// Minimal kernel32 FFI for Ctrl+C handling without adding any extra Cargo feature.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn SetConsoleCtrlHandler(
        handler: Option<unsafe extern "system" fn(u32) -> i32>,
        add: i32,
    ) -> i32;
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    tray::request_shutdown();
    1
}

/// Runs the guard CLI with the provided arguments (excluding argv[0]).
pub fn run_cli<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = String>,
{
    let cli = match parse_args(args) {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            print_usage();
            return ExitCode::from(2);
        }
    };

    if cli.mode == Mode::Help {
        print_usage();
        return ExitCode::SUCCESS;
    }

    let paths = DataPaths::resolve(cli.data_dir);

    match cli.mode {
        Mode::Restore => {
            // --restore must NEVER be blocked by single-instance lock.
            let logger = Logger::open(paths.log_file.clone());
            let report = restore_windows(&paths, Some(&logger));
            println!(
                "Restore Windows done: dock_running={}, dock_pipe_stop={}, dock_killed={}, taskbars_shown={}/{}, settings_restored={}, explorer_started={}, errors={}",
                report.dock_was_running,
                report.dock_stopped_via_pipe,
                report.dock_killed_fallback,
                report.taskbars_shown,
                report.taskbars_checked,
                report.dock_settings_restored,
                report.explorer_started,
                report.errors.len()
            );
            if report.errors.is_empty() {
                ExitCode::SUCCESS
            } else {
                for err in &report.errors {
                    eprintln!("error: {err}");
                }
                ExitCode::FAILURE
            }
        }
        Mode::Status => {
            let cfg = load_config(&paths.config_file);
            let lock = read_lock(&paths.lock_file);
            let crashes = recent_crash_count(&paths.crashes_file, now_unix_secs());
            let dock_up = rf_win::single_instance::send_to(DOCK_PIPE_APP, "ping");
            println!("data_dir:        {}", paths.root.display());
            println!("lock:            {lock:?}");
            println!("recent_crashes:  {crashes}");
            println!("dock_running:    {dock_up}");
            println!("island_enabled:       {}", cfg.island_enabled);
            println!("merged_dock_enabled:  {}", cfg.merged_dock_enabled);
            println!("win12_dock_look:      {}", cfg.win12_dock_look);
            ExitCode::SUCCESS
        }
        Mode::Run => run_guard(paths),
        Mode::Help => ExitCode::SUCCESS,
    }
}

fn run_guard(paths: DataPaths) -> ExitCode {
    let pid = std::process::id();
    let start_time = process_start_time_100ns(pid).unwrap_or(0);
    let self_lock = LockInfo {
        pid,
        start_time_100ns: start_time,
    };

    let (outcome, _lock_guard) =
        match evaluate_startup(&paths, self_lock, now_unix_secs(), process_start_time_100ns) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("Startup safety check failed: {e}");
                return ExitCode::FAILURE;
            }
        };

    match outcome {
        StartupOutcome::AlreadyRunning(other_pid) => {
            println!("gs-guard is already running (pid={other_pid}); exiting.");
            return ExitCode::SUCCESS;
        }
        StartupOutcome::SafeModeTripped { crashes_in_window } => {
            eprintln!(
                "Safe mode tripped ({crashes_in_window} unclean exits within 60s). Restoring Windows and exiting."
            );
            let logger = Logger::open(paths.log_file.clone());
            logger.error("Safe mode tripped; running Restore Windows");
            let _ = restore_windows(&paths, Some(&logger));
            return ExitCode::FAILURE;
        }
        StartupOutcome::Proceed => {}
    }

    // Install panic hook so any uncaught panic restores Windows before exit/abort.
    let panic_paths = paths.clone();
    std::panic::set_hook(Box::new(move |info| {
        append_emergency_line(
            &panic_paths.log_file,
            "ERROR",
            &format!("Panic hook fired: {info}"),
        );
        let _ = restore_windows(&panic_paths, None);
        let _ = std::fs::remove_file(&panic_paths.lock_file);
    }));

    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl_handler), 1);
    }

    let logger = Logger::open(paths.log_file.clone());
    logger.info(&format!("gs-guard started (pid={pid})"));

    // Independent crash watchdog: immediately restores Shell_TrayWnd if merged dock crashes.
    let _watchdog = DockWatchdog::start(paths.clone());

    match tray::run(paths, logger) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gs-guard tray error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_known_flags_and_rejects_unknown() {
        assert_eq!(
            parse_args(Vec::<String>::new()).unwrap(),
            Cli {
                mode: Mode::Run,
                data_dir: None
            }
        );
        assert_eq!(
            parse_args(["--restore", "--data-dir", "C:\\tmp"].map(String::from)).unwrap(),
            Cli {
                mode: Mode::Restore,
                data_dir: Some(PathBuf::from("C:\\tmp"))
            }
        );
        assert_eq!(
            parse_args(["--status"].map(String::from)).unwrap().mode,
            Mode::Status
        );
        assert_eq!(
            parse_args(["--guard-status"].map(String::from)).unwrap().mode,
            Mode::Status
        );
        assert_eq!(
            parse_args(["--guard"].map(String::from)).unwrap().mode,
            Mode::Run
        );
        assert!(parse_args(["--bogus"].map(String::from)).is_err());
    }
}
