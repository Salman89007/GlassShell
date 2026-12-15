//! Safety, kill switch (`Ctrl+Alt+Shift+R`), crash watchdog (`--guard`), `--restore`,
//! and Windows login startup registration for GlassShell.

use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::{
    OpenProcess, TerminateProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetSystemMetrics, GetWindowThreadProcessId, PostMessageW, SystemParametersInfoW,
    SM_CXSCREEN, SM_CYSCREEN, SPIF_SENDCHANGE, SPI_GETWORKAREA, SPI_SETWORKAREA,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_APP,
};

static WATCHDOG_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn watchdog_active() -> bool {
    WATCHDOG_ACTIVE.load(Ordering::Relaxed)
}

/// Sent to the running dock window to bring up GlassShell Control Center.
pub const WM_GLASSSHELL_OPEN_UI: u32 = WM_APP + 50;
/// Sent to the running dock window to perform a clean shutdown & taskbar restore.
pub const WM_GLASSSHELL_QUIT: u32 = WM_APP + 51;
/// Hotkey ID for Ctrl+Alt+Shift+R emergency kill switch.
pub const HOTKEY_RESTORE: i32 = 0x4753;

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("GlassShell");

fn state_path(cfg_dir: &str) -> PathBuf {
    PathBuf::from(cfg_dir).join("guard_state.json")
}

pub fn get_work_area() -> Option<[i32; 4]> {
    let mut r = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut r as *mut _ as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    (ok && r.right > r.left && r.bottom > r.top).then_some([r.left, r.top, r.right, r.bottom])
}

pub fn set_work_area(rect: [i32; 4]) {
    let mut r = RECT { left: rect[0], top: rect[1], right: rect[2], bottom: rect[3] };
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some(&mut r as *mut _ as *mut _),
            SPIF_SENDCHANGE,
        );
    }
}

/// Snapshot the original work area before GlassShell hides the taskbar or registers an AppBar,
/// then launch an out-of-process `GlassShell.exe --guard <pid>` watchdog.
pub fn start_watchdog() {
    let cfg_dir = crate::config::dir();
    let _ = std::fs::create_dir_all(&cfg_dir);
    let wa = get_work_area();
    let state = json!({
        "clean_exit": false,
        "work_area": wa,
    });
    let _ = std::fs::write(state_path(&cfg_dir), state.to_string());

    let Ok(exe) = std::env::current_exe() else {
        WATCHDOG_ACTIVE.store(false, Ordering::Relaxed);
        return;
    };
    let pid = std::process::id();
    let ok = std::process::Command::new(exe)
        .args(["--guard", &pid.to_string(), &cfg_dir])
        .spawn()
        .is_ok();
    WATCHDOG_ACTIVE.store(ok, Ordering::Relaxed);
}

/// Record that GlassShell exited cleanly (normal Quit or kill switch), so `--guard` does not double-restore.
pub fn mark_clean_exit() {
    let cfg_dir = crate::config::dir();
    let path = state_path(&cfg_dir);
    let wa = read_saved_work_area(&cfg_dir);
    let state = json!({
        "clean_exit": true,
        "work_area": wa,
    });
    let _ = std::fs::create_dir_all(&cfg_dir);
    let _ = std::fs::write(path, state.to_string());
}

fn read_state(cfg_dir: &str) -> Option<Value> {
    let text = std::fs::read_to_string(state_path(cfg_dir)).ok()?;
    serde_json::from_str::<Value>(&text).ok()
}

fn read_saved_work_area(cfg_dir: &str) -> Option<[i32; 4]> {
    let v = read_state(cfg_dir)?;
    let arr = v.get("work_area")?.as_array()?;
    if arr.len() != 4 {
        return None;
    }
    Some([
        arr[0].as_i64()? as i32,
        arr[1].as_i64()? as i32,
        arr[2].as_i64()? as i32,
        arr[3].as_i64()? as i32,
    ])
}

/// Out-of-process crash watchdog (`GlassShell.exe --guard <parent_pid> [cfg_dir]`).
/// Blocks with zero CPU on the parent process handle; if the parent terminates without setting
/// `clean_exit = true`, immediately restores taskbar, work area, and stock minimize animation.
pub fn run_guard(parent_pid: u32, cfg_dir: &str) {
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) };
    if let Ok(h) = handle {
        unsafe {
            let _ = WaitForSingleObject(h, INFINITE);
            let _ = CloseHandle(h);
        }
    }
    let clean = read_state(cfg_dir)
        .and_then(|v| v.get("clean_exit").and_then(Value::as_bool))
        .unwrap_or(false);
    if !clean {
        restore_desktop(Some(cfg_dir));
    }
}

