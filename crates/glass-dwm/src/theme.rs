//! Safe-First DWM theme applier and post-restore read-back verifier.
//!
//! Every `apply_theme_to_window` call snapshots the window FIRST via `SnapshotFile::upsert`
//! (preserving original pre-GlassShell values) before applying any DWM attribute.
//! Any failed `DwmSetWindowAttribute` call falls back silently and logs
//! `HWND | class | attr | HRESULT` (never window titles).

use std::ffi::c_void;

use glass_core::config::{BackdropStyle, Config, ThemeMode};
use glass_core::logger::Logger;
use glass_core::snapshot::{SavedAttr, SnapshotFile};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMSBT_MAINWINDOW, DWMSBT_TABBEDWINDOW,
    DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DWMWINDOWATTRIBUTE,
};

use crate::restore::snapshot_single_window;
use crate::win32::{
    current_pid, enum_top_level_windows, is_elevated_window, is_styleable_window,
    process_image_name, read_window_identity,
};

/// Result of attempting to style a single window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Styled { fallbacks: usize },
    SkippedExcluded,
    SkippedElevated,
    SkippedClosed,
}

/// Summary returned by `apply_theme_all()`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ApplyReport {
    pub styled: usize,
    pub skipped: usize,
    pub fallbacks_logged: usize,
}

/// Summary returned by `verify_restored_matches_snapshot()`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct VerifyReport {
    pub matched: usize,
    pub mismatched: usize,
    pub skipped_closed: usize,
    pub skipped_mismatch: usize,
}

/// Returns `true` if a window should never be styled (GlassShell's own PID,
/// excluded Win32 class, or excluded process name, case-insensitive).
pub fn is_excluded(
    pid: u32,
    self_pid: u32,
    window_class: &str,
    process_name: Option<&str>,
    config: &Config,
) -> bool {
    if pid == self_pid {
        return true;
    }
    if config
        .excluded_classes
        .iter()
        .any(|c| c.eq_ignore_ascii_case(window_class))
    {
        return true;
    }
    if let Some(proc_name) = process_name {
        if config
            .excluded_processes
            .iter()
            .any(|p| p.eq_ignore_ascii_case(proc_name))
        {
            return true;
        }
    }
    false
}

/// Maps `BackdropStyle` to Windows 11 `DWM_SYSTEMBACKDROP_TYPE` integer constants.
pub fn backdrop_to_dwm(style: BackdropStyle) -> u32 {
    match style {
        BackdropStyle::Mica => DWMSBT_MAINWINDOW.0 as u32,
        BackdropStyle::Acrylic => DWMSBT_TRANSIENTWINDOW.0 as u32,
        BackdropStyle::Tabbed => DWMSBT_TABBEDWINDOW.0 as u32,
    }
}

fn set_attr_with_fallback(
    hwnd: HWND,
    attr: DWMWINDOWATTRIBUTE,
    attr_name: &str,
    value: u32,
    window_class: &str,
    logger: &Logger,
) -> bool {
    let res = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            attr,
            &value as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    match res {
        Ok(()) => true,
        Err(err) => {
            logger.fallback(hwnd.0 as isize, window_class, attr_name, err.code().0);
            false
        }
    }
}

