//! Native Win32 system tray icon and global kill-switch hotkey (**Ctrl+Alt+Shift+R**).
//!
//! Re-entrancy safety rules (learned from Phase 1):
//! 1. NEVER hold a `RefCell` borrow across ANY Win32 call that can pump messages
//!    (`SetForegroundWindow`, `TrackPopupMenu`, `Shell_NotifyIconW`, `ShellExecuteW`,
//!    `DestroyWindow`, `RegisterHotKey`).
//! 2. Use `TPM_RETURNCMD` on `TrackPopupMenu`, then dispatch the chosen command
//!    after the menu returns with zero borrows held.
//! 3. Use `try_borrow_mut()` in the window procedure; if already borrowed, log and
//!    ignore instead of panicking.
//! 4. Wrap the window procedure body in `catch_unwind` so a panic restores Windows,
//!    logs, and never aborts silently.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW, MF_CHECKED,
    MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SW_SHOWNORMAL, SetForegroundWindow, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_ENDSESSION, WM_HOTKEY, WM_NULL, WM_QUERYENDSESSION, WM_RBUTTONUP, WNDCLASSW,
    WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows_core::{PCWSTR, w};

use crate::config::{DataPaths, GlassConfig, load_config, save_config};
use crate::logger::{Logger, append_emergency_line};
use crate::restore::{DOCK_PIPE_APP, restore_windows};

const WM_TRAY_ICON: u32 = WM_APP + 1;
const TRAY_UID: u32 = 1;
const HOTKEY_RESTORE_ID: i32 = 1;
/// Virtual-key code for 'R' (Ctrl+Alt+Shift+R).
const VK_R: u32 = 0x52;

const CMD_TOGGLE_ISLAND: u32 = 1001;
const CMD_TOGGLE_WIN12_DOCK: u32 = 1002;
const CMD_TOGGLE_MERGED_DOCK: u32 = 1006;
const CMD_OPEN_SETTINGS: u32 = 1007;
const CMD_RESTORE_NOW: u32 = 1003;
const CMD_OPEN_LOG: u32 = 1004;
const CMD_EXIT: u32 = 1005;

/// Stored outside `RefCell` so `WM_DESTROY`, `TaskbarCreated`, and Ctrl+C handlers
/// never need to borrow `STATE`.
static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static EMERGENCY_PATHS: Mutex<Option<DataPaths>> = Mutex::new(None);

struct TrayState {
    paths: DataPaths,
    config: GlassConfig,
    logger: Logger,
}

thread_local! {
    static STATE: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

/// Snapshot copied out of `TrayState` before calling `TrackPopupMenu` so no
/// `RefCell` borrow is held while the menu pumps messages.
#[derive(Clone, Copy)]
struct MenuSnapshot {
    island_enabled: bool,
    win12_dock_look: bool,
    merged_dock_enabled: bool,
}

/// Stores `paths` for emergency panic/re-entrancy logging and restore.
pub fn set_emergency_paths(paths: DataPaths) {
    if let Ok(mut guard) = EMERGENCY_PATHS.lock() {
        *guard = Some(paths);
    }
}

/// Posts `WM_CLOSE` to the tray window from another thread (e.g., Ctrl+C handler).
pub fn request_shutdown() {
    let raw = TRAY_HWND.load(Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}

/// Runs the Win32 message loop for the tray icon and global hotkey until exit.
pub fn run(paths: DataPaths, logger: Logger) -> Result<(), String> {
    set_emergency_paths(paths.clone());
    let config = load_config(&paths.config_file);

    STATE.with(|cell| {
        *cell.borrow_mut() = Some(TrayState {
            paths: paths.clone(),
            config,
            logger,
        });
    });

    let class_name = w!("GlassShellGuardTray");
    let hinstance = unsafe { GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW: {e}"))? };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }

    let tb_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    TASKBAR_CREATED_MSG.store(tb_msg, Ordering::SeqCst);

    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("GlassShell Guard"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .map_err(|e| format!("CreateWindowExW: {e}"))?
    };
    TRAY_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

    add_tray_icon(hwnd);

    // Register global kill-switch hotkey: Ctrl+Alt+Shift+R.
    let mods = HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0 | MOD_SHIFT.0 | MOD_NOREPEAT.0);
    let hk_ok = unsafe { RegisterHotKey(Some(hwnd), HOTKEY_RESTORE_ID, mods, VK_R).is_ok() };
    with_state_mut("hotkey_register", |st| {
        if hk_ok {
            st.logger.info("Registered kill-switch hotkey Ctrl+Alt+Shift+R");
        } else {
            st.logger.warn("Could not register hotkey Ctrl+Alt+Shift+R (already in use?); tray menu still active");
        }
    });

    // Standard Win32 message loop.
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_RESTORE_ID);
    }

    TRAY_HWND.store(0, Ordering::SeqCst);
    STATE.with(|cell| {
        *cell.borrow_mut() = None;
    });
    Ok(())
}

