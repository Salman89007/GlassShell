//! Safe window bitmap capture and DWM transition suppression.
//!
//! Capture strategy:
//! - Uses `PrintWindow(hwnd, hdc, PW_RENDERFULLCONTENT)` into a top-down 32-bit BGRA DIB.
//!   Works synchronously in ~2-6 ms on standard Win32, Chromium/Electron, GPUI, and most
//!   D3D/OpenGL windows without needing a WinRT WGC async session handshake.
//! - Rejects blank/fully-zero captures (e.g. DRM/exclusive fullscreen/elevated windows
//!   where `PrintWindow` is blocked by UIPI) so the caller falls back cleanly to scale+fade
//!   or lets Windows' stock animation run without delay.
//! - Suppresses stock DWM minimize/restore animations via
//!   `DwmSetWindowAttribute(DWMWA_TRANSITIONS_FORCEDISABLED)`. Fails silently on elevated
//!   or protected windows without ever blocking the real minimize.

use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED, DwmGetWindowAttribute,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::genie::FxRect;

/// `PW_RENDERFULLCONTENT` (Windows 8.1+): asks DWM to render DirectComposition/GPU content.
const PW_RENDERFULLCONTENT: u32 = 0x0000_0002;

/// Captured window surface ready to upload to a D3D11 `DXGI_FORMAT_B8G8R8A8_UNORM` texture.
#[derive(Clone)]
pub struct CapturedBitmap {
    pub width: u32,
    pub height: u32,
    pub rect: FxRect,
    /// Premultiplied/opaque BGRA8 bytes (`width * height * 4`).
    pub bgra: Vec<u8>,
}

/// Reads the visible DWM extended frame bounds of `hwnd` (falls back to `GetWindowRect`).
pub fn window_visual_rect(hwnd: HWND) -> Option<FxRect> {
    let mut rc = RECT::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if !dwm_ok && unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return None;
    }
    if rc.right <= rc.left || rc.bottom <= rc.top {
        return None;
    }
    Some(FxRect::new(
        rc.left as f32,
        rc.top as f32,
        rc.right as f32,
        rc.bottom as f32,
    ))
}

/// Suppresses (or re-enables) DWM's stock minimize/restore transition on `hwnd`.
/// Returns `true` if DWM accepted the attribute (`false` on elevated/protected windows).
pub fn set_transitions_disabled(hwnd: HWND, disabled: bool) -> bool {
    let val: i32 = if disabled { 1 } else { 0 };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &val as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
    }
}

/// Captures `hwnd` into a 32-bit BGRA bitmap using `PrintWindow(PW_RENDERFULLCONTENT)`.
/// Returns `None` if capture fails, size is degenerate, or all pixels are empty (e.g. UIPI/DRM).
pub fn capture_window_bgra(hwnd: HWND) -> Option<CapturedBitmap> {
    let mut rc = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rc) }.is_err() {
        return None;
    }
    let w = (rc.right - rc.left).max(0) as u32;
    let h = (rc.bottom - rc.top).max(0) as u32;
    if w < 16 || h < 16 || w > 8192 || h > 8192 {
        return None;
    }

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbm = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(b) if !bits.is_null() => b,
            _ => {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return None;
            }
        };

        let old = SelectObject(mem_dc, hbm.into());
        let ok = PrintWindow(hwnd, mem_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();

        let byte_len = (w as usize) * (h as usize) * 4;
        let mut bgra = vec![0u8; byte_len];
        if ok {
            std::ptr::copy_nonoverlapping(bits as *const u8, bgra.as_mut_ptr(), byte_len);
        }

        SelectObject(mem_dc, old);
        let _ = DeleteObject(hbm.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        if !ok {
            return None;
        }

        // Verify capture isn't all zeros (happens on UIPI-blocked elevated/protected windows)
        // and force opaque alpha on GDI-rendered windows that leave alpha = 0.
        let mut any_rgb = false;
        let mut any_alpha = false;
        for px in bgra.chunks_exact(4).step_by(37) {
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                any_rgb = true;
            }
            if px[3] != 0 {
                any_alpha = true;
            }
            if any_rgb && any_alpha {
                break;
            }
        }
        if !any_rgb {
            return None;
        }
        if !any_alpha {
            for px in bgra.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }

        let rect = window_visual_rect(hwnd).unwrap_or_else(|| {
            FxRect::new(
                rc.left as f32,
                rc.top as f32,
                rc.right as f32,
                rc.bottom as f32,
            )
        });

        Some(CapturedBitmap {
            width: w,
            height: h,
            rect,
            bgra,
        })
    }
}
