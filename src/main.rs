//! GlassShell — Windows 11 Liquid Glass Desktop Shell.
//!
//! Keeps the native Win32/D3D11 dock + GPU Genie engine (MIT-attributed to MacDock by GodrezJr2)
//! and wraps it in GlassShell's own Control Center UI, System Tray, Kill Switch (`Ctrl+Alt+Shift+R`),
//! out-of-process crash watchdog (`--guard`), and (next step) Dynamic Island.

#![windows_subsystem = "windows"]

mod backdrop;
mod badges;
mod config;
mod control_center;
mod display;
mod dock;
mod dropfiles;
mod fan;
mod genie;
mod genie_gpu;
mod gfx;
mod guard;
mod hang;
mod http;
mod i18n;
mod installer;
mod island;
mod menu;
mod shell;
mod sys_tray;
mod sysctl;
mod taskbar;
mod tile;
mod update;
mod wireless;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::time::Instant;

use config::Config;
use control_center::{ControlCenter, UiAction, UiEvent};
use dock::{Act, Dock, DockEv};
use island::{Island, IslandEv};
use sys_tray::{SysTray, TrayAct};
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, ReleaseMutex, TerminateProcess,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, DispatchMessageW, GetClassNameW, GetForegroundWindow, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, MessageBoxW, PeekMessageW,
    SetWindowLongPtrW, TranslateMessage, GWL_EXSTYLE, GWL_STYLE, MB_ICONWARNING, MB_OK, MSG,
    PM_REMOVE, WM_QUIT, WS_CAPTION, WS_EX_NOACTIVATE,
};

pub enum Ev {
    Dock(HWND, DockEv),
    Genie(genie::GenieEv),
    Island(IslandEv),
    Foreground(isize),
    MoveSizeEnd(isize),
    MinimizeStart(isize),
    Ui(UiEvent),
    Tray(TrayAct),
    OpenControlCenter,
    KillSwitch,
    AppQuit,
}

fn ev_kind(e: &Ev) -> u32 {
    match e {
        Ev::Dock(..) => 1,
        Ev::Genie(_) => 2,
        Ev::Island(_) => 11,
        Ev::Foreground(_) => 3,
        Ev::MinimizeStart(_) => 4,
        Ev::MoveSizeEnd(_) => 5,
        Ev::Ui(_) => 6,
        Ev::Tray(_) => 7,
        Ev::OpenControlCenter => 8,
        Ev::KillSwitch => 9,
        Ev::AppQuit => 10,
    }
}

thread_local! {
    static QUEUE: RefCell<VecDeque<Ev>> = const { RefCell::new(VecDeque::new()) };
}

pub fn push(e: Ev) {
    QUEUE.with(|q| {
        let mut q = q.borrow_mut();
        // Coalesce redundant periodic timer events so modal dialogs (menus, color/folder pickers)
        // never flood the queue with hundreds of backlogged refresh/poll ticks.
        let dup = match &e {
            Ev::Dock(h, DockEv::Refresh) => q.iter().any(|x| matches!(x, Ev::Dock(xh, DockEv::Refresh) if xh == h)),
            Ev::Dock(h, DockEv::Edge) => q.iter().any(|x| matches!(x, Ev::Dock(xh, DockEv::Edge) if xh == h)),
            Ev::Dock(h, DockEv::Toasts) => q.iter().any(|x| matches!(x, Ev::Dock(xh, DockEv::Toasts) if xh == h)),
            Ev::Dock(h, DockEv::Wake) => q.iter().any(|x| matches!(x, Ev::Dock(xh, DockEv::Wake) if xh == h)),
            Ev::Dock(h, DockEv::BackdropRecheck) => q.iter().any(|x| matches!(x, Ev::Dock(xh, DockEv::BackdropRecheck) if xh == h)),
            Ev::Island(IslandEv::Poll) => q.iter().any(|x| matches!(x, Ev::Island(IslandEv::Poll))),
            _ => false,
        };
        if !dup {
            q.push_back(e);
        }
    });
}

pub fn ensure_no_activate(hwnd: HWND) {
    unsafe {
        let cur = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        if cur & WS_EX_NOACTIVATE.0 as isize == 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, cur | WS_EX_NOACTIVATE.0 as isize);
        }
    }
}

const EVENT_SYSTEM_FOREGROUND: u32 = 3;
const EVENT_SYSTEM_MOVESIZEEND: u32 = 0xB;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x16;
const WINEVENT_SKIPOWNPROCESS: u32 = 2;