/// Borrows `STATE` mutably using `try_borrow_mut()`. If already borrowed
/// (re-entrant Win32 callback), logs and returns `None` instead of panicking.
fn with_state_mut<R>(context: &str, f: impl FnOnce(&mut TrayState) -> R) -> Option<R> {
    STATE.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => guard.as_mut().map(f),
        Err(_) => {
            log_emergency(
                "WARN",
                &format!("Skipped re-entrant TrayState borrow in {context}"),
            );
            None
        }
    })
}

fn log_emergency(level: &str, msg: &str) {
    if let Ok(guard) = EMERGENCY_PATHS.lock()
        && let Some(paths) = guard.as_ref()
    {
        append_emergency_line(&paths.log_file, level, msg);
    }
}

fn emergency_restore_from_disk(reason: &str) {
    let paths = EMERGENCY_PATHS.lock().ok().and_then(|g| g.clone());
    if let Some(paths) = paths {
        append_emergency_line(&paths.log_file, "ERROR", reason);
        let _ = restore_windows(&paths, None);
    }
}

/// Runs `f` inside `catch_unwind` so panics inside `extern "system"` never
/// trigger a silent non-unwinding abort.
fn run_wnd_proc_guarded<F>(f: F) -> LRESULT
where
    F: FnOnce() -> LRESULT,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(res) => res,
        Err(_) => {
            emergency_restore_from_disk("Panic caught in tray_wnd_proc; running emergency restore");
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
        let tb_created = TASKBAR_CREATED_MSG.load(Ordering::Relaxed);
        if tb_created != 0 && msg == tb_created {
            // Explorer restarted; re-register the tray icon without holding any borrow.
            add_tray_icon(hwnd);
            with_state_mut("TaskbarCreated", |st| {
                st.logger.info("TaskbarCreated received; re-added tray icon");
            });
            return LRESULT(0);
        }

        match msg {
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_RESTORE_ID {
                    trigger_restore_action("hotkey Ctrl+Alt+Shift+R");
                }
                LRESULT(0)
            }
            WM_TRAY_ICON => {
                if lparam.0 as u32 == WM_RBUTTONUP {
                    // 1. Reload latest glassshell.json so we never show stale state if Settings changed it.
                    let snap = with_state_mut("menu_snapshot", |st| {
                        st.config = load_config(&st.paths.config_file);
                        MenuSnapshot {
                            island_enabled: st.config.island_enabled,
                            win12_dock_look: st.config.win12_dock_look,
                            merged_dock_enabled: st.config.merged_dock_enabled,
                        }
                    });
                    // 2. Show menu with TPM_RETURNCMD (no RefCell borrow held!).
                    if let Some(snap) = snap
                        && let Some(cmd) = show_context_menu(hwnd, snap)
                    {
                        // 3. Handle command after menu returns.
                        handle_menu_command(hwnd, cmd);
                    }
                }
                LRESULT(0)
            }
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    trigger_restore_action("WM_ENDSESSION");
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                trigger_restore_action("WM_CLOSE");
                remove_tray_icon(hwnd);
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                // Touch no RefCell borrow here.
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    })
}

