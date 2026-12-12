//! Small, isolated Win32 FFI helpers (`windows-rs`).
//!
//! Rust note for C/C++ devs:
//! - Calling C/Win32 APIs requires an `unsafe { ... }` block because Rust cannot
//!   verify invariants inside external OS DLLs. We wrap each Win32 call in a small
//!   safe Rust function returning `Option` / `Result`.
//! - `OwnedHandle` is a tiny RAII wrapper (like a C++ unique_ptr for `HANDLE`)
//!   that calls `CloseHandle` automatically in `Drop` so handles never leak.

use std::ffi::c_void;

use glass_core::safety::LockInfo;
use windows::core::PWSTR;
use windows::Win32::Foundation::{
    CloseHandle, BOOL, FILETIME, HANDLE, HWND, LPARAM, RECT, STILL_ACTIVE,
};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, GetProcessTimes, OpenProcess,
    OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, ShowWindow, GWL_EXSTYLE, SW_SHOW, WS_EX_TOOLWINDOW,
};

/// RAII wrapper around a Win32 `HANDLE` that closes it on `Drop`.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Returns the current process ID.
pub fn current_pid() -> u32 {
    unsafe { GetCurrentProcessId() }
}

/// Returns the current process's `LockInfo` (PID + Win32 `GetProcessTimes` creation time).
pub fn current_process_lock_info() -> LockInfo {
    let pid = current_pid();
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();

    let start_time = unsafe {
        if GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
        .is_ok()
        {
            filetime_to_u64(creation)
        } else {
            0
        }
    };

    LockInfo {
        pid,
        process_start_time: start_time,
    }
}

/// Returns the executable file name (e.g. `"Notepad.exe"`) for `pid`, or `None`.
pub fn process_image_name(pid: u32) -> Option<String> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let owned = OwnedHandle(handle);

    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    unsafe {
        QueryFullProcessImageNameW(
            owned.0,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }

    let full_path = String::from_utf16_lossy(&buf[..len as usize]);
    let file_name = full_path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(&full_path)
        .to_string();
    Some(file_name)
}

/// Checks if `pid` is currently alive, belongs to `glass-daemon.exe`, and returns
/// its Win32 creation `FILETIME` as `u64` (or `None` if dead / another process).
pub fn lookup_glass_daemon_start_time(pid: u32) -> Option<u64> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let owned = OwnedHandle(handle);

    // Reject processes that have already exited (even if a handle lingers).
    let mut exit_code: u32 = 0;
    unsafe {
        GetExitCodeProcess(owned.0, &mut exit_code).ok()?;
    }
    if exit_code != STILL_ACTIVE.0 as u32 {
        return None;
    }

    // Confirm the image name matches glass-daemon.exe (defeats unrelated PID reuse).
    let name = process_image_name(pid)?;
    if !name.eq_ignore_ascii_case("glass-daemon.exe") {
        return None;
    }

    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe {
        GetProcessTimes(owned.0, &mut creation, &mut exit, &mut kernel, &mut user).ok()?;
    }

    Some(filetime_to_u64(creation))
}

/// Reads `(pid, window_class)` for a live `HWND`, or `None` if `!IsWindow(hwnd)`.
/// Never reads or returns window titles (privacy rule).
pub fn read_window_identity(hwnd: isize) -> Option<(u32, String)> {
    let raw = HWND(hwnd as *mut c_void);
    unsafe {
        if !IsWindow(raw).as_bool() {
            return None;
        }
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(raw, Some(&mut pid));
        if pid == 0 {
            return None;
        }

        let mut buf = [0u16; 256];
        let len = GetClassNameW(raw, &mut buf);
        if len <= 0 {
            return None;
        }
        let class_name = String::from_utf16_lossy(&buf[..len as usize]);
        Some((pid, class_name))
    }
}

/// Returns `true` if `pid` appears to be an elevated (UIPI-protected) process
/// that a non-elevated GlassShell daemon cannot modify.
pub fn is_elevated_window(pid: u32) -> bool {
    // Our own process is always modifiable by us.
    if pid == current_pid() {
        return false;
    }

    let handle = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(h) => OwnedHandle(h),
        // Access denied on OpenProcess is a strong indicator of an elevated/protected process.
        Err(_) => return true,
    };

    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(handle.0, TOKEN_QUERY, &mut token) }.is_err() {
        return true;
    }
    let owned_token = OwnedHandle(token);

    let mut elevation = TOKEN_ELEVATION::default();
    let mut ret_len: u32 = 0;
    let ok = unsafe {
        GetTokenInformation(
            owned_token.0,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    };

    match ok {
        Ok(()) => elevation.TokenIsElevated != 0,
        Err(_) => true,
    }
}

/// Returns `true` if `hwnd` currently has `WS_VISIBLE` set.
pub fn is_window_visible(hwnd: isize) -> bool {
    let raw = HWND(hwnd as *mut c_void);
    unsafe { IsWindowVisible(raw).as_bool() }
}

/// Returns `true` if `hwnd` is visible, non-zero size, and not a `WS_EX_TOOLWINDOW`
/// floating helper window.
pub fn is_styleable_window(hwnd: isize) -> bool {
    let raw = HWND(hwnd as *mut c_void);
    unsafe {
        if !IsWindow(raw).as_bool() || !IsWindowVisible(raw).as_bool() {
            return false;
        }
        let ex_style = GetWindowLongW(raw, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }
        let mut rect = RECT::default();
        if GetWindowRect(raw, &mut rect).is_err() {
            return false;
        }
        (rect.right - rect.left) > 0 && (rect.bottom - rect.top) > 0
    }
}

/// Calls `ShowWindow(SW_SHOW)` on `hwnd` **only if** it is currently hidden.
/// Returns `true` if the window was hidden and we restored its visibility.
pub fn show_window_if_hidden(hwnd: isize) -> bool {
    let raw = HWND(hwnd as *mut c_void);
    unsafe {
        if !IsWindow(raw).as_bool() || IsWindowVisible(raw).as_bool() {
            return false;
        }
        let _ = ShowWindow(raw, SW_SHOW);
        true
    }
}

/// Enumerates all top-level window handles on the current desktop.
pub fn enum_top_level_windows() -> Vec<isize> {
    unsafe extern "system" fn callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // Recover our Vec<isize> pointer passed through lparam.
        let list = unsafe { &mut *(lparam.0 as *mut Vec<isize>) };
        list.push(hwnd.0 as isize);
        BOOL(1) // Continue enumeration
    }

    let mut handles: Vec<isize> = Vec::new();
    unsafe {
        let ptr = &mut handles as *mut Vec<isize> as isize;
        let _ = EnumWindows(Some(callback), LPARAM(ptr));
    }
    handles
}

/// Dynamically finds all live taskbar window handles (`Shell_TrayWnd` and any
/// `Shell_SecondaryTrayWnd` on extra monitors). Never cached across calls so
/// `explorer.exe` restarts are handled cleanly.
pub fn find_taskbar_windows() -> Vec<isize> {
    enum_top_level_windows()
        .into_iter()
        .filter(|&hwnd| {
            read_window_identity(hwnd)
                .map(|(_, class)| class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd")
                .unwrap_or(false)
        })
        .collect()
}
