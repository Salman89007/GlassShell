# GlassShell — Architecture & Phase 1 Design

**Date:** 2026-12-12
**Scope:** Overall architecture (Phases 1–6) + locked Phase 1 design (`glass-core`, `glass-dwm`, `glass-daemon`)
**Status:** Approved design (pre-implementation plan)

---

## 1. Intent, Philosophy & Constraints

### Goal
Build **GlassShell**, a single installable Windows 11 x64 `.exe` written in Rust that delivers:
1. A **Safe-First** macOS Liquid Glass desktop experience (DWM/DirectComposition glass, 60+ fps spring animations, top menu bar, floating dock, Spotlight launcher, Mission Control overview, Quick Look).
2. **GlassExplorer**, a non-blocking, parallel-I/O Rust file manager targeting 10x+ faster small-file copy than Windows File Explorer, plus fast archive browsing/extraction and instant search.

All visual assets must be original (no Apple fonts or icons).

### Core Rule: Safe-First
- **Never** overwrite or patch protected Windows system files by default.
- Achieve the visual transformation through DWM attributes, GPU overlays, window hooks, and a custom shell layer so it survives Windows Update and `sfc /scannow`.
- Provide an optional **Deep Mode** (Phase 6, **off by default**) that attempts system/resource changes only after creating a full backup and a System Restore Point.
- Provide one-click **Restore Windows** (tray button + CLI `--restore`) that fully reverts all GlassShell changes.
- **Fallback rule:** If a visual effect or system change fails on a window, silently fall back (no crash, no popup), **and write every fallback to the local log file** (`timestamp | HWND | class | attribute | HRESULT/error`).

### Code Style
- Keep Rust code simple, straightforward, and well-commented (written for a C/C++ developer learning Rust: clear ownership, explicit FFI boundaries, minimal macro magic).

---

## 2. Approved UI Stack (Option A — Hybrid)

We considered three approaches:
1. **Option A — Hybrid (Approved):** Native Rust (`windows-rs` + DirectComposition) for the always-on daemon, DWM effects, window animations, top bar, and dock; **Tauri v2 (WebView2)** for GlassExplorer, Quick Look, and Settings (launched on demand, bundled into a single NSIS `.exe`).
   - *Estimated* idle RAM: **~20–35 MB** (estimate only — to be verified by real measurements in Phase 1).
   - *Why chosen:* Zero WebView2 overhead while idle, true OS-level DWM/DirectComposition blur and 60–120fps animations, and fast UI development for complex app screens in Phases 3–6.
2. **Option B — Pure Tauri v2:** Fastest single-stack UI development, but higher idle RAM (~90–160 MB) if always-on shell bars run in WebView2.
3. **Option C — Pure Native Rust (`wgpu`/Direct2D):** Lowest idle RAM (~15–25 MB), but significantly slower to build a rich dual-pane file manager, Quick Look previewers, and settings UI from scratch.

---

## 3. Incremental Workspace Layout

Crates are created **only when their phase starts** (no empty placeholder crates for future phases).

### Phase 1 Layout (Now)
```text
z:\GlassShell\
├── Cargo.toml                      # Rust workspace root (Phase 1 members only)
├── crates/
│   ├── glass-core/                 # Config, atomic snapshot/crash state, single-instance lock, rotating logger
│   ├── glass-dwm/                  # Safe DWM snapshot/restore, theme applier, WinEvent hook, fallback logging
│   └── glass-daemon/               # Lightweight Win32 tray app, CLI (--restore/--status), crash safety net
└── docs/
    └── superpowers/specs/          # Design docs & phase specs
```

### Planned Later Additions (Created When Each Phase Begins)
- **Phase 2:** `crates/glass-anim`, `crates/glass-shell` (top menu bar)
- **Phase 3:** `crates/glass-fs`, `apps/glass-ui` (Tauri v2 GlassExplorer), `benchmarks/`
- **Phase 4:** `crates/glass-index`, `crates/glass-archive`
- **Phase 5:** `crates/glass-shell` (floating dock, Spotlight, Mission Control) + **separate independent watchdog process** (see Section 6)
- **Phase 6:** `installer/` (NSIS single `.exe`), Settings UI, optional Deep Mode