fn trigger_restore_action(source: &str) {
    // Copy paths out, drop borrow, then run Win32 restore calls.
    let paths = with_state_mut("restore_paths", |st| {
        st.logger
            .info(&format!("Kill switch triggered via {source}"));
        st.paths.clone()
    });
    if let Some(paths) = paths {
        let report = restore_windows(&paths, None);
        with_state_mut("restore_report", |st| {
            st.logger.info(&format!(
                "Restore complete: dock_pipe={}, dock_killed={}, taskbars_shown={}/{}, settings_restored={}, explorer_started={}, errors={}",
                report.dock_stopped_via_pipe,
                report.dock_killed_fallback,
                report.taskbars_shown,
                report.taskbars_checked,
                report.dock_settings_restored,
                report.explorer_started,
                report.errors.len()
            ));
        });
    }
}

fn handle_menu_command(hwnd: HWND, cmd: u32) {
    match cmd {
        CMD_TOGGLE_ISLAND => {
            let enabled = with_state_mut("toggle_island", |st| {
                st.config = load_config(&st.paths.config_file);
                st.config.island_enabled = !st.config.island_enabled;
                let _ = save_config(&st.paths.config_file, &st.config);
                st.logger.info(&format!(
                    "island_enabled = {}",
                    st.config.island_enabled
                ));
                st.config.island_enabled
            });
            if let Some(is_on) = enabled {
                notify_or_start_dock(is_on);
            }
        }
        CMD_TOGGLE_WIN12_DOCK => {
            let enabled = with_state_mut("toggle_win12_dock", |st| {
                st.config = load_config(&st.paths.config_file);
                st.config.win12_dock_look = !st.config.win12_dock_look;
                let _ = save_config(&st.paths.config_file, &st.config);
                st.logger.info(&format!(
                    "win12_dock_look = {}",
                    st.config.win12_dock_look
                ));
                st.config.win12_dock_look
            });
            if let Some(is_on) = enabled {
                notify_or_start_dock(is_on);
            }
        }
        CMD_TOGGLE_MERGED_DOCK => {
            let enabled = with_state_mut("toggle_merged_dock", |st| {
                st.config = load_config(&st.paths.config_file);
                st.config.merged_dock_enabled = !st.config.merged_dock_enabled;
                let _ = save_config(&st.paths.config_file, &st.config);
                st.logger.info(&format!(
                    "merged_dock_enabled = {}",
                    st.config.merged_dock_enabled
                ));
                st.config.merged_dock_enabled
            });
            if let Some(is_on) = enabled {
                notify_or_start_dock(is_on);
            }
        }
        CMD_OPEN_SETTINGS => {
            spawn_app_with_arg("--settings=animations");
        }
        CMD_RESTORE_NOW => {
            trigger_restore_action("tray menu Restore Windows");
        }
        CMD_OPEN_LOG => {
            let log_path: Option<PathBuf> =
                with_state_mut("open_log", |st| st.paths.log_file.clone());
            if let Some(path) = log_path {
                open_file_in_shell(&path);
            }
        }
        CMD_EXIT => {
            trigger_restore_action("tray menu Exit");
            remove_tray_icon(hwnd);
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        _ => {}
    }
}

fn show_context_menu(hwnd: HWND, snap: MenuSnapshot) -> Option<u32> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        let island_flags = MF_STRING | if snap.island_enabled { MF_CHECKED } else { MF_UNCHECKED };
        let dock_flags = MF_STRING | if snap.win12_dock_look { MF_CHECKED } else { MF_UNCHECKED };
        let merged_flags =
            MF_STRING | if snap.merged_dock_enabled { MF_CHECKED } else { MF_UNCHECKED };

        let _ = AppendMenuW(
            menu,
            island_flags,
            CMD_TOGGLE_ISLAND as usize,
            w!("Dynamic Island (Top Center)"),
        );
        let _ = AppendMenuW(
            menu,
            merged_flags,
            CMD_TOGGLE_MERGED_DOCK as usize,
            w!("Merged GlassShell Dock (Replaces Taskbar)"),
        );
        let _ = AppendMenuW(
            menu,
            dock_flags,
            CMD_TOGGLE_WIN12_DOCK as usize,
            w!("Win12 Dock Look (Upstream Preset)"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_SETTINGS as usize,
            w!("Open GlassShell Settings (Animations)"),
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_RESTORE_NOW as usize,
            w!("Restore Windows (Ctrl+Alt+Shift+R)"),
        );
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_LOG as usize, w!("Open Log"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_EXIT as usize,
            w!("Exit (Restores Windows)"),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        let flags = TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD;
        let chosen = TrackPopupMenu(menu, flags, pt.x, pt.y, Some(0), hwnd, None).0 as u32;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);

        if chosen == 0 { None } else { Some(chosen) }
    }
}