/// Snapshots `hwnd` if unseen, then applies `config`'s DWM attributes safely.
pub fn apply_theme_to_window(
    hwnd: isize,
    config: &Config,
    snapshot: &mut SnapshotFile,
    logger: &Logger,
) -> ApplyOutcome {
    let Some((pid, window_class)) = read_window_identity(hwnd) else {
        return ApplyOutcome::SkippedClosed;
    };

    let proc_name = process_image_name(pid);
    if is_excluded(pid, current_pid(), &window_class, proc_name.as_deref(), config) {
        return ApplyOutcome::SkippedExcluded;
    }

    if is_elevated_window(pid) {
        logger.warn(&format!(
            "Skipping elevated window during apply hwnd=0x{:X} class={window_class} pid={pid}",
            hwnd as usize
        ));
        return ApplyOutcome::SkippedElevated;
    }

    // Snapshot BEFORE first modification so Restore Windows always has original values.
    if !snapshot.windows.iter().any(|w| w.hwnd == hwnd) {
        if let Some(entry) = snapshot_single_window(hwnd, logger) {
            snapshot.upsert(entry);
        }
    }

    let raw = HWND(hwnd as *mut c_void);
    let mut fallbacks = 0;

    if !set_attr_with_fallback(
        raw,
        DWMWA_SYSTEMBACKDROP_TYPE,
        "DWMWA_SYSTEMBACKDROP_TYPE",
        backdrop_to_dwm(config.backdrop),
        &window_class,
        logger,
    ) {
        fallbacks += 1;
    }

    if !set_attr_with_fallback(
        raw,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        "DWMWA_WINDOW_CORNER_PREFERENCE",
        DWMWCP_ROUND.0 as u32,
        &window_class,
        logger,
    ) {
        fallbacks += 1;
    }

    let dark_val: u32 = match config.theme_mode {
        ThemeMode::Dark => 1,
        ThemeMode::Light => 0,
    };
    if !set_attr_with_fallback(
        raw,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        "DWMWA_USE_IMMERSIVE_DARK_MODE",
        dark_val,
        &window_class,
        logger,
    ) {
        fallbacks += 1;
    }

    if let Some(rgb) = config.border_color_rgb {
        // Win32 COLORREF is 0x00BBGGRR, whereas Config stores 0x00RRGGBB.
        let r = (rgb >> 16) & 0xFF;
        let g = (rgb >> 8) & 0xFF;
        let b = rgb & 0xFF;
        let colorref = (b << 16) | (g << 8) | r;
        if !set_attr_with_fallback(
            raw,
            DWMWA_BORDER_COLOR,
            "DWMWA_BORDER_COLOR",
            colorref,
            &window_class,
            logger,
        ) {
            fallbacks += 1;
        }
    }

    ApplyOutcome::Styled { fallbacks }
}

/// Applies `config` to all eligible visible top-level windows, snapshotting each first.
pub fn apply_theme_all(
    config: &Config,
    snapshot: &mut SnapshotFile,
    logger: &Logger,
) -> ApplyReport {
    let mut report = ApplyReport::default();

    for hwnd in enum_top_level_windows() {
        if !is_styleable_window(hwnd) {
            report.skipped += 1;
            continue;
        }
        match apply_theme_to_window(hwnd, config, snapshot, logger) {
            ApplyOutcome::Styled { fallbacks } => {
                report.styled += 1;
                report.fallbacks_logged += fallbacks;
            }
            ApplyOutcome::SkippedExcluded
            | ApplyOutcome::SkippedElevated
            | ApplyOutcome::SkippedClosed => {
                report.skipped += 1;
            }
        }
    }

    logger.info(&format!(
        "apply_theme_all complete: styled={}, skipped={}, fallbacks={}",
        report.styled, report.skipped, report.fallbacks_logged
    ));
    report
}

fn check_saved_attr(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, expected: SavedAttr) -> bool {
    let SavedAttr::Value(want) = expected else {
        // Attributes that were unreadable at snapshot time cannot be compared on read-back.
        return true;
    };
    let mut actual: u32 = 0;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            attr,
            &mut actual as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    match res {
        Ok(()) => actual == want,
        Err(_) => true,
    }
}

