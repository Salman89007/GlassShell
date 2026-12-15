//! Hang watchdog. Windows only says "stopped interacting with Windows" when the UI thread hangs (1 Dec 2026, no
//! panic, no dump), so a worker pings the main window every second; when it does not answer for 2 s it samples
//! the UI thread's stack a few times and writes hang.log: what the loop was doing (the last breadcrumb and window
//! message) and the module chain of each sample. Release builds are stripped, so macdock frames are offsets, but the
//! system DLL the thread sits in (winhttp, combase, a driver) and the breadcrumb usually say enough.

use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU8, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Debug::{
    GetThreadContext, RtlLookupFunctionEntry, RtlVirtualUnwind, CONTEXT, CONTEXT_FULL_AMD64, UNW_FLAG_NHANDLER,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION,
    THREAD_SUSPEND_RESUME,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, SendMessageTimeoutW, SMTO_NORMAL, WM_NULL};

/// What the UI loop is doing now.
pub const IDLE: u8 = 0;
pub const DISPATCH: u8 = 1;
pub const EVENT: u8 = 2;
pub const FRAME: u8 = 3;
pub const GENIE: u8 = 4;
pub const FLUSH: u8 = 5;
const NAMES: [&str; 6] = ["idle (GetMessage)", "dispatching a window message", "handling an event", "dock frame", "genie frame", "DwmFlush"];

static PHASE: AtomicU8 = AtomicU8::new(IDLE);
static DETAIL: AtomicU32 = AtomicU32::new(0); // message id, or event kind
static TARGET: AtomicIsize = AtomicIsize::new(0); // the window the message went to

#[inline]
pub fn mark(phase: u8, detail: u32, hwnd: isize) {
    PHASE.store(phase, Relaxed);
    DETAIL.store(detail, Relaxed);
    TARGET.store(hwnd, Relaxed);
}

/// Starts the watchdog. Call on the UI thread, once its main window exists.
pub fn watch(main: HWND) {
    let tid = unsafe { GetCurrentThreadId() };
    let h = main.0 as isize;
    let _ = std::thread::Builder::new().name("hang-watch".into()).spawn(move || {
        let Ok(thread) = (unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, false, tid) }) else {
            return;
        };
        let mut logged = false;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let mut r = 0usize;
            let ok = unsafe { SendMessageTimeoutW(HWND(h as *mut _), WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, 2000, Some(&mut r)) };
            if ok.0 != 0 {
                logged = false; // answering again
                continue;
            }
            if logged {
                continue; // one report per hang
            }
            logged = true;
            write_report(thread);
        }
        #[allow(unreachable_code)]
        unsafe {
            let _ = CloseHandle(thread);
        }
    });
}

#[repr(C, align(16))]
struct Ctx(CONTEXT);

/// Return addresses of the suspended thread, innermost first. Nothing here allocates: the thread may hold the heap lock.
fn sample(thread: HANDLE, out: &mut [u64; 40]) -> usize {
    let mut n = 0;
    unsafe {
        if SuspendThread(thread) == u32::MAX {
            return 0;
        }
        let mut c: Ctx = std::mem::zeroed();
        c.0.ContextFlags = CONTEXT_FULL_AMD64;
        if GetThreadContext(thread, &mut c.0).is_ok() {
            while n < out.len() && c.0.Rip != 0 {
                out[n] = c.0.Rip;
                n += 1;
                let mut base = 0u64;
                let f = RtlLookupFunctionEntry(c.0.Rip, &mut base, None);
                if f.is_null() {
                    // a leaf function: the return address is on top of the stack
                    if c.0.Rsp == 0 {
                        break;
                    }
                    c.0.Rip = *(c.0.Rsp as *const u64);
                    c.0.Rsp += 8;
                } else {
                    let mut data = std::ptr::null_mut();
                    let mut frame = 0u64;
                    RtlVirtualUnwind(UNW_FLAG_NHANDLER, base, c.0.Rip, f, &mut c.0, &mut data, &mut frame, None);
                }
            }
        }
        ResumeThread(thread);
    }
    n
}

