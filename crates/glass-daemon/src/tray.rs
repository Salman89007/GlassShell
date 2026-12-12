//! Native Win32 hidden message window, system tray icon, and `GetMessageW` event loop.
//!
//! Zero polling, zero WebView2 overhead: the thread sleeps inside `GetMessageW` until
//! a tray click, `SetWinEventHook` window event, `TaskbarCreated` (explorer restart),
//! or `WM_ENDSESSION` arrives.

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicIsize, Ordering};

use glass_core::config::{atomic_write_json, BackdropStyle, Config, DataPaths, ThemeMode};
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
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY,
    WM_ENDSESSION, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 2;
const TRAY_ICON_ID: u32 = 1;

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

/// State owned exclusively by the main Win32 message-loop thread.
struct TrayState {
    paths: DataPaths,
    logger: Logger,
    config: Config,
    snapshot: SnapshotFile,
    paused: bool,
    taskbar_created_msg: u32,
}

thread_local! {
    static STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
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

fn show_context_menu(hwnd: HWND, state: &TrayState) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };

        let append = |id: usize, label: &str, checked: bool| {
            let wide = to_wide(label);
            let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
        };

        append(ID_RESTORE, "Restore Windows", false);
        let pause_label = if state.paused {
            "Resume Effects"
        } else {
            "Pause Effects"
        };
        append(ID_TOGGLE_PAUSE, pause_label, state.paused);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        append(
            ID_THEME_DARK,
            "Theme: Dark",
            state.config.theme_mode == ThemeMode::Dark,
        );
        append(
            ID_THEME_LIGHT,
            "Theme: Light",
            state.config.theme_mode == ThemeMode::Light,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        append(
            ID_BACKDROP_ACRYLIC,
            "Backdrop: Acrylic",
            state.config.backdrop == BackdropStyle::Acrylic,
        );
        append(
            ID_BACKDROP_MICA,
            "Backdrop: Mica",
            state.config.backdrop == BackdropStyle::Mica,
        );
        append(
            ID_BACKDROP_TABBED,
            "Backdrop: Tabbed",
            state.config.backdrop == BackdropStyle::Tabbed,
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

        append(ID_OPEN_LOG, "Open Log", false);
        append(ID_EXIT, "Exit (Restores Windows)", false);

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

fn handle_menu_command(hwnd: HWND, cmd_id: usize, state: &mut TrayState) {
    match cmd_id {
        ID_RESTORE => {
            state.paused = true;
            let _ = restore_all(&state.snapshot, &state.logger);
        }
        ID_TOGGLE_PAUSE => {
            if state.paused {
                // Resume Effects: re-apply theme and re-enable hook styling.
                state.paused = false;
                let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
                state.logger.info("Effects resumed by user");
            } else {
                // Pause Effects: restore_all() and stop hook styling.
                state.paused = true;
                let _ = restore_all(&state.snapshot, &state.logger);
                state.logger.info("Effects paused by user (windows restored)");
            }
        }
        ID_THEME_DARK => {
            state.config.theme_mode = ThemeMode::Dark;
            if !state.paused {
                let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
            }
        }
        ID_THEME_LIGHT => {
            state.config.theme_mode = ThemeMode::Light;
            if !state.paused {
                let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
            }
        }
        ID_BACKDROP_ACRYLIC => {
            state.config.backdrop = BackdropStyle::Acrylic;
            if !state.paused {
                let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
            }
        }
        ID_BACKDROP_MICA => {
            state.config.backdrop = BackdropStyle::Mica;
            if !state.paused {
                let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
            }
        }
        ID_BACKDROP_TABBED => {
            state.config.backdrop = BackdropStyle::Tabbed;
            if !state.paused {
                let _ = apply_theme_all(&state.config, &mut state.snapshot, &state.logger);
                let _ = atomic_write_json(&state.paths.snapshot_file, &state.snapshot);
            }
        }
        ID_OPEN_LOG => {
            let verb = to_wide("open");
            let file = to_wide(&state.paths.log_file.to_string_lossy());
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
        ID_EXIT => {
            let _ = restore_all(&state.snapshot, &state.logger);
            remove_tray_icon(hwnd);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = STATE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(state) = borrow.as_mut() else {
            return false;
        };

        // Re-create tray icon when explorer.exe restarts and broadcasts TaskbarCreated.
        if state.taskbar_created_msg != 0 && msg == state.taskbar_created_msg {
            state
                .logger
                .info("TaskbarCreated received (explorer.exe restart); re-creating tray icon");
            add_tray_icon(hwnd);
            return true;
        }

        match msg {
            WM_GLASS_WINDOW_EVENT => {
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
                true
            }
            WM_TRAY_CALLBACK => {
                let event = lparam.0 as u32;
                if event == WM_RBUTTONUP || event == WM_LBUTTONUP {
                    show_context_menu(hwnd, state);
                }
                true
            }
            WM_COMMAND => {
                let cmd_id = wparam.0 & 0xFFFF;
                handle_menu_command(hwnd, cmd_id, state);
                true
            }
            WM_CLOSE => {
                let _ = restore_all(&state.snapshot, &state.logger);
                remove_tray_icon(hwnd);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                true
            }
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    state.logger.info("WM_ENDSESSION received; restoring windows");
                    let _ = restore_all(&state.snapshot, &state.logger);
                }
                true
            }
            WM_DESTROY => {
                remove_tray_icon(hwnd);
                unsafe {
                    PostQuitMessage(0);
                }
                true
            }
            _ => false,
        }
    });

    if handled {
        LRESULT(0)
    } else {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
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
            taskbar_created_msg,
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
    STATE.with(|cell| {
        *cell.borrow_mut() = None;
    });

    Ok(())
}
