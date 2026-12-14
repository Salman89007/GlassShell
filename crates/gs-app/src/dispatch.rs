//! Pure CLI dispatcher for unified `GlassShell.exe`.
//!
//! Routes internal helper roles (`--guard`, `--restore`, `--directlook`, `--dock`, ...)
//! cleanly so a single executable powers the whole app while keeping crash-critical
//! components (`--guard` and `--dock`) in independent OS processes.

#[derive(Debug, PartialEq, Eq)]
pub enum Route {
    /// Background tray + Ctrl+Alt+Shift+R kill switch + dock crash watchdog.
    Guard(Vec<String>),
    /// Immediate Restore Windows (bypasses single-instance lock).
    Restore(Vec<String>),
    /// Print guard/dock status.
    GuardStatus(Vec<String>),
    /// Embedded Quick Look preview process (replaces separate `directlook.exe`).
    DirectLook,
    /// Pass directly to `rf_app::main()` without auto-spawning `--guard` or `--dock`.
    AppDirect,
    /// Normal interactive launch: ensure `--guard` and `--dock` are running, then open UI.
    AppWithShell,
}

/// Decides which role `GlassShell.exe` should execute for the given argv (excluding argv[0]).
pub fn route_args(args: &[String]) -> Route {
    if let Some(first) = args.first().map(String::as_str) {
        match first {
            "--guard" => return Route::Guard(args.to_vec()),
            "--restore" => return Route::Restore(args.to_vec()),
            "--guard-status" => return Route::GuardStatus(args.to_vec()),
            "--directlook" => return Route::DirectLook,
            _ => {}
        }
    }

    // Side-process and one-shot flags must never recursively spawn `--guard` or `--dock`.
    let is_side_or_cli = args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--dock"
                | "--shell"
                | "--shell-restart"
                | "--pick"
                | "--snip"
                | "--quick-search"
                | "--no-window"
                | "--bar-preview"
                | "--background"
                | "--convert"
                | "--version"
                | "-V"
                | "--help"
                | "-h"
        ) || a.starts_with("--pick=")
            || a.starts_with("--convert=")
    });

    if is_side_or_cli {
        Route::AppDirect
    } else {
        Route::AppWithShell
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn routes_guard_restore_and_directlook_flags() {
        assert_eq!(route_args(&s(&["--guard"])), Route::Guard(s(&["--guard"])));
        assert_eq!(
            route_args(&s(&["--restore", "--data-dir", "C:\\tmp"])),
            Route::Restore(s(&["--restore", "--data-dir", "C:\\tmp"]))
        );
        assert_eq!(
            route_args(&s(&["--guard-status"])),
            Route::GuardStatus(s(&["--guard-status"]))
        );
        assert_eq!(
            route_args(&s(&["--directlook", "--background"])),
            Route::DirectLook
        );
    }

    #[test]
    fn side_processes_never_recursively_autostart_shell() {
        for flag in [
            "--dock",
            "--shell",
            "--shell-restart",
            "--pick",
            "--snip",
            "--quick-search",
            "--no-window",
            "--background",
            "--help",
        ] {
            assert_eq!(
                route_args(&s(&[flag])),
                Route::AppDirect,
                "flag {flag} must not autostart shell"
            );
        }
    }

    #[test]
    fn interactive_launches_autostart_guard_and_dock() {
        assert_eq!(route_args(&[]), Route::AppWithShell);
        assert_eq!(
            route_args(&s(&["--settings=animations"])),
            Route::AppWithShell
        );
        assert_eq!(route_args(&s(&["C:\\Users"])), Route::AppWithShell);
    }
}
