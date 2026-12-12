//! `SetWinEventHook` listener for dynamically opened / foregrounded windows.
//!
//! Posts `WM_GLASS_WINDOW_EVENT` (`WM_APP + 1`) with the `HWND` in `WPARAM` to
//! the daemon's hidden Win32 message window so all snapshot/apply work runs
//! single-threaded on the main message loop (zero mutex contention in hooks).

use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, OBJID_WINDOW,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

/// Custom Win32 message posted when a new window is shown or foregrounded (`WM_APP + 1`).
pub const WM_GLASS_WINDOW_EVENT: u32 = 0x8000 + 1;

/// Target hidden message window receiving `WM_GLASS_WINDOW_EVENT` posts.
static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    // Ignore non-window child UI objects (buttons, list items, etc.).
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.0.is_null() {
        return;
    }
    let target = TARGET_HWND.load(Ordering::Relaxed);
    if target != 0 {
        unsafe {
            let _ = PostMessageW(
                HWND(target as *mut c_void),
                WM_GLASS_WINDOW_EVENT,
                WPARAM(hwnd.0 as usize),
                LPARAM(0),
            );
        }
    }
}

/// RAII wrapper around `SetWinEventHook` handles; unhooks automatically on `Drop`.
pub struct WinEventWatcher {
    hooks: Vec<HWINEVENTHOOK>,
}

impl WinEventWatcher {
    /// Starts listening for `EVENT_OBJECT_SHOW` and `EVENT_SYSTEM_FOREGROUND`,
    /// posting `WM_GLASS_WINDOW_EVENT` to `target_hwnd`.
    pub fn start(target_hwnd: isize) -> io::Result<Self> {
        TARGET_HWND.store(target_hwnd, Ordering::Relaxed);
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;

        let show_hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            )
        };
        if show_hook.is_invalid() {
            TARGET_HWND.store(0, Ordering::Relaxed);
            return Err(io::Error::last_os_error());
        }

        let fg_hook = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(win_event_proc),
                0,
                0,
                flags,
            )
        };
        if fg_hook.is_invalid() {
            unsafe {
                let _ = UnhookWinEvent(show_hook);
            }
            TARGET_HWND.store(0, Ordering::Relaxed);
            return Err(io::Error::last_os_error());
        }

        Ok(Self {
            hooks: vec![show_hook, fg_hook],
        })
    }
}

impl Drop for WinEventWatcher {
    fn drop(&mut self) {
        TARGET_HWND.store(0, Ordering::Relaxed);
        for hook in self.hooks.drain(..) {
            if !hook.is_invalid() {
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
    }
}