unsafe extern "system" fn on_win_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
    if obj != 0 || h.0.is_null() {
        return;
    }
    match ev {
        EVENT_SYSTEM_FOREGROUND => push(Ev::Foreground(h.0 as isize)),
        EVENT_SYSTEM_MINIMIZESTART => push(Ev::MinimizeStart(h.0 as isize)),
        EVENT_SYSTEM_MOVESIZEEND => push(Ev::MoveSizeEnd(h.0 as isize)),
        _ => {}
    }
}

struct App {
    dock: Dock,
    secondary: Vec<Dock>,
    genie: Option<genie::Genie>,
    island: Island,
    ui: ControlCenter,
    tray: Option<SysTray>,
    fullscreen: bool,
    explorer_pid: Option<u32>,
}

impl App {
    fn awake(&self) -> bool {
        self.dock.awake
            || self.island.awake
            || self.secondary.iter().any(|d| d.awake)
            || self.genie.as_ref().is_some_and(|g| g.busy())
    }

    fn sync_taskbar(&mut self) {
        let want_hidden = self.dock.config().dock_enabled && self.dock.config().hide_taskbar;
        if want_hidden {
            taskbar::hide();
        } else {
            taskbar::restore(false);
        }
    }

    fn apply_genie_timing(&mut self) {
        let c = self.dock.config();
        let secs = (c.genie_secs(false), c.genie_secs(true));
        if let Some(g) = self.genie.as_mut() {
            g.secs = secs;
        }
    }

    fn apply_config_from_ui(&mut self, relayout: bool, persist: bool) {
        let new_cfg = self.ui.config().clone();
        let old = self.dock.config().clone();
        if old.language != new_cfg.language {
            i18n::set(&new_cfg.language);
        }
        if old.interface_font != new_cfg.interface_font {
            gfx::set_interface_font(&new_cfg.interface_font);
        }
        self.dock.apply_ui_config(new_cfg.clone(), relayout, persist);

        if old.secondary_docks != new_cfg.secondary_docks || old.dock_enabled != new_cfg.dock_enabled {
            self.reconcile_displays();
        }
        for s in &mut self.secondary {
            s.mirror_config(&new_cfg, relayout);
        }
        if old.hide_taskbar != new_cfg.hide_taskbar || old.dock_enabled != new_cfg.dock_enabled {
            self.sync_taskbar();
        }
        if old.genie != new_cfg.genie {
            if new_cfg.genie {
                if self.genie.is_none() {
                    let mut g = genie::Genie::new();
                    g.start();
                    self.genie = Some(g);
                }
            } else if let Some(mut g) = self.genie.take() {
                g.stop();
            }
        }
        self.apply_genie_timing();
        self.island.apply_config(&new_cfg);
        if let Some(t) = self.tray.as_ref() {
            t.sync(new_cfg.auto_hide, new_cfg.island_enabled);
        }
    }

    fn reconcile_displays(&mut self) {
        self.dock.display = display::Display::primary();
        let full_rect = foreground_fullscreen_rect();
        let want = if self.dock.config().dock_enabled && self.dock.config().secondary_docks {
            display::secondary()
        } else {
            Vec::new()
        };
        let mut old = std::mem::take(&mut self.secondary);
        let cfg = self.dock.config().clone();
        let mut next = Vec::with_capacity(want.len());
        for d in want {
            let mut dock = if let Some(i) = old.iter().position(|s| s.display.id == d.id) {
                let mut s = old.swap_remove(i);
                s.display = d;
                s.apply_display();
                s
            } else {
                let hwnd = dock::create_window();
                dropfiles::register(hwnd);
                let mut s = Dock::new(hwnd, cfg.clone(), d);
                s.start();
                s
            };
            dock.set_fullscreen_hidden(!cfg.dock_enabled || full_rect == Some(dock.display.rect));
            next.push(dock);
        }
        for mut gone in old {
            dropfiles::unregister(gone.hwnd);
            gone.shutdown();
            unsafe {
                let _ = DestroyWindow(gone.hwnd);
            }
        }
        self.secondary = next;
    }

    fn icon_for(&mut self, h: HWND, source: Option<HWND>) -> genie::R {
        let mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
        let dock = self
            .secondary
            .iter_mut()
            .find(|d| source.map_or(d.display.id == mon, |src| d.hwnd == src))
            .unwrap_or(&mut self.dock);
        let (x, y, w, hh) = dock.icon_rect_for(h);
        let d = dock.dpi;
        genie::R { x: x * d, y: y * d, w: w * d, h: hh * d }
    }

