//! Minimal WinHTTP HTTPS GET helper for GlassShell (weather widget, future opt-in updater).
//!
//! Uses system proxy settings and 10 s timeouts. Zero external HTTP crates.

use std::ffi::c_void;

use windows::core::{w, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

struct H(*mut c_void);
impl Drop for H {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// HTTPS GET with WinHTTP (system proxy settings, 10 s timeouts). Returns `(status, body)`.
pub(crate) fn get(host: &str, path: &str, headers: &str) -> Result<(u32, String), String> {
    let (status, body) = get_bytes(host, path, headers, 1 << 20)?;
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// HTTPS GET returning raw bytes up to `limit`. Follows redirects automatically.
fn get_bytes(host: &str, path: &str, headers: &str, limit: usize) -> Result<(u32, Vec<u8>), String> {
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (host_w, path_w) = (wide(host), wide(path));
    let hdr: Vec<u16> = headers.encode_utf16().collect();
    unsafe {
        let s = H(WinHttpOpen(
            w!("GlassShell"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if s.0.is_null() {
            return Err(crate::i18n::t("network unavailable").into());
        }
        let _ = WinHttpSetTimeouts(s.0, 10_000, 10_000, 10_000, 10_000);
        let c = H(WinHttpConnect(s.0, PCWSTR(host_w.as_ptr()), 443, 0));
        if c.0.is_null() {
            return Err(crate::i18n::fmt!("can't reach {host}", "无法连接 {host}"));
        }
        let r = H(WinHttpOpenRequest(
            c.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ));
        if r.0.is_null() {
            return Err(crate::i18n::t("request failed").into());
        }
        let hdr_opt = if hdr.is_empty() { None } else { Some(hdr.as_slice()) };
        WinHttpSendRequest(r.0, hdr_opt, None, 0, 0, 0)
            .map_err(|_| crate::i18n::t("offline").to_string())?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut())
            .map_err(|_| crate::i18n::t("no answer").to_string())?;
        let mut status = 0u32;
        let mut len = 4u32;
        WinHttpQueryHeaders(
            r.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|_| crate::i18n::t("bad answer").to_string())?;
        let mut body = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut n = 0u32;
            if WinHttpReadData(r.0, buf.as_mut_ptr() as *mut c_void, buf.len() as u32, &mut n)
                .is_err()
            {
                return Err(crate::i18n::t("the download broke off").into());
            }
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n as usize]);
            if body.len() > limit {
                return Err(crate::i18n::t("answer too large").into());
            }
        }
        Ok((status, body))
    }
}
