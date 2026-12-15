//! Native Windows system tray icon for GlassShell.
//!
//! Never holds a `RefCell` borrow across Win32 calls (uses `TPM_RETURNCMD` and copies state first).

use crate::{push, Ev};
use std::cell::Cell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    GetCursorPos, LoadIconW, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SetForegroundWindow, TrackPopupMenu, HICON, HMENU, IDI_APPLICATION, MF_CHECKED, MF_SEPARATOR,
    MF_STRING, MF_UNCHECKED, TPM_BOTTOMALIGN, TPM_NONOTIFY, TPM_RETURNCMD, WM_APP,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

const WM_TRAY: u32 = WM_APP + 60;
const TRAY_UID: u32 = 1;

const CMD_OPEN: usize = 1001;
const CMD_AUTOHIDE: usize = 1002;
const CMD_ISLAND: usize = 1003;
const CMD_RESTORE: usize = 1004;
const CMD_QUIT: usize = 1005;

#[derive(Clone, Copy, Debug)]
pub enum TrayAct {
    OpenControlCenter,
    ToggleAutoHide,
    ToggleIsland,
    RestoreAndQuit,
    Quit,
}

thread_local! {
    static AUTO_HIDE: Cell<bool> = const { Cell::new(false) };
    static ISLAND_ON: Cell<bool> = const { Cell::new(true) };
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static MENU_OPEN: Cell<bool> = const { Cell::new(false) };
}

pub struct SysTray {
    hwnd: HWND,
}

impl SysTray {
    pub fn new(auto_hide: bool, island_on: bool) -> Option<Self> {
        AUTO_HIDE.set(auto_hide);
        ISLAND_ON.set(island_on);
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            TASKBAR_CREATED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: hinst.into(),
                lpszClassName: w!("GlassShellTray"),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                w!("GlassShellTray"),
                w!("GlassShell Tray"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                HWND::default(),
                HMENU::default(),
                hinst,
                None,
            )
            .ok()?;
            add_icon(hwnd);
            Some(SysTray { hwnd })
        }
    }

    pub fn sync(&self, auto_hide: bool, island_on: bool) {
        AUTO_HIDE.set(auto_hide);
        ISLAND_ON.set(island_on);
    }
}

impl Drop for SysTray {
    fn drop(&mut self) {
        unsafe {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_UID,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

unsafe fn load_app_icon() -> HICON {
    let hinst = GetModuleHandleW(None).unwrap_or_default();
    LoadIconW(hinst, PCWSTR(1 as *const u16))
        .or_else(|_| LoadIconW(None, IDI_APPLICATION))
        .unwrap_or_default()
}

unsafe fn add_icon(hwnd: HWND) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: load_app_icon(),
        ..Default::default()
    };
    let tip: Vec<u16> = "GlassShell — Liquid Glass Shell".encode_utf16().collect();
    let n = tip.len().min(nid.szTip.len() - 1);
    nid.szTip[..n].copy_from_slice(&tip[..n]);
    let _ = Shell_NotifyIconW(NIM_ADD, &nid);
}

unsafe fn show_menu(hwnd: HWND) {
    if MENU_OPEN.replace(true) {
        return;
    }
    let auto_hide = AUTO_HIDE.get();
    let island_on = ISLAND_ON.get();
    let Ok(menu) = CreatePopupMenu() else {
        MENU_OPEN.set(false);
        return;
    };
    let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("Open GlassShell Control Center"));
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING | if auto_hide { MF_CHECKED } else { MF_UNCHECKED },
        CMD_AUTOHIDE,
        w!("Dock Auto-Hide"),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING | if island_on { MF_CHECKED } else { MF_UNCHECKED },
        CMD_ISLAND,
        w!("Dynamic Island"),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(menu, MF_STRING, CMD_RESTORE, w!("Restore Windows Taskbar (Ctrl+Alt+Shift+R)"));
    let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("Quit GlassShell"));

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN,
        pt.x,
        pt.y,
        0,
        hwnd,
        None,
    )
    .0 as usize;
    let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    MENU_OPEN.set(false);

    match cmd {
        CMD_OPEN => push(Ev::Tray(TrayAct::OpenControlCenter)),
        CMD_AUTOHIDE => push(Ev::Tray(TrayAct::ToggleAutoHide)),
        CMD_ISLAND => push(Ev::Tray(TrayAct::ToggleIsland)),
        CMD_RESTORE => push(Ev::Tray(TrayAct::RestoreAndQuit)),
        CMD_QUIT => push(Ev::Tray(TrayAct::Quit)),
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_TRAY {
        match l.0 as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => push(Ev::Tray(TrayAct::OpenControlCenter)),
            WM_RBUTTONUP => show_menu(hwnd),
            _ => {}
        }
        return LRESULT(0);
    }
    let tbc = TASKBAR_CREATED.get();
    if tbc != 0 && msg == tbc {
        add_icon(hwnd);
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, msg, w, l)
}