    fn sync_config(&mut self, source: HWND, relayout: bool) {
        let cfg = if source == self.dock.hwnd {
            if !std::mem::take(&mut self.dock.config_dirty) {
                return;
            }
            self.dock.config().clone()
        } else {
            let Some(d) = self.secondary.iter_mut().find(|d| d.hwnd == source) else {
                return;
            };
            if !std::mem::take(&mut d.config_dirty) {
                return;
            }
            let c = d.config().clone();
            self.dock.mirror_config(&c, relayout);
            c
        };
        for d in &mut self.secondary {
            if d.hwnd != source {
                d.mirror_config(&cfg, relayout);
            }
        }
        self.ui.sync_config(&cfg);
        self.island.apply_config(&cfg);
        if let Some(t) = self.tray.as_ref() {
            t.sync(cfg.auto_hide, cfg.island_enabled);
        }
    }

    fn update_fullscreen(&mut self) {
        let full_rect = foreground_fullscreen_rect();
        let dock_enabled = self.dock.config().dock_enabled;
        for d in &mut self.secondary {
            d.set_fullscreen_hidden(!dock_enabled || full_rect == Some(d.display.rect));
        }
        let on = full_rect == Some(self.dock.display.rect);
        if on != self.fullscreen {
            self.fullscreen = on;
            self.dock.set_fullscreen_hidden(!dock_enabled || on);
            self.island.set_fullscreen_hidden(on);
            if let Some(g) = self.genie.as_mut() {
                g.pause(on);
            }
        }
    }

    fn poll_explorer(&mut self) {
        let cur = taskbar::explorer_pid();
        if cur != self.explorer_pid {
            self.explorer_pid = cur;
            if cur.is_some() {
                self.sync_taskbar();
                self.dock.shell_restarted();
                for s in &mut self.secondary {
                    s.shell_restarted();
                }
            }
        }
        if cur.is_some() {
            self.dock.ensure_reservation();
            for s in &mut self.secondary {
                s.ensure_reservation();
            }
        }
    }

    /// Returns `Some(force_restore_taskbar)` when the app should exit, or `None` to keep running.
    fn handle(&mut self, e: Ev) -> Option<bool> {
        match e {
            Ev::OpenControlCenter => {
                self.ui.show();
            }
            Ev::KillSwitch => {
                return Some(true);
            }
            Ev::AppQuit => {
                return Some(false);
            }
            Ev::Tray(act) => match act {
                TrayAct::OpenControlCenter => self.ui.show(),
                TrayAct::ToggleAutoHide => {
                    let on = !self.dock.auto_hide();
                    self.dock.set_auto_hide(on);
                    self.sync_config(self.dock.hwnd, true);
                }
                TrayAct::ToggleIsland => {
                    self.dock.update_config(|c| c.island_enabled = !c.island_enabled);
                    self.sync_config(self.dock.hwnd, true);
                }
                TrayAct::RestoreAndQuit => return Some(true),
                TrayAct::Quit => return Some(false),
            },
            Ev::Ui(ue) => {
                if let Some(act) = self.ui.handle(ue) {
                    match act {
                        UiAction::ConfigChanged { relayout, persist } => self.apply_config_from_ui(relayout, persist),
                        UiAction::RestoreAndQuit => return Some(true),
                        UiAction::Closed => {}
                    }
                }
            }
            Ev::Dock(source, de) => {
                let primary = source == self.dock.hwnd;
                if !primary && matches!(de, DockEv::DisplayChanged) {
                    self.dock.handle(DockEv::DisplayChanged);
                    return None;
                }
                if primary && matches!(de, DockEv::DisplaySettled) {
                    self.reconcile_displays();
                    self.island.display_changed();
                }
                if primary && matches!(de, DockEv::Backdrop(true)) {
                    for d in &mut self.secondary {
                        d.handle(DockEv::Backdrop(true));
                    }
                }
                if primary && matches!(de, DockEv::Refresh) {
                    self.poll_explorer();
                    self.update_fullscreen();
                }
                let action = if primary {
                    self.dock.handle(de)
                } else {
                    let Some(d) = self.secondary.iter_mut().find(|d| d.hwnd == source) else {
                        return None;
                    };
                    d.handle(de)
                };
                self.sync_config(source, true);
                if let Some(a) = action {
                    match a {
                        Act::Quit => return Some(false),
                        Act::OpenSettings => self.ui.show(),
                        Act::Fullscreen => self.update_fullscreen(),
                        Act::Minimize { fg, wins } => {
                            let icon = self.icon_for(fg, Some(source));
                            match self.genie.as_mut() {
                                Some(g) => g.minimize_from_dock(fg, wins, icon),
                                None => genie::minimize_all(&wins),
                            }
                        }
                        Act::Restore { front, minimized } => {
                            let icon = self.icon_for(front, Some(source));
                            match self.genie.as_mut() {
                                Some(g) => g.restore(front, minimized, icon),
                                None => genie::restore_async(front, minimized),
                            }
                        }
                    }
                }
            }
            Ev::Foreground(h) => {
                let hw = HWND(h as *mut _);
                for d in &mut self.secondary {
                    d.on_foreground(hw);
                }
                self.dock.on_foreground(hw);
                if let Some(g) = self.genie.as_mut() {
                    g.on_foreground_or_moved(hw);
                }
            }
            Ev::MoveSizeEnd(h) => {
                if let Some(g) = self.genie.as_mut() {
                    g.on_foreground_or_moved(HWND(h as *mut _));
                }
            }
            Ev::MinimizeStart(h) => {
                if self.genie.is_some() {
                    let icon = self.icon_for(HWND(h as *mut _), None);
                    self.genie.as_mut().unwrap().on_minimize_start(HWND(h as *mut _), icon);
                }
            }
            Ev::Genie(ge) => {
                if let Some(g) = self.genie.as_mut() {
                    g.handle(ge);
                }
            }
            Ev::Island(ie) => {
                self.island.handle(ie);
            }
        }
        None
    }

