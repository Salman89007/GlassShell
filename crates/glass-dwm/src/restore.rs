//! Safe-First DWM snapshot and `restore_all()` engine.
//!
//! Built and verified BEFORE any visual-effect theme applier exists.

use std::ffi::c_void;

use glass_core::logger::Logger;
use glass_core::snapshot::{SavedAttr, SnapshotFile, WindowSnapshot};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmSetWindowAttribute, DWMSBT_AUTO, DWMWA_BORDER_COLOR,
    DWMWA_COLOR_DEFAULT, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DEFAULT, DWMWINDOWATTRIBUTE,
};

use crate::win32::{
    current_pid, enum_top_level_windows, find_taskbar_windows, is_elevated_window,
    is_window_visible, process_image_name, read_window_identity, show_window_if_hidden,
};

/// Summary returned by `restore_all()`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RestoreReport {
    pub restored: usize,
    pub skipped_closed: usize,
    pub skipped_mismatch: usize,
    pub fallbacks_logged: usize,
    pub taskbars_shown: usize,
}

fn read_dwm_u32(
    hwnd: HWND,
    attr: DWMWINDOWATTRIBUTE,
    attr_name: &str,
    window_class: &str,
    logger: &Logger,
) -> SavedAttr {
    let mut value: u32 = 0;
    let res = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            attr,
            &mut value as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    match res {
        Ok(()) => SavedAttr::Value(value),
        Err(err) => {
            logger.fallback(hwnd.0 as isize, window_class, attr_name, err.code().0);
            SavedAttr::UseWindowsDefault
        }
    }
}

fn write_dwm_u32(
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

/// Snapshots a single window's identity and current DWM attributes.
///
/// - Returns `None` if the window is closed or belongs to an elevated process
///   (elevated skips are logged without titles).
/// - If any individual `DwmGetWindowAttribute` call fails, records
///   `SavedAttr::UseWindowsDefault` and logs it; never fails the snapshot.
pub fn snapshot_single_window(hwnd: isize, logger: &Logger) -> Option<WindowSnapshot> {
    let (pid, window_class) = read_window_identity(hwnd)?;

    if is_elevated_window(pid) {
        logger.warn(&format!(
            "Skipping elevated window hwnd=0x{:X} class={window_class} pid={pid}",
            hwnd as usize
        ));
        return None;
    }

    let raw = HWND(hwnd as *mut c_void);
    let backdrop = read_dwm_u32(
        raw,
        DWMWA_SYSTEMBACKDROP_TYPE,
        "DWMWA_SYSTEMBACKDROP_TYPE",
        &window_class,
        logger,
    );
    let corner = read_dwm_u32(
        raw,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        "DWMWA_WINDOW_CORNER_PREFERENCE",
        &window_class,
        logger,
    );
    let border_color = read_dwm_u32(
        raw,
        DWMWA_BORDER_COLOR,
        "DWMWA_BORDER_COLOR",
        &window_class,
        logger,
    );
    let dark_mode = read_dwm_u32(
        raw,
        DWMWA_USE_IMMERSIVE_DARK_MODE,
        "DWMWA_USE_IMMERSIVE_DARK_MODE",
        &window_class,
        logger,
    );

    Some(WindowSnapshot {
        hwnd,
        pid,
        window_class,
        backdrop,
        corner,
        border_color,
        dark_mode,
    })
}

/// Enumerates eligible top-level windows and snapshots their current DWM attributes.
pub fn snapshot_all_windows(
    excluded_procs: &[String],
    excluded_classes: &[String],
    logger: &Logger,
) -> SnapshotFile {
    let mut snapshot = SnapshotFile::default();
    let self_pid = current_pid();

    for hwnd in enum_top_level_windows() {
        if !is_window_visible(hwnd) {
            continue;
        }
        let Some((pid, class)) = read_window_identity(hwnd) else {
            continue;
        };

        // Never snapshot or touch GlassShell's own windows.
        if pid == self_pid {
            continue;
        }
        if excluded_classes
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&class))
        {
            continue;
        }
        if let Some(proc_name) = process_image_name(pid) {
            if excluded_procs
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&proc_name))
            {
                continue;
            }
        }

        if let Some(entry) = snapshot_single_window(hwnd, logger) {
            snapshot.upsert(entry);
        }
    }

    logger.info(&format!(
        "Captured snapshot of {} eligible top-level windows",
        snapshot.windows.len()
    ));
    snapshot
}

