//! Native Win32 hidden message window, system tray icon, and `GetMessageW` event loop.
//!
//! Re-entrancy safety rules:
//! - NEVER hold a `RefCell` borrow of `STATE` across any Win32 call that can pump
//!   messages or re-enter `tray_wnd_proc` (`SetForegroundWindow`, `TrackPopupMenu`,
//!   `Shell_NotifyIconW`, `ShellExecuteW`, `DestroyWindow`, `PostQuitMessage`).
//! - Always use `try_borrow_mut()` in `tray_wnd_proc`; if already borrowed, log a
//!   warning via `EMERGENCY_PATHS` and ignore the message rather than panicking.
//! - Wrap `tray_wnd_proc` in `catch_unwind` so a panic never crosses `extern "system"`
//!   (which would abort without restoring windows).

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;

use glass_core::config::{
    atomic_write_json, load_json_or_default, BackdropStyle, Config, DataPaths, ThemeMode,
};
use glass_core::logger::Logger;
use glass_core::snapshot::SnapshotFile;
use glass_dwm::hook::{WinEventWatcher, WM_GLASS_WINDOW_EVENT};
use glass_dwm::restore::restore_all;
use glass_dwm::theme::{apply_theme_all, apply_theme_to_window};
use glass_dwm::win32::is_styleable_window;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, LoadIconW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, TrackPopupMenu, TranslateMessage,
    IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, SW_SHOWNORMAL,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND,
    WM_DESTROY, WM_ENDSESSION, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 2;
const TRAY_ICON_ID: u32 = 1;
const EMERGENCY_LOG_MAX_BYTES: u64 = 1024 * 1024;

// Menu command IDs.
const ID_RESTORE: usize = 1001;
const ID_TOGGLE_PAUSE: usize = 1002;
const ID_THEME_DARK: usize = 1003;
const ID_THEME_LIGHT: usize = 1004;
const ID_BACKDROP_ACRYLIC: usize = 1005;
const ID_BACKDROP_MICA: usize = 1006;
const ID_BACKDROP_TABBED: usize = 1007;
const ID_OPEN_LOG: usize = 1008;
const ID_EXIT: usize = 1009;

/// Stores the hidden tray window HWND so Ctrl+C can post `WM_CLOSE` cleanly.
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
/// Registered `"TaskbarCreated"` message ID (stored atomically to avoid borrowing `STATE`).
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
/// Copy of `DataPaths` accessible even if `STATE` is currently borrowed or panicked.
static EMERGENCY_PATHS: Mutex<Option<DataPaths>> = Mutex::new(None);

/// State owned exclusively by the main Win32 message-loop thread.
struct TrayState {
    paths: DataPaths,
    logger: Logger,
    config: Config,
    snapshot: SnapshotFile,
    paused: bool,
}

/// Plain copy of the fields needed to render the popup menu (no `RefCell` borrow held).
#[derive(Debug, Clone, Copy)]
struct MenuSnapshot {
    paused: bool,
    theme_mode: ThemeMode,
    backdrop: BackdropStyle,
}

thread_local! {
    static STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn set_emergency_paths(paths: Option<DataPaths>) {
    let mut guard = match EMERGENCY_PATHS.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    *guard = paths;
}

fn get_emergency_paths() -> Option<DataPaths> {
    let guard = match EMERGENCY_PATHS.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.clone()
}

/// Logs a warning without borrowing `STATE` (safe during re-entrancy or panic recovery).
fn log_emergency_warn(msg: &str) {
    if let Some(paths) = get_emergency_paths() {
        if let Ok(logger) = Logger::new(paths.log_file, EMERGENCY_LOG_MAX_BYTES) {
            logger.warn(msg);
        }
    }
}

/// Restores all snapshotted windows from disk without borrowing `STATE`.
fn emergency_restore_from_disk(reason: &str) {
    if let Some(paths) = get_emergency_paths() {
        if let Ok(logger) = Logger::new(paths.log_file.clone(), EMERGENCY_LOG_MAX_BYTES) {
            logger.warn(reason);
            let snapshot: SnapshotFile = load_json_or_default(&paths.snapshot_file, &logger);
            let _ = restore_all(&snapshot, &logger);
        }
    }
}

/// Runs `f` with a short-lived mutable borrow of `STATE` via `try_borrow_mut()`.
/// If `STATE` is already borrowed (re-entrant Win32 message), logs a warning and
/// returns `None` instead of panicking.
fn with_state_mut<R, F: FnOnce(&mut TrayState) -> R>(context: &str, f: F) -> Option<R> {
    STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut borrow) => borrow.as_mut().map(f),
        Err(_) => {
            log_emergency_warn(&format!(
                "Re-entrant TrayState borrow ignored in {context} (already borrowed)"
            ));
            None
        }
    })
}