    fn shutdown(&mut self, force_restore_taskbar: bool) {
        guard::unregister_kill_switch(self.dock.hwnd);
        dropfiles::unregister(self.dock.hwnd);
        self.tray.take();
        self.ui.destroy();
        self.island.shutdown();
        if let Some(mut g) = self.genie.take() {
            g.stop();
        }
        for mut s in self.secondary.drain(..) {
            dropfiles::unregister(s.hwnd);
            s.shutdown();
            unsafe {
                let _ = DestroyWindow(s.hwnd);
            }
        }
        self.dock.shutdown();
        unsafe {
            let _ = DestroyWindow(self.dock.hwnd);
        }
        guard::mark_clean_exit();
        guard::restore_desktop_clean(force_restore_taskbar);
    }
}

fn foreground_fullscreen_rect() -> Option<RECT> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || shell::window_pid(fg) == std::process::id() {
            return None;
        }
        if !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return None;
        }
        if GetWindowLongPtrW(fg, GWL_STYLE) & WS_CAPTION.0 as isize == WS_CAPTION.0 as isize {
            return None;
        }
        // Never treat clicking the Windows Desktop or Shell surfaces as a fullscreen app/game.
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls) as usize;
        let class = String::from_utf16_lossy(&cls[..n]);
        if matches!(
            class.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
        ) {
            return None;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return None;
        }
        Some(r)
    }
}