/// Reverts every window in `snapshot` whose `HWND`, `pid`, and `window_class`
/// still match, and shows any hidden taskbar windows (`Shell_TrayWnd` /
/// `Shell_SecondaryTrayWnd`).
pub fn restore_all(snapshot: &SnapshotFile, logger: &Logger) -> RestoreReport {
    let mut report = RestoreReport::default();

    for entry in &snapshot.windows {
        let Some((live_pid, live_class)) = read_window_identity(entry.hwnd) else {
            report.skipped_closed += 1;
            continue;
        };

        if !SnapshotFile::matches_identity(entry, live_pid, &live_class) {
            logger.warn(&format!(
                "Skipping reused HWND 0x{:X}: expected pid={} class={}, found pid={} class={}",
                entry.hwnd as usize, entry.pid, entry.window_class, live_pid, live_class
            ));
            report.skipped_mismatch += 1;
            continue;
        }

        let raw = HWND(entry.hwnd as *mut c_void);

        let backdrop_val = match entry.backdrop {
            SavedAttr::Value(v) => v,
            SavedAttr::UseWindowsDefault => DWMSBT_AUTO.0 as u32,
        };
        if !write_dwm_u32(
            raw,
            DWMWA_SYSTEMBACKDROP_TYPE,
            "DWMWA_SYSTEMBACKDROP_TYPE",
            backdrop_val,
            &entry.window_class,
            logger,
        ) {
            report.fallbacks_logged += 1;
        }

        let corner_val = match entry.corner {
            SavedAttr::Value(v) => v,
            SavedAttr::UseWindowsDefault => DWMWCP_DEFAULT.0 as u32,
        };
        if !write_dwm_u32(
            raw,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            "DWMWA_WINDOW_CORNER_PREFERENCE",
            corner_val,
            &entry.window_class,
            logger,
        ) {
            report.fallbacks_logged += 1;
        }

        let border_val = match entry.border_color {
            SavedAttr::Value(v) => v,
            SavedAttr::UseWindowsDefault => DWMWA_COLOR_DEFAULT,
        };
        if !write_dwm_u32(
            raw,
            DWMWA_BORDER_COLOR,
            "DWMWA_BORDER_COLOR",
            border_val,
            &entry.window_class,
            logger,
        ) {
            report.fallbacks_logged += 1;
        }

        let dark_val = match entry.dark_mode {
            SavedAttr::Value(v) => v,
            SavedAttr::UseWindowsDefault => 0,
        };
        if !write_dwm_u32(
            raw,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            "DWMWA_USE_IMMERSIVE_DARK_MODE",
            dark_val,
            &entry.window_class,
            logger,
        ) {
            report.fallbacks_logged += 1;
        }

        report.restored += 1;
    }

    // Dynamically re-query taskbar windows (handles explorer.exe restarts & multi-monitor)
    // and call SW_SHOW only if a taskbar window is currently hidden.
    for tb_hwnd in find_taskbar_windows() {
        if show_window_if_hidden(tb_hwnd) {
            report.taskbars_shown += 1;
        }
    }

    logger.info(&format!(
        "restore_all complete: restored={}, skipped_closed={}, skipped_mismatch={}, fallbacks={}, taskbars_shown={}",
        report.restored,
        report.skipped_closed,
        report.skipped_mismatch,
        report.fallbacks_logged,
        report.taskbars_shown
    ));

    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win32::lookup_glass_daemon_start_time;
    use glass_core::snapshot::SavedAttr;
    use std::ffi::c_void;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, GetDesktopWindow, RegisterClassW,
        WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    fn make_temp_logger(name: &str) -> (PathBuf, Logger) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glassshell_dwm_{name}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        let logger = Logger::new(dir.join("logs").join("glassshell.log"), 64 * 1024)
            .expect("init logger");
        (dir, logger)
    }

    unsafe extern "system" fn test_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// Creates a real top-level Win32 window owned by this test process so we can
    /// prove `restore_all()` actually reverts a modified DWM attribute on Windows 11.
    fn create_test_window() -> HWND {
        let class_name: Vec<u16> = "GlassShellTestWindowClass\0".encode_utf16().collect();
        let title: Vec<u16> = "GlassShellTest\0".encode_utf16().collect();

        unsafe {
            let hinstance = GetModuleHandleW(None).expect("GetModuleHandleW");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            // Ignore ERROR_CLASS_ALREADY_EXISTS if multiple tests register it.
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
    fn test_restore_skips_invalid_hwnd() {
        let (dir, logger) = make_temp_logger("invalid_hwnd");
        let mut snap = SnapshotFile::default();
        snap.upsert(WindowSnapshot {
            hwnd: 0x7FFF_0001,
            pid: 99999,
            window_class: "NonExistentClass".to_string(),
            backdrop: SavedAttr::Value(0),
            corner: SavedAttr::Value(0),
            border_color: SavedAttr::UseWindowsDefault,
            dark_mode: SavedAttr::Value(0),
        });

        let report = restore_all(&snap, &logger);
        assert_eq!(report.skipped_closed, 1);
        assert_eq!(report.restored, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_restore_skips_mismatched_pid_or_class() {
        let (dir, logger) = make_temp_logger("mismatch");
        let desktop_hwnd = unsafe { GetDesktopWindow() }.0 as isize;

        let mut snap = SnapshotFile::default();
        snap.upsert(WindowSnapshot {
            hwnd: desktop_hwnd,
            pid: u32::MAX - 1, // Deliberately wrong PID
            window_class: "WrongWindowClass".to_string(),
            backdrop: SavedAttr::Value(0),
            corner: SavedAttr::Value(0),
            border_color: SavedAttr::UseWindowsDefault,
            dark_mode: SavedAttr::Value(0),
        });

        let report = restore_all(&snap, &logger);
        assert_eq!(report.skipped_mismatch, 1);
        assert_eq!(report.restored, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_daemon_pid_check_rejects_nonexistent_pid() {
        assert_eq!(lookup_glass_daemon_start_time(999_999), None);
    }

    #[test]
    fn test_restore_reverts_changed_dwm_attribute_on_own_window() {
        let (dir, logger) = make_temp_logger("positive_revert");
        let hwnd = create_test_window();

        // 1. Set a known starting corner preference (DWMWCP_DONOTROUND = 1) before snapshotting
        //    so we can deterministically observe a change and its revert.
        let initial_corner: u32 = 1;
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &initial_corner as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .expect("set initial corner preference");
        }

        // 2. Snapshot the window.
        let entry = snapshot_single_window(hwnd.0 as isize, &logger)
            .expect("snapshot own test window");
        assert_eq!(entry.corner, SavedAttr::Value(initial_corner));

        let mut snap = SnapshotFile::default();
        snap.upsert(entry);

        // 3. Mutate the corner preference to DWMWCP_ROUND = 2.
        let modified_corner: u32 = 2;
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &modified_corner as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .expect("modify corner preference");
        }

        // 4. Run restore_all() and read the attribute back via DwmGetWindowAttribute.
        let report = restore_all(&snap, &logger);
        assert_eq!(report.restored, 1);

        let mut read_back: u32 = 0;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &mut read_back as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .expect("read back corner preference");
            let _ = DestroyWindow(hwnd);
        }

        assert_eq!(
            read_back, initial_corner,
            "restore_all() must revert DWMWA_WINDOW_CORNER_PREFERENCE to the snapshotted value"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