---

## 4. Accepted Windows 11 Limits & Recorded Phase 5 Dock Spec

### Accepted Limits (Safe-First)
- **Opaque third-party apps** (browsers, games, custom-painted Win32) paint over their own client area; DWM backdrop applies to their frame/titlebar and translucent surfaces only.
- **Third-party window corners** use Windows 11's native ~8px rounding (`DWMWA_WINDOW_CORNER_PREFERENCE`); full 16–24px Liquid Glass corners apply natively to GlassShell's own UI.
- **NTFS USN Journal** (Phase 4) requires elevation; without Admin rights, `glass-index` falls back to parallel directory scanning + `ReadDirectoryChangesW`.
- **Global Open/Save dialog hooking** (Phase 4) requires COM/DLL hooking and stays strictly behind optional Deep Mode (`Win+E` hooking is safe).

### Recorded Phase 5 Dock Specification
- **Primary behavior:** Hide the native Windows taskbar and display the floating macOS-style dock (auto-hide, hover magnification, running-app indicator dots, pinned apps; system tray and clock move to the top menu bar).
- **Fallback:** Only if hiding the taskbar is not possible or breaks desktop behavior, keep the native taskbar and apply glass styling to it.
- **Safety guarantee:** Both **Restore Windows** and the **crash safety net** (including the Phase 5 independent watchdog process) must always restore the native taskbar (`Shell_TrayWnd` and any `Shell_SecondaryTrayWnd` on additional monitors).

---

## 5. Phase 1 Architecture (`glass-core`, `glass-dwm`, `glass-daemon`)

### Build Order (Enforced)
1. **`glass-core`** — config, logging, atomic state, single-instance lock, crash-loop tracker (+ unit tests).
2. **`glass-dwm` (Snapshot + Restore ONLY)** — built and tested **before** any visual-effect code is written.
3. **`glass-dwm` (Theme Applier + `SetWinEventHook`)** — applies glass effects safely with fallback logging.
4. **`glass-daemon`** — native Win32 tray app, CLI recovery flags, crash safety net, idle benchmarks.