/// Restore taskbar, stock minimize animation, and saved work area (if present and still valid for
/// the current primary monitor resolution). Used by `--restore`, `--guard`, and the panic hook.
pub fn restore_desktop(cfg_dir: Option<&str>) {
    crate::taskbar::restore(true);
    crate::genie::restore_system_animation();
    if let Some(dir) = cfg_dir {
        if let Some(wa) = read_saved_work_area(dir) {
            let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
            if sw > 0 && sh > 0 && wa[0] >= 0 && wa[1] >= 0 && wa[2] <= sw && wa[3] <= sh {
                set_work_area(wa);
            }
        }
    }
}

/// Clean-shutdown desktop restoration: avoids clobbering native Windows taskbar auto-hide unless
/// `force_taskbar` is requested (kill switch / explicit restore) and avoids overwriting a possibly
/// resolution-changed work area since `Dock::shutdown` already cleanly unregistered its AppBars.
pub fn restore_desktop_clean(force_taskbar: bool) {
    crate::taskbar::restore(force_taskbar);
    crate::genie::restore_system_animation();
}

/// CLI `--restore` entry point: cleanly asks any running GlassShell instance to quit, waits briefly,
/// forcefully terminates a hung instance if needed, and unconditionally restores the Windows taskbar,
/// work area, and stock minimize animation.
pub fn run_restore() {
    let cfg_dir = crate::config::dir();
    if let Some(hwnd) = find_running_dock() {
        unsafe {
            let _ = PostMessageW(hwnd, WM_GLASSSHELL_QUIT, WPARAM(0), LPARAM(0));
        }
        for _ in 0..25 {
            std::thread::sleep(std::time::Duration::from_millis(80));
            if find_running_dock().is_none() {
                break;
            }
        }
        // If still alive (hung UI thread), terminate so it cannot re-hide the taskbar.
        if let Some(still) = find_running_dock() {
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(still, Some(&mut pid));
                if pid != 0 && pid != std::process::id() {
                    if let Ok(proc_h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                        let _ = TerminateProcess(proc_h, 1);
                        let _ = CloseHandle(proc_h);
                    }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    }
    restore_desktop(Some(&cfg_dir));
}

pub fn find_running_dock() -> Option<HWND> {
    let h = unsafe { FindWindowW(w!("GlassShellDock"), PCWSTR::null()) }.ok()?;
    (!h.0.is_null()).then_some(h)
}

/// Notify an already-running GlassShell instance to open & focus Control Center.
pub fn notify_open_ui() -> bool {
    let Some(h) = find_running_dock() else { return false };
    unsafe { PostMessageW(h, WM_GLASSSHELL_OPEN_UI, WPARAM(0), LPARAM(0)).is_ok() }
}

/// Register the global `Ctrl+Alt+Shift+R` kill switch on `hwnd`.
pub fn register_kill_switch(hwnd: HWND) -> bool {
    unsafe {
        RegisterHotKey(
            hwnd,
            HOTKEY_RESTORE,
            MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT,
            b'R' as u32,
        )
        .is_ok()
    }
}

pub fn unregister_kill_switch(hwnd: HWND) {
    unsafe {
        let _ = UnregisterHotKey(hwnd, HOTKEY_RESTORE);
    }
}

/// Whether GlassShell is registered in `HKCU\...\Run`.
pub fn at_login() -> bool {
    let mut buf = [0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
        .is_ok()
    }
}

/// Enable or disable starting GlassShell at Windows login (`--minimized` so only dock + tray appear).
pub fn set_login(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let cmd = format!("\"{}\" --minimized", exe.to_string_lossy());
            let wide: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
            let mut key = Default::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
            .is_ok()
            {
                let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
                let _ = RegSetValueExW(key, RUN_VALUE, 0, REG_SZ, Some(bytes));
                let _ = RegCloseKey(key);
            }
        } else {
            let mut key = Default::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, KEY_SET_VALUE, &mut key).is_ok() {
                let _ = RegDeleteValueW(key, RUN_VALUE);
                let _ = RegCloseKey(key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_state_round_trip() {
        let dir = std::env::temp_dir().join(format!("glassshell_guard_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let dir_s = dir.to_string_lossy().to_string();
        let state = json!({ "clean_exit": false, "work_area": [0, 0, 1920, 1032] });
        std::fs::write(state_path(&dir_s), state.to_string()).unwrap();
        assert_eq!(read_saved_work_area(&dir_s), Some([0, 0, 1920, 1032]));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