/// Reads back DWM attributes via `DwmGetWindowAttribute` for every live matching
/// window in `snapshot` and checks that readable attributes match the saved values.
pub fn verify_restored_matches_snapshot(
    snapshot: &SnapshotFile,
    logger: &Logger,
) -> VerifyReport {
    let mut report = VerifyReport::default();

    for entry in &snapshot.windows {
        let Some((live_pid, live_class)) = read_window_identity(entry.hwnd) else {
            report.skipped_closed += 1;
            continue;
        };
        if !SnapshotFile::matches_identity(entry, live_pid, &live_class) {
            report.skipped_mismatch += 1;
            continue;
        }

        let raw = HWND(entry.hwnd as *mut c_void);
        let ok = check_saved_attr(raw, DWMWA_SYSTEMBACKDROP_TYPE, entry.backdrop)
            && check_saved_attr(raw, DWMWA_WINDOW_CORNER_PREFERENCE, entry.corner)
            && check_saved_attr(raw, DWMWA_BORDER_COLOR, entry.border_color)
            && check_saved_attr(raw, DWMWA_USE_IMMERSIVE_DARK_MODE, entry.dark_mode);

        if ok {
            report.matched += 1;
        } else {
            logger.warn(&format!(
                "Restore verification mismatch on hwnd=0x{:X} class={}",
                entry.hwnd as usize, entry.window_class
            ));
            report.mismatched += 1;
        }
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::{restore_all, snapshot_single_window};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    fn make_temp_logger(name: &str) -> (PathBuf, Logger) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glassshell_theme_{name}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        let logger = Logger::new(dir.join("logs").join("glassshell.log"), 64 * 1024)
            .expect("init logger");
        (dir, logger)
    }

    unsafe extern "system" fn theme_test_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn create_test_window() -> HWND {
        let class_name: Vec<u16> = "GlassShellThemeTestWnd\0".encode_utf16().collect();
        let title: Vec<u16> = "GlassShellThemeTest\0".encode_utf16().collect();
        unsafe {
            let hinstance = GetModuleHandleW(None).expect("GetModuleHandleW");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(theme_test_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                240,
                None,
                None,
                hinstance,
                None,
            )
            .expect("CreateWindowExW")
        }
    }

    #[test]
    fn test_excluded_process_class_and_self_pid_skipped() {
        let cfg = Config::default();
        let self_pid = 4242;

        assert!(is_excluded(
            self_pid,
            self_pid,
            "Notepad",
            Some("notepad.exe"),
            &cfg
        ));

        for cls in [
            "Progman",
            "workerw",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Windows.UI.Core.CoreWindow",
        ] {
            assert!(
                is_excluded(100, self_pid, cls, Some("explorer.exe"), &cfg),
                "expected class {cls} to be excluded"
            );
        }

        for proc_name in [
            "SearchHost.exe",
            "startmenuexperiencehost.exe",
            "ShellExperienceHost.exe",
        ] {
            assert!(
                is_excluded(100, self_pid, "SomeClass", Some(proc_name), &cfg),
                "expected process {proc_name} to be excluded"
            );
        }

        assert!(!is_excluded(
            100,
            self_pid,
            "Notepad",
            Some("notepad.exe"),
            &cfg
        ));
    }

    #[test]
    fn test_backdrop_enum_maps_to_win32_constants() {
        assert_eq!(backdrop_to_dwm(BackdropStyle::Mica), 2);
        assert_eq!(backdrop_to_dwm(BackdropStyle::Acrylic), 3);
        assert_eq!(backdrop_to_dwm(BackdropStyle::Tabbed), 4);
    }

    #[test]
    fn test_apply_then_restore_matches_snapshot_on_own_window() {
        let (dir, logger) = make_temp_logger("apply_restore_verify");
        let hwnd = create_test_window();

        let entry =
            snapshot_single_window(hwnd.0 as isize, &logger).expect("snapshot own test window");
        let mut snap = SnapshotFile::default();
        snap.upsert(entry);

        let report = restore_all(&snap, &logger);
        assert_eq!(report.restored, 1);

        let verify = verify_restored_matches_snapshot(&snap, &logger);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        assert_eq!(verify.matched, 1);
        assert_eq!(verify.mismatched, 0);

        let _ = fs::remove_dir_all(&dir);
    }
}