fn make_notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_CALLBACK,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        ..Default::default()
    };

    let tip = "GlassShell — Liquid Glass (Safe-First)";
    for (dst, src) in nid.szTip.iter_mut().zip(tip.encode_utf16()) {
        *dst = src;
    }
    nid
}

fn add_tray_icon(hwnd: HWND) {
    let nid = make_notify_data(hwnd);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// Posts `WM_CLOSE` to the hidden tray window (safe to call from Ctrl+C handler).
pub fn request_tray_shutdown() {
    let raw = TRAY_HWND.load(Ordering::Relaxed);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(HWND(raw as *mut c_void), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Displays the tray popup menu using `TPM_RETURNCMD` and returns the selected
/// command ID (`0` if dismissed). Must be called with NO `STATE` borrow held.
fn show_context_menu(hwnd: HWND, snap: MenuSnapshot) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };

        let append = |id: usize, label: &str, checked: bool| {
            let wide = to_wide(label);
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
        };

        append(ID_RESTORE, "Restore Windows", false);
        let pause_label = if snap.paused {
            "Resume Effects"
        } else {
            "Pause Effects"
        };
        append(ID_TOGGLE_PAUSE, pause_label, snap.paused);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        append(
            ID_THEME_DARK,
            "Theme: Dark",
            snap.theme_mode == ThemeMode::Dark,
        );
        append(
            ID_THEME_LIGHT,
            "Theme: Light",
            snap.theme_mode == ThemeMode::Light,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        append(
            ID_BACKDROP_ACRYLIC,
            "Backdrop: Acrylic",
            snap.backdrop == BackdropStyle::Acrylic,
        );
        append(
            ID_BACKDROP_MICA,
            "Backdrop: Mica",
            snap.backdrop == BackdropStyle::Mica,
        );
        append(
            ID_BACKDROP_TABBED,
            "Backdrop: Tabbed",
            snap.backdrop == BackdropStyle::Tabbed,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        append(ID_OPEN_LOG, "Open Log", false);
        append(ID_EXIT, "Exit (Restores Windows)", false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        // TPM_RETURNCMD returns the chosen menu item ID directly instead of posting WM_COMMAND.
        let selected = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        if selected.0 > 0 {
            selected.0 as usize
        } else {
            0
        }
    }
}

/// Handles a menu command with NO `STATE` borrow held across Win32 calls.
fn handle_menu_command(hwnd: HWND, cmd_id: usize) {
    match cmd_id {
        ID_RESTORE => {
            with_state_mut("ID_RESTORE", |state| {
                state.paused = true;
                let _ = restore_all(&state.snapshot, &state.logger);
            });
        }
        ID_TOGGLE_PAUSE => {
            with_state_mut("ID_TOGGLE_PAUSE", |state| {
                if state.paused {
                    state.paused = false;
                    let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                    let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                    state.logger.info("Effects resumed by user");
                } else {
                    state.paused = true;
                    let _ = restore_all(&state.snapshot, &state.logger);
                    state.logger.info("Effects paused by user (windows restored)");
                }
            });
        }
        ID_THEME_DARK => {
            with_state_mut("ID_THEME_DARK", |state| {
                state.config.theme_mode = ThemeMode::Dark;
                if !state.paused {
                    let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                    let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                }
            });
        }
        ID_THEME_LIGHT => {
            with_state_mut("ID_THEME_LIGHT", |state| {
                state.config.theme_mode = ThemeMode::Light;
                if !state.paused {
                    let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                    let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                }
            });
        }
        ID_BACKDROP_ACRYLIC => {
            with_state_mut("ID_BACKDROP_ACRYLIC", |state| {
                state.config.backdrop = BackdropStyle::Acrylic;
                if !state.paused {
                    let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                    let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                }
            });
        }
        ID_BACKDROP_MICA => {
            with_state_mut("ID_BACKDROP_MICA", |state| {
                state.config.backdrop = BackdropStyle::Mica;
                if !state.paused {
                    let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                    let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                }
            });
        }
        ID_BACKDROP_TABBED => {
            with_state_mut("ID_BACKDROP_TABBED", |state| {
                state.config.backdrop = BackdropStyle::Tabbed;
                if !state.paused {
                    let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                    let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                }
            });
        }
        ID_OPEN_LOG => {
            // Copy path out and drop the borrow BEFORE calling ShellExecuteW.
            let log_path: Option<PathBuf> =
                with_state_mut("ID_OPEN_LOG", |state| state.paths.log_file.clone());
            if let Some(path) = log_path {
                let verb = to_wide("open");
                let file = to_wide(&path.to_string_lossy());
                unsafe {
                    let _ = ShellExecuteW(
                        hwnd,
                        PCWSTR(verb.as_ptr()),
                        PCWSTR(file.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                }
            }
        }
        ID_EXIT => {
            // Restore windows inside short borrow, then drop borrow BEFORE Win32 cleanup.
            with_state_mut("ID_EXIT", |state| {
                let _ = restore_all(&state.snapshot, &state.logger);
            });
            remove_tray_icon(hwnd);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

/// Core message dispatcher (runs inside `catch_unwind` from `tray_wnd_proc`).
fn dispatch_tray_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> bool {
    let taskbar_msg = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
    if taskbar_msg != 0 && msg == taskbar_msg {
        // Log inside a short borrow, drop borrow, THEN call Shell_NotifyIconW.
        with_state_mut("TaskbarCreated", |state| {
            state
                .logger
                .info("TaskbarCreated received (explorer.exe restart); re-creating tray icon");
        });
        add_tray_icon(hwnd);
        return true;
    }

    match msg {
        WM_GLASS_WINDOW_EVENT => {
            with_state_mut("WM_GLASS_WINDOW_EVENT", |state| {
                if !state.paused {
                    let target_hwnd = wparam.0 as isize;
                    if is_styleable_window(target_hwnd) {
                        let prev_len = state.snapshot.windows.len();
                        let _ = apply_theme_to_window(
                            target_hwnd,
                            &state.config,
                            &mut state.snapshot,
                            &state.logger,
                        );
                        if state.snapshot.windows.len() != prev_len {
                            let _ =
                                atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                        }
                    }
                }
            });
            true
        }
        WM_TRAY_CALLBACK => {
            let event = lparam.0 as u32;
            if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                // Copy menu state and DROP the borrow before calling SetForegroundWindow/TrackPopupMenu.
                let menu_snap = with_state_mut("WM_TRAY_CALLBACK", |state| MenuSnapshot {
                    paused: state.paused,
                    theme_mode: state.config.theme_mode,
                    backdrop: state.config.backdrop,
                });
                if let Some(snap) = menu_snap {
                    let cmd_id = show_context_menu(hwnd, snap);
                    if cmd_id != 0 {
                        handle_menu_command(hwnd, cmd_id);
                    }
                }
            }
            true
        }
        WM_COMMAND => {
            let cmd_id = wparam.0 & 0xFFFF;
            handle_menu_command(hwnd, cmd_id);
            true
        }
        WM_CLOSE => {
            with_state_mut("WM_CLOSE", |state| {
                let _ = restore_all(&state.snapshot, &state.logger);
            });
            remove_tray_icon(hwnd);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            true
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                with_state_mut("WM_ENDSESSION", |state| {
                    state.logger.info("WM_ENDSESSION received; restoring windows");
                    let _ = restore_all(&state.snapshot, &state.logger);
                });
            }
            true
        }
        WM_DESTROY => {
            // No STATE borrow needed here — safe even when triggered synchronously by DestroyWindow.
            remove_tray_icon(hwnd);
            unsafe {
                PostQuitMessage(0);
            }
            true
        }
        _ => false,
    }
}

/// Runs `f` inside `catch_unwind`; on panic, logs and restores windows from disk
/// instead of letting a panic cross the `extern "system"` FFI boundary (which aborts).
fn run_wnd_proc_guarded<F: FnOnce() -> LRESULT>(f: F) -> LRESULT {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(_) => {
            emergency_restore_from_disk(
                "PANIC caught inside tray_wnd_proc — restored windows safely instead of aborting",
            );
            LRESULT(0)
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    run_wnd_proc_guarded(|| {
        if dispatch_tray_message(hwnd, msg, wparam, lparam) {
            LRESULT(0)
        } else {
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    })
}

/// Starts the hidden Win32 tray window, attaches `WinEventWatcher`, and runs the
/// blocking `GetMessageW` loop until exit.
pub fn run_tray_loop(
    paths: DataPaths,
    logger: Logger,
    config: Config,
    snapshot: SnapshotFile,
) -> io::Result<()> {
    let class_name = to_wide("GlassShellTrayHiddenWindow");
    let title = to_wide("GlassShellDaemon");
    let taskbar_msg_name = to_wide("TaskbarCreated");

    let taskbar_created_msg =
        unsafe { RegisterWindowMessageW(PCWSTR(taskbar_msg_name.as_ptr())) };
    TASKBAR_CREATED_MSG.store(taskbar_created_msg, Ordering::Relaxed);
    set_emergency_paths(Some(paths.clone()));

    let hwnd = unsafe {
        let hinstance = GetModuleHandleW(None).map_err(|e| io::Error::other(e.to_string()))?;
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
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
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )
        .map_err(|e| io::Error::other(e.to_string()))?
    };

    TRAY_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(TrayState {
            paths,
            logger,
            config,
            snapshot,
            paused: false,
        });
    });

    add_tray_icon(hwnd);

    // Hold the WinEventWatcher for the entire message loop lifetime; Drop unhooks it cleanly.
    let _watcher = WinEventWatcher::start(hwnd.0 as isize)?;

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    TRAY_HWND.store(0, Ordering::Relaxed);
    TASKBAR_CREATED_MSG.store(0, Ordering::Relaxed);
    STATE.with(|cell| {
        *cell.borrow_mut() = None;
    });
    set_emergency_paths(None);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_paths(name: &str) -> (PathBuf, DataPaths, Logger) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("glassshell_tray_{name}_{nanos}"));
        fs::create_dir_all(&dir).expect("create temp dir");
        let paths = DataPaths::new(dir.clone());
        let logger = Logger::new(paths.log_file.clone(), 64 * 1024).expect("init logger");
        (dir, paths, logger)
    }

    #[test]
    fn test_reentrant_try_borrow_mut_logs_and_does_not_panic() {
        let (dir, paths, logger) = make_temp_paths("reentrant");
        set_emergency_paths(Some(paths.clone()));

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(TrayState {
                paths: paths.clone(),
                logger,
                config: Config::default(),
                snapshot: SnapshotFile::default(),
                paused: false,
            });
        });

        // Hold an active mutable borrow (simulating an outer handler) and attempt a re-entrant call.
        let reentrant_result = STATE.with(|cell| {
            let _outer_borrow = cell.borrow_mut();
            with_state_mut("test_reentrant_ctx", |_state| 42)
        });

        // Must return None (ignored safely) instead of panicking with "already borrowed".
        assert_eq!(reentrant_result, None);

        let log_text = fs::read_to_string(&paths.log_file).expect("read log");
        assert!(
            log_text.contains("Re-entrant TrayState borrow ignored in test_reentrant_ctx"),
            "expected re-entrancy warning in log, got: {log_text}"
        );

        STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
        set_emergency_paths(None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_catch_unwind_boundary_absorbs_panic_and_logs() {
        let (dir, paths, _logger) = make_temp_paths("catch_unwind");
        set_emergency_paths(Some(paths.clone()));

        let res = run_wnd_proc_guarded(|| -> LRESULT {
            panic!("simulated panic inside tray_wnd_proc");
        });

        assert_eq!(res, LRESULT(0));
        let log_text = fs::read_to_string(&paths.log_file).expect("read log");
        assert!(
            log_text.contains("PANIC caught inside tray_wnd_proc"),
            "expected panic recovery entry in log, got: {log_text}"
        );

        set_emergency_paths(None);
        let _ = fs::remove_dir_all(&dir);
    }
}