fn low_integrity() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = windows::Win32::Foundation::HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut buf = [0u8; 128];
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenIntegrityLevel, Some(buf.as_mut_ptr() as *mut _), buf.len() as u32, &mut n).is_ok();
        let _ = CloseHandle(tok);
        if !ok {
            return false;
        }
        let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        let count = *GetSidSubAuthorityCount(label.Label.Sid) as u32;
        count > 0 && *GetSidSubAuthority(label.Label.Sid, count - 1) < 0x2000
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--restore") {
        guard::run_restore();
        return;
    }

    if args.iter().any(|a| a == "--uninstall") {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        installer::run_uninstall();
        unsafe { CoUninitialize(); }
        return;
    }

    if args.iter().any(|a| a == "--install") {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        installer::interactive_install(HWND::default());
        unsafe { CoUninitialize(); }
        return;
    }

    if let Some(pos) = args.iter().position(|a| a == "--guard") {
        if let Some(pid) = args.get(pos + 1).and_then(|s| s.parse::<u32>().ok()) {
            let dir = args.get(pos + 2).cloned().unwrap_or_else(config::dir);
            guard::run_guard(pid, &dir);
        }
        return;
    }

    std::panic::set_hook(Box::new(|info| {
        let _ = std::fs::create_dir_all(config::dir());
        let bt = std::backtrace::Backtrace::force_capture();
        let _ = std::fs::write(format!("{}\\panic.log", config::dir()), format!("{info}\n{bt}"));
        guard::restore_desktop(Some(&config::dir()));
    }));

    let minimized = args.iter().any(|a| a == "--minimized" || a == "--background");

    // Single instance: if already running, bring up GlassShell Control Center and exit.
    let _single = unsafe {
        match CreateMutexW(None, false, w!("GlassShell.Singleton")) {
            Ok(m) => {
                use windows::Win32::Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0};
                let wait = windows::Win32::System::Threading::WaitForSingleObject(m, 0);
                if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
                    let _ = windows::Win32::Foundation::CloseHandle(m);
                    if !minimized {
                        guard::notify_open_ui();
                    }
                    return;
                }
                m
            }
            Err(_) => return,
        }
    };

    let cfg = Config::load();
    i18n::set(&cfg.language);
    gfx::set_interface_font(&cfg.interface_font);

    if low_integrity() {
        unsafe {
            MessageBoxW(
                None,
                windows::core::PCWSTR(
                    shell::wide(
                        "GlassShell is running at low integrity, so it cannot reserve screen space or save settings.\n\nCopy GlassShell.exe to a normal folder and start it from there.",
                    )
                    .as_ptr(),
                ),
                w!("GlassShell"),
                MB_OK | MB_ICONWARNING,
            );
        }
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // OleInitialize initializes COM STA + OLE drag-and-drop (required for RegisterDragDrop).
        let _ = OleInitialize(None);
    }

    // Start out-of-process crash watchdog BEFORE touching taskbar or work area.
    guard::start_watchdog();

    if cfg.dock_enabled && cfg.hide_taskbar {
        taskbar::hide();
    }

    let dock_hwnd = dock::create_window();
    guard::register_kill_switch(dock_hwnd);
    dropfiles::register(dock_hwnd);

    let mut primary_dock = Dock::new(dock_hwnd, cfg.clone(), display::Display::primary());
    primary_dock.start();

    let genie = cfg.genie.then(genie::Genie::new);
    let island = Island::new(&cfg);
    let mut ui = ControlCenter::create(&cfg);
    if !minimized {
        ui.show();
    }
    let tray = SysTray::new(cfg.auto_hide, cfg.island_enabled);

    let mut app = App {
        dock: primary_dock,
        secondary: Vec::new(),
        genie,
        island,
        ui,
        tray,
        fullscreen: false,
        explorer_pid: taskbar::explorer_pid(),
    };
    app.apply_genie_timing();
    app.reconcile_displays();
    fan::start();
    hang::watch(dock_hwnd);
    if let Some(g) = app.genie.as_mut() {
        g.start();
    }

    let hooks: Vec<HWINEVENTHOOK> = [
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_MOVESIZEEND,
        EVENT_SYSTEM_MINIMIZESTART,
    ]
    .iter()
    .map(|&e| unsafe { SetWinEventHook(e, e, None, Some(on_win_event), 0, 0, WINEVENT_SKIPOWNPROCESS) })
    .collect();

    let mut force_restore_taskbar = false;
    unsafe {
        let mut msg = MSG::default();
        'run: loop {
            if !app.awake() && QUEUE.with(|q| q.borrow().is_empty()) {
                hang::mark(hang::IDLE, 0, 0);
                if !GetMessageW(&mut msg, HWND::default(), 0, 0).as_bool() {
                    break;
                }
                hang::mark(hang::DISPATCH, msg.message, msg.hwnd.0 as isize);
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    break 'run;
                }
                hang::mark(hang::DISPATCH, msg.message, msg.hwnd.0 as isize);
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            while let Some(e) = QUEUE.with(|q| q.borrow_mut().pop_front()) {
                hang::mark(hang::EVENT, ev_kind(&e), 0);
                if let Some(force) = app.handle(e) {
                    force_restore_taskbar = force;
                    break 'run;
                }
            }
            if app.awake() {
                let t0 = Instant::now();
                hang::mark(hang::FRAME, 0, 0);
                if app.dock.awake {
                    app.dock.frame();
                }
                if app.island.awake {
                    app.island.frame();
                }
                for d in &mut app.secondary {
                    if d.awake {
                        d.frame();
                    }
                }
                let t1 = Instant::now();
                hang::mark(hang::GENIE, 0, 0);
                if let Some(g) = app.genie.as_mut() {
                    g.frame();
                }
                let t2 = Instant::now();
                hang::mark(hang::FLUSH, 0, 0);
                // Pace frames to DWM's compositor refresh (one frame per vblank, prevents 100% CPU spin).
                let _ = DwmFlush();
                genie::loop_times((t1 - t0).as_secs_f64() * 1e3, t2.elapsed().as_secs_f64() * 1e3);
            }
        }
    }

    for h in hooks {
        if !h.0.is_null() {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
    app.shutdown(force_restore_taskbar);
    unsafe {
        OleUninitialize();
        let _ = ReleaseMutex(_single);
        let _ = CloseHandle(_single);
        // Clean teardown is done (taskbar/AppBars/config/watchdog all finalized). Exit via TerminateProcess
        // so graphics/WinRT DLL_PROCESS_DETACH cannot hang at 100% CPU holding the singleton mutex.
        let _ = TerminateProcess(GetCurrentProcess(), 0);
    }
}