### `crates/glass-core`
- **Configuration:** `ThemeMode` (Light / Dark), `BackdropStyle` (Acrylic / Mica / Tabbed), border/accent color, process/class exclusion list.
- **Data directory:** Configurable via `--data-dir <path>`. Defaults to `./data/` in dev/test runs (keeping all state inside `z:\GlassShell\data\`) and `%LOCALAPPDATA%\GlassShell\` when installed.
- **Atomic state persistence:** Writes `snapshot.json` and `crash_state.json` via write-to-temp + rename so crashes never corrupt saved state.
- **Rotating local logger:** Writes to `logs/glassshell.log` (startup/shutdown, snapshot/restore summaries, crash-loop events, and every DWM fallback or elevated-window skip).

### `crates/glass-dwm`
#### Snapshot & Restore (Built First)
- Enumerates eligible top-level windows via `EnumWindows`.
- For each window, records:
  - `hwnd` (numeric handle value)
  - `pid` (owning process ID via `GetWindowThreadProcessId`)
  - `window_class` (via `GetClassNameW`)
  - Original DWM attributes via `DwmGetWindowAttribute`:
    - `DWMWA_SYSTEMBACKDROP_TYPE`
    - `DWMWA_WINDOW_CORNER_PREFERENCE`
    - `DWMWA_BORDER_COLOR`
    - `DWMWA_USE_IMMERSIVE_DARK_MODE`
- **Unreadable attributes:** If `DwmGetWindowAttribute` fails for any attribute on a window, the snapshot records `"use Windows default"` for that attribute and logs the failure (`HWND`, `class`, `attribute`, `HRESULT`). It must **never** abort snapshotting.
- **Elevated processes (UIPI):** Windows belonging to elevated processes that our non-elevated daemon cannot modify are skipped cleanly and logged.
- **Dynamic windows:** Any window opened *after* startup (discovered via `SetWinEventHook`) is snapshotted right before it is styled for the first time and added to `snapshot.json`, so `restore_all()` covers it too.
- **`restore_all()`:**
  1. For every entry in `snapshot.json`, checks `IsWindow(hwnd)` **and** verifies that the current `pid` and `window_class` still match the recorded entry (prevents touching a reused `HWND` belonging to a different window).
  2. Restores each saved DWM attribute, or applies Windows defaults (`DWMSBT_AUTO`, `DWMWCP_DEFAULT`, `DWMWA_COLOR_DEFAULT`, dark mode off/default) where `"use Windows default"` was recorded.
  3. Explicitly locates current `Shell_TrayWnd` and all `Shell_SecondaryTrayWnd` handles (re-queried dynamically so it works even after an `explorer.exe` restart) and ensures they are visible (`ShowWindow(SW_SHOW)`).
  4. Marks the snapshot clean and logs the restore summary.

#### Theme Applier (Built Second)
- Applies configured DWM attributes (`DwmSetWindowAttribute`) to existing eligible windows and to newly shown windows via `SetWinEventHook` (`EVENT_OBJECT_SHOW`, `EVENT_SYSTEM_FOREGROUND`).
- Skips invisible, zero-size, fullscreen/DirectX, UAC/system shell, elevated, and user-excluded windows.
- Every failed `DwmSetWindowAttribute` call falls back silently (no crash, no popup) and logs `timestamp | HWND | class | attribute | HRESULT` to `logs/glassshell.log`.

### `crates/glass-daemon`
- Lightweight native Win32 tray icon (no WebView2) with menu actions:
  - **Restore Windows** (one-click revert)
  - **Theme:** Light / Dark, Acrylic / Mica / Tabbed
  - **Pause Effects** / **Resume Effects**
  - **Open Log**
  - **Exit (Restores Windows)**
- CLI flags:
  - `--restore` — runs `restore_all()` from disk without starting the tray loop (works even if the daemon is dead).
  - `--status` — prints active lock/PID, safe-mode status, and snapshot count.
  - `--data-dir <path>` — overrides state/log directory.
  - `--test-panic` (debug/test builds only) — triggers a controlled panic to verify the panic-restore safety hook.

---

## 6. Single-Instance Enforcement & Crash Safety Net

### Single Instance & `running.lock`
- `running.lock` stores the active daemon's **PID** (and start timestamp).
- On startup:
  1. If `running.lock` exists, check whether the recorded PID is still alive (and is `glass-daemon.exe`).
  2. **If alive:** log and exit cleanly (enforces single instance; does **not** count as an unclean exit).
  3. **If dead:** treat as an unclean exit, append timestamp to `crash_state.json`, and check the crash-loop threshold.
- On clean exit, `running.lock` is removed.

### Two-Layer Crash Safety Net (Phase 1)
1. **Layer 1 — In-process guard:** Custom `std::panic::set_hook` + Win32 shutdown/console handlers (`WM_ENDSESSION`, `CTRL_C_EVENT`) call `restore_all()` synchronously before exiting.
2. **Layer 2 — Crash-loop watchdog:** If **3 unclean exits occur within 60 seconds**, `glass-daemon` automatically runs `restore_all()`, sets `safe_mode = true` (effects disabled), logs the event, and exits cleanly instead of looping.

### Known Hard-Kill / Power-Loss Limitation & Phase 5 Requirement
- A hard kill (`taskkill /f`, Task Manager End Task) or sudden power loss bypasses both in-process hooks and immediate restart detection at the moment of death.
- **Phase 1:** Acceptable because Phase 1 only applies harmless DWM visual attributes, and either the next launch or `glass-daemon.exe --restore` reverts them.
- **Phase 5 Requirement (Mandatory before hiding the taskbar):** Before Phase 5 hides the native Windows taskbar, GlassShell **must** introduce a **separate independent watchdog process** that monitors the daemon PID and immediately restores `Shell_TrayWnd` / `Shell_SecondaryTrayWnd` if the daemon dies unexpectedly.

---

## 7. Verification, Idle Benchmarks & Test Plan

### Idle Resource Benchmark (Real Numbers Required)
- Build in release mode (`cargo build --release`).
- Run `glass-daemon.exe` at idle for **60 seconds** with typical desktop windows open (Notepad, Explorer, Terminal, browser), sampling **Private Working Set (MB)** and **CPU (%)** once per second.
- Measure **twice** and report **min / median / max RAM (MB)** and **avg / peak CPU (%)** for both:
  1. **Effects ON**
  2. **Effects PAUSED**
- Compare measured RAM directly against the ~20–35 MB estimate.

### VM & System Restore Point Safety Notes
- **Primary safety net — Windows 11 x64 VM:** Take a clean VM snapshot (`Before-GlassShell-P1`) before running any binary.
  - *GPU note:* VMs without GPU acceleration may not render Mica/Acrylic visually. Use the VM to validate **safety, logging, crash recovery, and Restore Windows**; judge **visual quality** on the real PC.
- **Host PC safety net — System Restore Point:** Before running on the host PC, create a System Restore Point (`Checkpoint-Computer -Description "Before GlassShell Phase 1"` from an elevated PowerShell, or via System Properties → System Protection).
  - *Frequency note:* Windows limits System Restore Points to about **one per 24 hours** by default, so create it once before the first host run; rely on the VM snapshot as the primary repeatable safety net.

### Phase 1 Pass/Fail Test Matrix (Must Pass Before Phase 2)

| # | Test | Verification Steps & Pass Criterion |
| :--- | :--- | :--- |
| 1 | **Unit tests (`glass-core`)** | Snapshot atomic save/load, HWND PID+class mismatch rejection, `"use Windows default"` encoding, PID-alive single-instance check, 3-unclean-exits-in-60s safe-mode trip, and log rotation all pass. |
| 2 | **Restore-first check** | Built & run *before* any theme-apply code exists: snapshot live windows, verify `restore_all()` and `--restore` complete cleanly and keep taskbar visible. |
| 3 | **Theme apply, read-back & fallback logging** | Apply Acrylic/Mica + corners + Light/Dark on standard windows (Notepad, Explorer, Terminal) alongside an opaque app (browser) and an elevated window (Task Manager). Verify zero crashes/popups, every fallback/elevated skip is logged (`HWND`, `class`, `attribute`, `HRESULT`), and after **Restore Windows**, reading DWM attributes back via `DwmGetWindowAttribute` confirms they match the saved snapshot. |
| 4 | **Dynamic window (`SetWinEventHook`) lifecycle** | Open a new window *after* `glass-daemon` is already running; confirm it is snapshotted before first styling, styled automatically, and cleanly reverted (verified by attribute read-back) when `restore_all()` runs. |
| 5 | **Single-instance, forced panic & real hard kill** | (a) Launch a second instance while the first is running → exits cleanly without incrementing unclean exit count. (b) Trigger `--test-panic` → verify panic hook restores windows before exit. (c) Run real `taskkill /f /im glass-daemon.exe` → verify next start detects the dead PID in `running.lock` and increments the unclean exit counter; repeat 3x within 60s → verify automatic `restore_all()`, safe-mode log entry, and clean exit. |
| 6 | **Taskbar restore & `explorer.exe` restart** | Verify `restore_all()` handles both `Shell_TrayWnd` and `Shell_SecondaryTrayWnd` (if a second monitor is attached). Restart `explorer.exe` while daemon is running (changing taskbar/shell HWNDs) and verify daemon does not crash, handles stale HWNDs safely via PID+class checks, and still restores the new taskbar handles cleanly. |
| 7 | **Idle RAM & CPU benchmark** | Record 60-second release-build RAM (MB) and CPU (%) for both **Effects ON** and **Effects PAUSED**. |