fn module_of(addr: u64) -> String {
    unsafe {
        let mut m = HMODULE::default();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, windows::core::PCWSTR(addr as *const u16), &mut m).is_err() {
            return format!("{addr:#x}");
        }
        let mut buf = [0u16; 260];
        let len = GetModuleFileNameW(m, &mut buf) as usize;
        let path = String::from_utf16_lossy(&buf[..len]);
        let name = path.rsplit('\\').next().unwrap_or(&path).to_string();
        format!("{name}+{:#x}", addr - m.0 as u64)
    }
}

fn write_report(thread: HANDLE) {
    let phase = PHASE.load(Relaxed) as usize;
    let detail = DETAIL.load(Relaxed);
    let target = TARGET.load(Relaxed);
    let mut class = [0u16; 128];
    let cl = if target != 0 { (unsafe { GetClassNameW(HWND(target as *mut _), &mut class) }) as usize } else { 0 };
    let mut s = format!(
        "GlassShell {} stopped answering for 2 s at {}\nUI loop: {} (detail {detail:#x}, window {target:#x} {})\n",
        env!("CARGO_PKG_VERSION"),
        crate::hang::now(),
        NAMES.get(phase).copied().unwrap_or("?"),
        String::from_utf16_lossy(&class[..cl]),
    );
    for i in 0..3 {
        let mut frames = [0u64; 40];
        let n = sample(thread, &mut frames);
        s += &format!("sample {i}:\n");
        for &a in &frames[..n] {
            s += &format!("  {}\n", module_of(a));
        }
        std::thread::sleep(Duration::from_millis(700));
    }
    // the UI thread may be waiting on one of these (live glass capture, 4 Dec 2026)
    let others: Vec<(&'static str, u32)> = THREADS.lock().map(|t| t.clone()).unwrap_or_default();
    for (name, tid) in others {
        s += &thread_samples(name, tid, 1);
    }
    append(&s);
}

/// Other threads worth a stack in hang.log, newest last.
static THREADS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());

/// Call on a worker thread the UI thread may end up waiting on.
pub fn register(name: &'static str) {
    let tid = unsafe { GetCurrentThreadId() };
    if let Ok(mut t) = THREADS.lock() {
        if t.len() >= 12 {
            t.remove(0);
        }
        t.push((name, tid));
    }
}

/// `n` stack samples of thread `tid`, 300 ms apart.
fn thread_samples(name: &str, tid: u32, n: usize) -> String {
    let Ok(h) = (unsafe { OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, false, tid) }) else {
        return String::new(); // ended
    };
    let mut s = String::new();
    for i in 0..n {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(300));
        }
        let mut frames = [0u64; 40];
        let k = sample(h, &mut frames);
        s += &format!("thread {name} ({tid}) sample {i}:\n");
        for &a in &frames[..k] {
            s += &format!("  {}\n", module_of(a));
        }
    }
    unsafe {
        let _ = CloseHandle(h);
    }
    s
}

/// Log a worker that got stuck without the UI hanging: what happened, and where each thread sits. Returns at once.
pub fn report_threads(what: &str, threads: &[(&'static str, u32)]) {
    let what = what.to_string();
    let threads = threads.to_vec();
    let _ = std::thread::Builder::new().name("hang-report".into()).spawn(move || {
        let mut s = format!("GlassShell {} at {}: {what}\n", env!("CARGO_PKG_VERSION"), crate::hang::now());
        for (name, tid) in threads {
            s += &thread_samples(name, tid, 2);
        }
        append(&s);
    });
}

fn append(s: &str) {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = LOCK.lock();
    let path = format!("{}\\hang.log", crate::config::dir());
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let keep: String = old.chars().rev().take(60_000).collect::<Vec<_>>().into_iter().rev().collect();
    let _ = std::fs::write(&path, format!("{keep}{s}\n"));
}

fn now() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}
