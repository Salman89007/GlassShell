//! Task 3 SPIKE prototype: tests Genie minimize & reverse-restore on ONE self-contained window.
//!
//! Steps exercised and timed:
//! 1. Opens one visible Win32 test window (640x420) painted with a clean color grid.
//! 2. Suppresses stock DWM transition via `DWMWA_TRANSITIONS_FORCEDISABLED`.
//! 3. Installs `SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART..=EVENT_SYSTEM_MINIMIZEEND)`.
//! 4. Captures the window bitmap via `PrintWindow(PW_RENDERFULLCONTENT)` and times capture ms.
//! 5. Minimizes the test window, runs the D3D11 + DirectComposition Genie warp into a
//!    bottom-center dock-icon rect, then runs reverse Genie on restore.
//! 6. Prints real measured capture latency, DWM suppression status, WinEvent hook firing,
//!    and achieved FPS for both minimize and restore, then exits cleanly.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gs_anim::MotionPolicy;
use gs_window_fx::{
    FxRect, capture_window_bgra, play_genie_animation, set_transitions_disabled,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetSystemMetrics, MSG,
    PM_REMOVE, PeekMessageW, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_MINIMIZE, SW_RESTORE,
    SW_SHOW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};
use windows_core::w;

const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;

static SAW_MIN_START: AtomicBool = AtomicBool::new(false);
static SAW_MIN_END: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn win_event_cb(
    _hook: HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_MINIMIZESTART {
        SAW_MIN_START.store(true, Ordering::SeqCst);
    } else if event == EVENT_SYSTEM_MINIMIZEEND {
        SAW_MIN_END.store(true, Ordering::SeqCst);
    }
}

unsafe extern "system" fn test_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_PAINT {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            // Paint a clear dark slate card + bright cyan accent header so the Genie warp is obvious.
            let bg = CreateSolidBrush(COLORREF(0x002B221E));
            FillRect(hdc, &ps.rcPaint, bg);
            let _ = DeleteObject(bg.into());

            let header = RECT {
                left: 0,
                top: 0,
                right: ps.rcPaint.right,
                bottom: 56,
            };
            let accent = CreateSolidBrush(COLORREF(0x00D89B22));
            FillRect(hdc, &header, accent);
            let _ = DeleteObject(accent.into());

            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn pump_for(hwnd: HWND, ms: u64) {
    let until = Instant::now() + Duration::from_millis(ms);
    let mut msg = MSG::default();
    while Instant::now() < until {
        unsafe {
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(8));
    }
}

fn main() {
    unsafe {
        let hinst = GetModuleHandleW(None).expect("GetModuleHandleW");
        let class = w!("GlassShellGenieSpikeTestWin");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(test_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("GlassShell Genie Spike Test Window"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            240,
            140,
            640,
            420,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW");

        let _ = ShowWindow(hwnd, SW_SHOW);
        pump_for(hwnd, 180);

        let dwm_disabled = set_transitions_disabled(hwnd, true);
        let hook = SetWinEventHook(
            EVENT_SYSTEM_MINIMIZESTART,
            EVENT_SYSTEM_MINIMIZEEND,
            None,
            Some(win_event_cb),
            std::process::id(),
            0,
            WINEVENT_OUTOFCONTEXT,
        );

        let t_cap = Instant::now();
        let bmp = capture_window_bgra(hwnd);
        let cap_ms = t_cap.elapsed().as_secs_f32() * 1000.0;

        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(1280) as f32;
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(720) as f32;
        let dock_icon = FxRect::new(
            screen_w * 0.5 - 24.0,
            screen_h - 62.0,
            screen_w * 0.5 + 24.0,
            screen_h - 14.0,
        );

        println!("dwm_transitions_disabled={dwm_disabled}");
        if let Some(bmp) = bmp {
            println!("capture_ok=true size={}x{} capture_ms={cap_ms:.2}", bmp.width, bmp.height);

            // Real minimize + Genie minimize animation.
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
            pump_for(hwnd, 40);
            match play_genie_animation(&bmp, dock_icon, false, MotionPolicy::FULL) {
                Ok(st) => println!(
                    "genie_minimize: frames={} elapsed_ms={:.1} fps={:.1}",
                    st.frames, st.elapsed_ms, st.fps
                ),
                Err(e) => println!("genie_minimize_err={e}"),
            }

            // Reverse Genie + real restore.
            match play_genie_animation(&bmp, dock_icon, true, MotionPolicy::FULL) {
                Ok(st) => println!(
                    "genie_restore:  frames={} elapsed_ms={:.1} fps={:.1}",
                    st.frames, st.elapsed_ms, st.fps
                ),
                Err(e) => println!("genie_restore_err={e}"),
            }
            let _ = ShowWindow(hwnd, SW_RESTORE);
            pump_for(hwnd, 60);
        } else {
            println!("capture_ok=false capture_ms={cap_ms:.2}");
        }

        println!(
            "hook_saw_min_start={} hook_saw_min_end={}",
            SAW_MIN_START.load(Ordering::SeqCst),
            SAW_MIN_END.load(Ordering::SeqCst)
        );

        if !hook.is_invalid() {
            let _ = UnhookWinEvent(hook);
        }
        let _ = set_transitions_disabled(hwnd, false);
        let _ = DestroyWindow(hwnd);
    }
}
