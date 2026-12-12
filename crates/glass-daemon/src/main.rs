//! `glass-daemon`: Restore-First CLI (Task 4) and later native Win32 tray daemon (Task 6).
//!
//! Task 4 design rules:
//! - `--restore` works even if another daemon instance is running or `running.lock` is stale
//!   (never blocked by the single-instance lock check).
//! - `--snapshot-only` and `--restore` apply ZERO visual effects.
//! - Unknown flags print a short usage message and exit with a non-zero code.

use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use glass_core::config::{atomic_write_json, load_json_or_default, Config, DataPaths};
use glass_core::logger::Logger;
use glass_core::snapshot::SnapshotFile;
use glass_dwm::restore::{restore_all, snapshot_all_windows};
use glass_dwm::win32::lookup_glass_daemon_start_time;

/// Default log rotation threshold: 1 MiB.
const LOG_MAX_BYTES: u64 = 1024 * 1024;

/// Supported Task 4 Restore-First CLI commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliCommand {
    SnapshotOnly,
    Restore,
    Status,
    Help,
}

/// Parsed command-line options.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CliArgs {
    command: CliCommand,
    data_dir: PathBuf,
}

fn usage() -> &'static str {
    "Usage: glass-daemon [--snapshot-only | --restore | --status | --help] [--data-dir <path>]"
}

/// Parses CLI arguments (excluding argv[0]).
/// Returns `Err(message)` on unknown flags or missing flag values.
fn parse_args<I, S>(args: I) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut command: Option<CliCommand> = None;
    let mut data_dir = PathBuf::from("./data");
    let mut iter = args.into_iter();

    while let Some(raw) = iter.next() {
        let arg = raw.as_ref();
        match arg {
            "--snapshot-only" => command = Some(CliCommand::SnapshotOnly),
            "--restore" => command = Some(CliCommand::Restore),
            "--status" => command = Some(CliCommand::Status),
            "--help" | "-h" => command = Some(CliCommand::Help),
            "--data-dir" => {
                let value = iter
                    .next()
                    .ok_or_else(|| "Missing path after --data-dir".to_string())?;
                if value.as_ref().starts_with("--") || value.as_ref().is_empty() {
                    return Err("Missing path after --data-dir".to_string());
                }
                data_dir = PathBuf::from(value.as_ref());
            }
            unknown => {
                return Err(format!("Unknown flag: {unknown}"));
            }
        }
    }

    Ok(CliArgs {
        command: command.unwrap_or(CliCommand::Help),
        data_dir,
    })
}

/// Extracts `"pid": <u32>` from `running.lock` JSON text without extra dependencies.
fn extract_lock_pid(lock_json: &str) -> Option<u32> {
    let idx = lock_json.find("\"pid\"")?;
    let after_colon = lock_json[idx..].split_once(':')?.1.trim_start();
    let digits: String = after_colon
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u32>().ok()
}

fn run_snapshot_only(paths: &DataPaths, logger: &Logger) -> ExitCode {
    let config = Config::default();
    let snapshot = snapshot_all_windows(
        &config.excluded_processes,
        &config.excluded_classes,
        logger,
    );
    let count = snapshot.windows.len();

    if let Err(err) = atomic_write_json(&paths.snapshot_file, &snapshot) {
        eprintln!("Failed to save snapshot: {err}");
        logger.warn(&format!("Failed to save snapshot: {err}"));
        return ExitCode::FAILURE;
    }

    println!(
        "Snapshot saved ({count} windows) -> {}",
        paths.snapshot_file.display()
    );
    ExitCode::SUCCESS
}

fn run_restore(paths: &DataPaths, logger: &Logger) -> ExitCode {
    // IMPORTANT: --restore intentionally bypasses single-instance lock checks so
    // recovery works even if another daemon is running or running.lock is stale.
    let snapshot: SnapshotFile = load_json_or_default(&paths.snapshot_file, logger);
    let report = restore_all(&snapshot, logger);

    println!(
        "Restore complete: restored={}, skipped_closed={}, skipped_mismatch={}, fallbacks_logged={}, taskbars_shown={}",
        report.restored,
        report.skipped_closed,
        report.skipped_mismatch,
        report.fallbacks_logged,
        report.taskbars_shown
    );
    ExitCode::SUCCESS
}

fn run_status(paths: &DataPaths, logger: &Logger) -> ExitCode {
    let snapshot: SnapshotFile = load_json_or_default(&paths.snapshot_file, logger);
    let lock_status = match fs::read_to_string(&paths.running_lock_file) {
        Ok(text) => match extract_lock_pid(&text) {
            Some(pid) => match lookup_glass_daemon_start_time(pid) {
                Some(_) => format!("running (pid={pid})"),
                None => format!("stale lock (pid={pid})"),
            },
            None => "stale lock (unreadable)".to_string(),
        },
        Err(_) => "not running".to_string(),
    };

    println!("data_dir: {}", paths.base_dir.display());
    println!("daemon: {lock_status}");
    println!("snapshot_windows: {}", snapshot.windows.len());
    println!("crash_state_exists: {}", paths.crash_state_file.exists());
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("{err}");
            eprintln!("{}", usage());
            return ExitCode::FAILURE;
        }
    };

    if args.command == CliCommand::Help {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }

    let paths = DataPaths::new(args.data_dir);
    let logger = match Logger::new(paths.log_file.clone(), LOG_MAX_BYTES) {
        Ok(l) => l,
        Err(err) => {
            eprintln!("Failed to open log file {}: {err}", paths.log_file.display());
            return ExitCode::FAILURE;
        }
    };

    match args.command {
        CliCommand::SnapshotOnly => run_snapshot_only(&paths, &logger),
        CliCommand::Restore => run_restore(&paths, &logger),
        CliCommand::Status => run_status(&paths, &logger),
        CliCommand::Help => ExitCode::SUCCESS,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_snapshot_only_with_data_dir() {
        let parsed = parse_args(["--snapshot-only", "--data-dir", ".\\custom-data"])
            .expect("valid args");
        assert_eq!(parsed.command, CliCommand::SnapshotOnly);
        assert_eq!(parsed.data_dir, PathBuf::from(".\\custom-data"));
    }

    #[test]
    fn test_parse_restore_defaults_to_portable_data_dir() {
        let parsed = parse_args(["--restore"]).expect("valid args");
        assert_eq!(parsed.command, CliCommand::Restore);
        assert_eq!(parsed.data_dir, PathBuf::from("./data"));
    }

    #[test]
    fn test_parse_status() {
        let parsed = parse_args(["--status"]).expect("valid args");
        assert_eq!(parsed.command, CliCommand::Status);
    }

    #[test]
    fn test_parse_unknown_flag_returns_err() {
        let err = parse_args(["--bogus-flag"]).expect_err("unknown flag must fail");
        assert!(
            err.contains("--bogus-flag"),
            "error should mention unknown flag: {err}"
        );
    }

    #[test]
    fn test_parse_missing_data_dir_value_returns_err() {
        let err = parse_args(["--restore", "--data-dir"]).expect_err("missing value must fail");
        assert!(
            err.contains("--data-dir"),
            "error should mention --data-dir: {err}"
        );
    }
}