fn add_tray_icon(hwnd: HWND) {
    unsafe {
        let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: icon,
            ..Default::default()
        };
        let tip: Vec<u16> = "GlassShell Guard (Ctrl+Alt+Shift+R to Restore)"
            .encode_utf16()
            .collect();
        let n = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND) {
    unsafe {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn open_file_in_shell(path: &std::path::Path) {
    let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide.push(0);
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Resolves the main UI executable: unified `GlassShell.exe` if we are running inside it,
/// or a sibling `rustyfiles.exe` when running as standalone `gs-guard.exe`.
fn resolve_app_exe() -> Option<PathBuf> {
    let me = std::env::current_exe().ok()?;
    let stem = me.file_stem()?.to_string_lossy();
    if !stem.eq_ignore_ascii_case("gs-guard") {
        return Some(me);
    }
    let sibling = me.with_file_name("rustyfiles.exe");
    sibling.exists().then_some(sibling)
}

/// Launches the main GlassShell UI/dock executable in a detached process without holding any borrow.
fn spawn_app_with_arg(arg: &str) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let Some(exe) = resolve_app_exe() else {
        return;
    };
    let _ = std::process::Command::new(exe)
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn();
}

/// Tells the running dock to reload `glassshell.json`; if the dock was stopped (e.g. after
/// Restore Windows) and the user just turned a feature ON, starts `--dock` automatically.
fn notify_or_start_dock(start_if_missing: bool) {
    if !rf_win::single_instance::send_to(DOCK_PIPE_APP, "reload") && start_if_missing {
        spawn_app_with_arg("--dock");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that swap the process-global `EMERGENCY_PATHS`.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn reentrant_try_borrow_mut_logs_and_does_not_panic() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "gs-guard-tray-reenter-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = DataPaths::from_root(dir.clone());
        paths.ensure_dir().unwrap();
        set_emergency_paths(paths.clone());

        STATE.with(|cell| {
            *cell.borrow_mut() = Some(TrayState {
                paths: paths.clone(),
                config: GlassConfig::default(),
                logger: Logger::open(paths.log_file.clone()),
            });

            // Hold an outer mutable borrow to simulate a re-entrant callback.
            let _outer = cell.borrow_mut();
            let res = with_state_mut("unit_test_reentry", |_| 42);
            assert!(res.is_none(), "must skip instead of panicking");
        });

        STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
        let log_text = std::fs::read_to_string(&paths.log_file).unwrap();
        assert!(log_text.contains("unit_test_reentry"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn catch_unwind_boundary_absorbs_panic_and_logs() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "gs-guard-tray-unwind-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let paths = DataPaths::from_root(dir.clone());
        paths.ensure_dir().unwrap();
        set_emergency_paths(paths.clone());

        let res = run_wnd_proc_guarded(|| -> LRESULT {
            panic!("simulated tray callback panic");
        });
        assert_eq!(res.0, 0);
        let log_text = std::fs::read_to_string(&paths.log_file).unwrap();
        assert!(log_text.contains("Panic caught in tray_wnd_proc"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
