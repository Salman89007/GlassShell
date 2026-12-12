# GlassShell Phase 1 Implementation Plan

> **Execution Mode:** **Native** (`superpowers:executing-plans`) — implement step-by-step in this session, asking permission before each file or command, suggesting a commit message after each task (user runs `git` commands), and **stopping at the Task 4 manual gate** before starting Task 5.

**Goal:** Build and verify GlassShell Phase 1: a Safe-First, low-overhead Windows 11 DWM glass theme daemon (`glass-daemon`) backed by `glass-core` and `glass-dwm`, with Restore Windows and crash recovery built and verified *before* any visual effect is applied.

**Architecture:** Three Cargo workspace crates (`glass-core` for pure-Rust config/state/logging/crash-tracking, `glass-dwm` for isolated `windows-rs` DWM snapshot/restore/apply/WinEvent hooks, and `glass-daemon` for the native Win32 tray app and CLI). Every DWM call is snapshot-backed with `HWND + PID + window_class` verification and logs all fallbacks to a local rotating log file without crashing or showing popups.

**Tech Stack:** Rust (stable, 2021 edition), `windows` crate (`windows-rs` 0.58+), `serde` / `serde_json`, `chrono` (or minimal timestamp helper), native Win32 Tray API (`Shell_NotifyIconW`), PowerShell benchmark harness.

**Spec:** [2026-12-12-glassshell-phase1-design.md](../specs/2026-12-12-glassshell-phase1-design.md)

---

## Global Constraints

- **Safe-First:** Never modify or patch protected Windows system files or registry keys.
- **No empty future crates:** Create only `Cargo.toml`, `crates/glass-core`, `crates/glass-dwm`, and `crates/glass-daemon`.
- **Restore before effects:** Snapshot + `restore_all()` + `--restore` MUST be implemented and verified before any code calls `DwmSetWindowAttribute` to apply a visual theme.
- **Fallback logging:** Never crash or show a popup on DWM failure; log `timestamp | HWND | class | attribute | HRESULT` to `logs/glassshell.log`. Logs record **window class only — never window titles** (privacy).
- **No silent HWND reuse:** Snapshot stores `hwnd`, `pid`, `window_class`; `restore_all()` verifies both `pid` and `window_class` before modifying any window.
- **Simple, well-commented Rust:** Favor explicit structs, plain functions, and clear `unsafe` FFI comments for a C/C++ developer.
- **Portable dev data dir:** Default to `--data-dir ./data` during dev/test so nothing is written outside `z:\GlassShell\`.
- **Default exclusions:** Always skip `Progman`, `WorkerW`, `Shell_TrayWnd`, `Shell_SecondaryTrayWnd`, Start menu / search host windows (`StartMenuExperienceHost.exe`, `SearchHost.exe`, `ShellExperienceHost.exe`, `Windows.UI.Core.CoreWindow`), elevated (UIPI) windows, and GlassShell's own windows (current PID).
- **Idle RAM target:** ~20–35 MB is an **estimate** to verify in Task 7 (both Effects ON and Effects PAUSED), not a presupposed fact.

---

## Rust Quick Primer (for C/C++ Developers)

Short cheat sheet for Rust concepts used across this plan:
- **Cargo workspace (`Cargo.toml`):** Like a CMake superbuild managing multiple libraries (`glass-core`, `glass-dwm`) and an executable (`glass-daemon`) that share one `target/` build folder and `Cargo.lock`.
- **Ownership & borrowing (`T`, `&T`, `&mut T`):** Like C++ move semantics by default (`T` moves ownership), `const T&` (`&T`, multiple readers allowed), and exclusive `T&` (`&mut T`, only one writer at a time—checked at compile time, no runtime cost).
- **`Option<T>`:** Like `std::optional<T>` (`Some(val)` or `None`), replacing nullable pointers/sentinel values.
- **`Result<T, E>` & `?` operator:** Like returning an error code + value (`std::expected<T, E>`). Writing `foo()?` returns the error early to the caller if `foo()` failed—no exceptions.
- **`enum` with data (tagged union):** Like a type-safe C `union` + tag (`enum SavedAttr { Value(u32), UseWindowsDefault }`). The compiler forces you to handle every variant in `match`.
- **`#[derive(...)]` (traits):** Compiler-generated boilerplate (like `Serialize`/`Deserialize` for JSON, `Debug` for printing, `Clone`/`PartialEq`).
- **`unsafe { ... }`:** Required when calling Win32 C FFI functions (`windows-rs`). We isolate all `unsafe` blocks inside `glass-dwm` and the tray boilerplate in `glass-daemon`, keeping `glass-core` 100% safe Rust.
- **`Drop` trait:** Rust's RAII destructor (same idea as a C++ destructor `~Guard()`), used to clean up `running.lock` or Win32 handles automatically when a value goes out of scope.

---

## Review Focus (Edge Cases Pinned to Tasks)

1. **Corrupt or truncated `snapshot.json` / `crash_state.json`** → must not panic on load; log error and fall back to empty/safe state *(pinned in Task 1 & Task 2)*.
2. **Stale `running.lock` whose PID was recycled by another process** → `running.lock` stores `pid` + `process_start_time` (Win32 `GetProcessTimes` creation time), and startup verifies PID liveness, image name (`glass-daemon.exe`), AND matching creation time before treating as an active instance *(pinned in Task 2 & Task 3)*.
3. **Window closed or `HWND` reused by a different PID/class before `restore_all()`** → skip safely and log mismatch; never touch the wrong window *(pinned in Task 3)*.
4. **`explorer.exe` restarted while daemon is running** → taskbar handles change; `restore_all()` must re-query `Shell_TrayWnd` and `Shell_SecondaryTrayWnd` dynamically instead of caching stale handles *(pinned in Task 3 & Task 7)*.
5. **Elevated (UIPI) window or unsupported DWM attribute (`E_ACCESSDENIED` / `E_INVALIDARG`)** → snapshot records `UseWindowsDefault` and logs it; applier skips and logs it with zero crashes or popups *(pinned in Task 3 & Task 5)*.

---

## File Map (Phase 1)

```text
z:\GlassShell\
├── Cargo.toml
├── crates/
│   ├── glass-core/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs          # Public exports
│   │       ├── config.rs       # ThemeMode, BackdropStyle, Config, DataPaths
│   │       ├── logger.rs       # Rotating local file logger (logs/glassshell.log)
│   │       ├── snapshot.rs     # SavedAttr, WindowSnapshot, SnapshotStore (atomic JSON)
│   │       └── safety.rs       # Single-instance PID lock + 3-in-60s crash-loop tracker
│   ├── glass-dwm/
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs          # Public exports
│   │       ├── win32.rs        # Safe wrappers: EnumWindows, PID/class, elevated check, taskbar HWNDs
│   │       ├── restore.rs      # snapshot_windows(), snapshot_single(), restore_all() [BUILT FIRST]
│   │       ├── theme.rs        # apply_theme_to_window(), apply_theme_all() [BUILT SECOND]
│   │       └── hook.rs         # SetWinEventHook listener for newly shown windows
│   └── glass-daemon/
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs         # CLI parsing (--restore, --status, --data-dir, --test-panic), startup/safety wiring
│           └── tray.rs         # Native Win32 hidden message window + tray icon & menu
└── scripts/
│   └── bench-idle.ps1              # 60s idle RAM/CPU sampler (Effects ON vs. PAUSED)
└── docs/superpowers/plans/
    └── 2026-12-12-glassshell-phase1.md
```

---

## Tasks

### Task 0: Toolchain Preflight Check (No Installs)
**Test type:** Command check (ask permission before running)

- [ ] **Step 1: Check Rust toolchain & MSVC Build Tools**
  - Run read-only checks for `rustup --version`, `rustc --version`, `cargo --version`, and MSVC linker/Build Tools (`vswhere.exe` or `where.exe link.exe`).
  - Report installed versions or anything missing.
  - **Rule:** Do NOT install or modify any toolchain without explicit user permission.

---

### Task 1: Workspace Setup + `glass-core` Config, Atomic Storage & Rotating Logger
**Test type:** Automated unit tests (`cargo test -p glass-core`)

**Files:**
- Modify: `.gitignore` (add `target/` and `data/`)
- Create: `Cargo.toml`
- Create: `crates/glass-core/Cargo.toml`
- Create: `crates/glass-core/src/lib.rs`
- Create: `crates/glass-core/src/config.rs`
- Create: `crates/glass-core/src/logger.rs`

**Interfaces:**
- Produces:
  - `DataPaths::new(base_dir: PathBuf) -> DataPaths` (paths for `snapshot.json`, `crash_state.json`, `running.lock`, `logs/glassshell.log`)
  - `Config` (`theme_mode: ThemeMode`, `backdrop: BackdropStyle`, `border_color_rgb: Option<u32>`, `excluded_processes: Vec<String>`, `excluded_classes: Vec<String>`) — default exclusions include `Progman`, `WorkerW`, `Shell_TrayWnd`, `Shell_SecondaryTrayWnd`, `Windows.UI.Core.CoreWindow`, `StartMenuExperienceHost.exe`, `SearchHost.exe`, `ShellExperienceHost.exe` (plus GlassShell's own PID at runtime).
  - `atomic_write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()>`
  - `load_json_or_default<T: DeserializeOwned + Default>(path: &Path, logger: &Logger) -> T`
  - `Logger::new(log_path: PathBuf, max_bytes: u64) -> io::Result<Logger>`
  - `Logger::info(&self, msg: &str)`, `Logger::warn(&self, msg: &str)`, `Logger::fallback(&self, hwnd: isize, class: &str, attr: &str, hresult: i32)`

- [ ] **Step 1: Update `.gitignore` and scaffold workspace `Cargo.toml` + `crates/glass-core/Cargo.toml`**
  - Add `target/` and `data/` to `.gitignore`.
  - Workspace members initially: `["crates/glass-core"]` (add `glass-dwm` and `glass-daemon` in Tasks 3 and 4 so every task compiles cleanly).
  - Dependencies for `glass-core`: `serde = { version = "1", features = ["derive"] }`, `serde_json = "1"`.

- [ ] **Step 2: Write failing unit tests in `crates/glass-core/src/config.rs` and `logger.rs`**
  - `test_atomic_write_and_load_roundtrip`: writes `Config`, reloads, asserts equality and confirms no `.tmp` file remains.
  - `test_corrupt_json_falls_back_to_default_and_logs`: writes `"{broken json"` to disk, calls `load_json_or_default`, asserts default returned and error logged.
  - `test_logger_fallback_format_and_rotation`: calls `logger.fallback(0x1234, "Notepad", "DWMWA_SYSTEMBACKDROP_TYPE", -2147024891)` and asserts line contains `0x1234`, `Notepad`, `DWMWA_SYSTEMBACKDROP_TYPE`, `0x80070005`; writes past `max_bytes` (e.g., 512 bytes in test) and asserts `.log.1` backup exists.

- [ ] **Step 3: Run tests to confirm they fail**
  - Run: `cargo test -p glass-core`
  - Expected: FAIL (unimplemented functions).

- [ ] **Step 4: Implement `config.rs`, `logger.rs`, `lib.rs`**
  - *Rust note:* `Logger` wraps a `std::sync::Mutex<File>` so multiple threads (main tray thread + panic hook) can log safely without data races—like a C++ `std::mutex` guarding a file handle.
  - Atomic write writes to `<path>.tmp`, flushes, and renames over `<path>`.

- [ ] **Step 5: Run tests to verify pass**
  - Run: `cargo test -p glass-core`
  - Expected: PASS (all unit tests green).

---

### Task 2: `glass-core` Snapshot Model, PID Single-Instance Lock & Crash-Loop Watchdog
**Test type:** Automated unit tests (`cargo test -p glass-core`)

**Files:**
- Create: `crates/glass-core/src/snapshot.rs`
- Create: `crates/glass-core/src/safety.rs`
- Modify: `crates/glass-core/src/lib.rs`

**Interfaces:**
- Consumes: `DataPaths`, `Logger`, `atomic_write_json`, `load_json_or_default` from Task 1.
- Produces:
  - `enum SavedAttr { Value(u32), UseWindowsDefault }`
  - `struct WindowSnapshot { hwnd: isize, pid: u32, window_class: String, backdrop: SavedAttr, corner: SavedAttr, border_color: SavedAttr, dark_mode: SavedAttr }`
  - `struct SnapshotFile { version: u32, windows: Vec<WindowSnapshot> }`
  - `SnapshotFile::upsert(&mut self, entry: WindowSnapshot)` (adds if `hwnd` not yet recorded, preserving the *original* pre-GlassShell values)
  - `SnapshotFile::matches_identity(entry: &WindowSnapshot, live_pid: u32, live_class: &str) -> bool`
  - `struct LockInfo { pid: u32, process_start_time: u64 }` (stored in `running.lock`)
  - `enum StartupDecision { Proceed(LockGuard), AlreadyRunning { pid: u32 }, SafeModeTripped { recent_crashes: usize } }`
  - `evaluate_startup<F>(paths: &DataPaths, current_lock: LockInfo, now_epoch_secs: u64, is_same_daemon_alive: F, logger: &Logger) -> io::Result<StartupDecision>` where `F: Fn(&LockInfo) -> bool`

- [ ] **Step 1: Write failing unit tests in `snapshot.rs` and `safety.rs`**
  - `test_snapshot_upsert_preserves_original_state`: calling `upsert` twice for the same `hwnd` keeps the first (pre-styled) attributes.
  - `test_snapshot_identity_check_rejects_reused_hwnd`: `matches_identity` returns `false` if `pid` differs OR `window_class` differs.
  - `test_single_instance_blocks_when_pid_and_start_time_match`: `running.lock` has `{ pid: 4242, process_start_time: 1000 }`, fake `is_same_daemon_alive == true` → returns `AlreadyRunning { pid: 4242 }` and does NOT add a crash timestamp.
  - `test_recycled_pid_with_different_start_time_not_treated_as_running`: `running.lock` has `{ pid: 4242, process_start_time: 1000 }`, `is_same_daemon_alive == false` (simulating dead process or recycled PID with a newer creation time) → counts 1 unclean exit and returns `Proceed`.
  - `test_three_unclean_exits_in_60s_trips_safe_mode`: 3 stale-lock startups within 60s → 3rd returns `SafeModeTripped { recent_crashes: 3 }`.
  - `test_old_crashes_outside_60s_window_expire`: 2 crashes at `t=100`, 1 crash at `t=200` → does NOT trip safe mode.
  - `test_lock_guard_removes_lock_on_drop`: dropping `LockGuard` deletes `running.lock`.

- [ ] **Step 2: Run tests to confirm failure**
  - Run: `cargo test -p glass-core`
  - Expected: FAIL.

- [ ] **Step 3: Implement `snapshot.rs` and `safety.rs`**
  - *Rust note:* `evaluate_startup` takes a closure `is_same_daemon_alive: F` (like a C++ `std::function<bool(const LockInfo&)>` passed by template) so unit tests can mock process+creation-time checks without spawning real Windows processes. `LockGuard` implements `Drop` (RAII) to delete `running.lock` on normal exit.

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p glass-core`
  - Expected: PASS.

---

### Task 3: `glass-dwm` Snapshot & Restore Engine (NO Visual Effects Yet!)
**Test type:** Automated unit tests (`cargo test -p glass-dwm`) + **Manual VM test** (verified via Task 4 CLI before Task 5 starts)

**Files:**
- Modify: `Cargo.toml` (add `"crates/glass-dwm"`)
- Create: `crates/glass-dwm/Cargo.toml`
- Create: `crates/glass-dwm/src/lib.rs`
- Create: `crates/glass-dwm/src/win32.rs`
- Create: `crates/glass-dwm/src/restore.rs`

**Interfaces:**
- Consumes: `WindowSnapshot`, `SnapshotFile`, `SavedAttr`, `Logger` from `glass-core`.
- Produces:
  - `current_process_lock_info() -> LockInfo` (reads current PID + Win32 `GetProcessTimes` creation `FILETIME`)
  - `is_same_glass_daemon_alive(lock: &LockInfo) -> bool` (checks process open/exit code, executable name ends with `glass-daemon.exe`, AND `GetProcessTimes` creation time matches `lock.process_start_time`)
  - `read_window_identity(hwnd: isize) -> Option<(u32, String)>` (`IsWindow` + `GetWindowThreadProcessId` + `GetClassNameW`)
  - `is_elevated_window(pid: u32) -> bool` (detects UIPI / elevated processes we cannot modify)
  - `snapshot_single_window(hwnd: isize, logger: &Logger) -> Option<WindowSnapshot>` (reads DWM attributes; records `SavedAttr::UseWindowsDefault` and logs if `DwmGetWindowAttribute` fails; skips & logs elevated windows; never logs window titles)
  - `snapshot_all_windows(excluded_procs: &[String], excluded_classes: &[String], logger: &Logger) -> SnapshotFile`
  - `restore_all(snapshot: &SnapshotFile, logger: &Logger) -> RestoreReport` (verifies `IsWindow` + `pid` + `window_class`, restores saved or default DWM attributes, dynamically queries `Shell_TrayWnd` and all `Shell_SecondaryTrayWnd` handles and calls `ShowWindow(SW_SHOW)` **only if `!IsWindowVisible(hwnd)`**)

- [ ] **Step 1: Add `crates/glass-dwm/Cargo.toml` with minimal `windows` features**
  - Features: `Win32_Foundation`, `Win32_Graphics_Dwm`, `Win32_UI_WindowsAndMessaging`, `Win32_System_Threading`, `Win32_UI_Accessibility`.

- [ ] **Step 2: Write unit tests in `crates/glass-dwm/src/restore.rs`**
  - `test_restore_skips_invalid_hwnd`: passes a bogus `HWND` (e.g., `0x7FFF_0001`), asserts `RestoreReport.skipped_closed == 1` and zero errors.
  - `test_restore_skips_mismatched_pid_or_class`: takes a real handle (e.g., `GetDesktopWindow()`), puts wrong `pid` in `WindowSnapshot`, calls `restore_all`, asserts `RestoreReport.skipped_mismatch == 1`.
  - `test_daemon_pid_check_rejects_nonexistent_pid`: calls `is_same_glass_daemon_alive(&LockInfo { pid: 999_999, process_start_time: 0 })` → `false`.
  - `test_restore_reverts_changed_dwm_attribute_on_own_window` (**positive-path revert test**): creates a temporary Win32 window owned by the test process, snapshots it via `snapshot_single_window`, changes a DWM attribute (e.g., `DWMWA_USE_IMMERSIVE_DARK_MODE` or `DWMWA_WINDOW_CORNER_PREFERENCE`), calls `restore_all()`, reads the attribute back with `DwmGetWindowAttribute`, asserts it matches the original snapshot, and destroys the test window.

- [ ] **Step 3: Implement `win32.rs` and `restore.rs` (NO theme-applying functions yet!)**
  - *Rust note:* Every Win32 API call sits inside a small, commented `unsafe { ... }` block in `win32.rs` and immediately converts `HRESULT`/`BOOL` into a safe Rust `Result` or `Option`.
  - For `Shell_SecondaryTrayWnd`, use `EnumWindows` matching class name `"Shell_SecondaryTrayWnd"` (never cache taskbar HWNDs across calls so `explorer.exe` restarts are handled automatically).

- [ ] **Step 4: Run tests to verify pass**
  - Run: `cargo test -p glass-dwm`
  - Expected: PASS.

---

### Task 4: `glass-daemon` Restore-First CLI (`--restore`, `--status`, `--data-dir`)
**Test type:** Automated CLI integration test + **Manual VM test (GATE before Task 5)**

**Files:**
- Modify: `Cargo.toml` (add `"crates/glass-daemon"`)
- Create: `crates/glass-daemon/Cargo.toml`
- Create: `crates/glass-daemon/src/main.rs`

**Interfaces:**
- Consumes: `glass-core` (`DataPaths`, `Logger`, `SnapshotFile`, `evaluate_startup`), `glass-dwm` (`snapshot_all_windows`, `restore_all`, `current_process_lock_info`, `is_same_glass_daemon_alive`).
- Produces:
  - `glass-daemon.exe --snapshot-only --data-dir ./data` (captures live desktop snapshot to disk without modifying any window)
  - `glass-daemon.exe --restore --data-dir ./data` (loads `snapshot.json`, runs `restore_all()`, prints `RestoreReport`)
  - `glass-daemon.exe --status --data-dir ./data` (prints lock PID, snapshot count, safe-mode state)

- [ ] **Step 1: Implement CLI argument parsing and Restore-First commands in `main.rs`**
  - Keep argument parsing dependency-free (`std::env::args()`) to minimize binary size and compile time.

- [ ] **Step 2: Run workspace build & tests**
  - Run: `cargo test --workspace`
  - Expected: PASS (all `glass-core` and `glass-dwm` tests green, `glass-daemon` builds cleanly).

- [ ] **Step 3: MANUAL VERIFICATION GATE (VM / Restore Point — Test Matrix #2)**
  - *Note:* `--snapshot-only` + `--restore` alone only proves there are no errors (nothing was changed yet). Actual revert behavior is proven by the positive-path test from Task 3.
  - **You test manually (before we write ANY visual-effect code):**
    1. Run `cargo test -p glass-dwm test_restore_reverts_changed_dwm_attribute_on_own_window -- --nocapture` and confirm the positive-path revert test passes on your Windows 11 environment.
    2. Run `glass-daemon.exe --snapshot-only --data-dir .\data`.
    3. Inspect `.\data\snapshot.json` (confirm real `hwnd`, `pid`, `window_class`, and `"UseWindowsDefault"` entries where unreadable) and `.\data\logs\glassshell.log` (confirm elevated windows like Task Manager are skipped & logged cleanly, with **no window titles** logged).
    4. Run `glass-daemon.exe --restore --data-dir .\data` and confirm zero errors and taskbar remains visible.

---

### Task 5: `glass-dwm` Safe Theme Applier + `SetWinEventHook` + Fallback Logging
**Test type:** Automated unit tests (`cargo test -p glass-dwm`) + **Manual VM/Host test (Test Matrix #3 & #4)**

**Files:**
- Create: `crates/glass-dwm/src/theme.rs`
- Create: `crates/glass-dwm/src/hook.rs`
- Modify: `crates/glass-dwm/src/lib.rs`

**Interfaces:**
- Consumes: `Config`, `ThemeMode`, `BackdropStyle`, `SnapshotFile`, `Logger` (`glass-core`); `snapshot_single_window`, `is_elevated_window` (`glass-dwm`).
- Produces:
  - `apply_theme_to_window(hwnd: isize, config: &Config, snapshot: &mut SnapshotFile, logger: &Logger) -> ApplyOutcome` (snapshots first via `upsert` if unseen, then applies `DWMWA_SYSTEMBACKDROP_TYPE`, `DWMWA_WINDOW_CORNER_PREFERENCE`, `DWMWA_BORDER_COLOR`, `DWMWA_USE_IMMERSIVE_DARK_MODE`; logs every failed attribute as a fallback without failing)
  - `apply_theme_all(config: &Config, snapshot: &mut SnapshotFile, logger: &Logger) -> ApplyReport`
  - `WinEventWatcher::start(callback: Box<dyn Fn(isize)>) -> io::Result<WinEventWatcher>` (installs `SetWinEventHook` for `EVENT_OBJECT_SHOW` and `EVENT_SYSTEM_FOREGROUND`; unhooks automatically in `Drop`)
  - `verify_restored_matches_snapshot(snapshot: &SnapshotFile, logger: &Logger) -> VerifyReport` (reads DWM attributes back via `DwmGetWindowAttribute` to verify Test Matrix #3/#4 read-back)

- [ ] **Step 1: Write unit tests for exclusion filtering & attribute mapping in `theme.rs`**
  - `test_excluded_process_and_class_skipped`: confirms `excluded_processes` and `excluded_classes` (including `Progman`, `WorkerW`, `Shell_TrayWnd`, `Shell_SecondaryTrayWnd`, `Windows.UI.Core.CoreWindow`, `SearchHost.exe`, `StartMenuExperienceHost.exe`, and current PID) match case-insensitively and skip styling.
  - `test_backdrop_enum_maps_to_win32_constants`: verifies Acrylic (`DWMSBT_TRANSIENTWINDOW = 3`), Mica (`DWMSBT_MAINWINDOW = 2`), Tabbed (`DWMSBT_TABBEDWINDOW = 4`).

- [ ] **Step 2: Implement `theme.rs` and `hook.rs`**
  - *Rust note:* `SetWinEventHook` uses a C-ABI callback (`unsafe extern "system" fn(...)`) that runs on the thread's Win32 message loop; it posts a custom `WM_APP + 1` message with the `HWND` to the daemon's hidden window so all snapshot/apply work stays single-threaded and race-free (no locks needed in the hook callback!).
  - Every `apply_theme_to_window` call snapshots the window *before* applying any attribute and flushes `snapshot.json` atomically.

- [ ] **Step 3: Run tests**
  - Run: `cargo test --workspace`
  - Expected: PASS.

---

### Task 6: `glass-daemon` Native Win32 Tray App, Panic Guard & Crash Safety Net
**Test type:** Automated tests (`cargo test --workspace`) + **Manual VM test (Test Matrix #5)**

**Files:**
- Create: `crates/glass-daemon/src/tray.rs`
- Modify: `crates/glass-daemon/src/main.rs`

**Interfaces:**
- Consumes: `glass-core` (`Config`, `DataPaths`, `Logger`, `SnapshotFile`, `evaluate_startup`), `glass-dwm` (`apply_theme_all`, `apply_theme_to_window`, `restore_all`, `verify_restored_matches_snapshot`, `WinEventWatcher`).
- Produces:
  - Native Win32 system tray icon + popup menu: **Restore Windows**, **Theme (Light / Dark)**, **Backdrop (Acrylic / Mica / Tabbed)**, **Pause / Resume Effects**, **Open Log**, **Exit (Restores Windows)**.
  - **Pause / Resume behavior:** Clicking **Pause Effects** calls `restore_all()` and stops `SetWinEventHook` styling (`paused = true`); clicking **Resume Effects** sets `paused = false` and re-applies the active theme (`apply_theme_all()`).
  - **Explorer restart resilience:** Registers `"TaskbarCreated"` via `RegisterWindowMessageW` and re-creates the tray icon (`Shell_NotifyIconW(NIM_ADD, ...)`) whenever `TaskbarCreated` arrives.
  - In-process safety net: custom `std::panic::set_hook` + `WM_ENDSESSION` / `SetConsoleCtrlHandler` calling `restore_all()`.
  - Crash-loop safety net wired via `evaluate_startup` (3 unclean exits in 60s → auto `restore_all()`, `safe_mode`, log, clean exit).
  - Flags: `--test-panic` compiled **only under `#[cfg(debug_assertions)]`** (absent in release builds), `--verify-restore` (runs `verify_restored_matches_snapshot` for read-back confirmation).

- [ ] **Step 1: Implement `tray.rs` (hidden Win32 message window + `Shell_NotifyIconW` + `TaskbarCreated`)**
  - *Rust note:* Using a single Win32 `GetMessageW` loop on the main thread handles tray clicks, `TaskbarCreated`, `WM_ENDSESSION`, and `SetWinEventHook` callbacks with zero polling and near-zero idle CPU. `#[cfg(debug_assertions)]` is Rust's compile-time conditional compilation (like `#ifdef _DEBUG` in C/C++), ensuring `--test-panic` is completely stripped from release builds.

- [ ] **Step 2: Wire startup sequence, panic hook, and message loop in `main.rs`**
  - Startup order:
    1. Open `Logger`.
    2. Call `evaluate_startup(...)` with `current_process_lock_info()` and `is_same_glass_daemon_alive`.
    3. If `AlreadyRunning` → log & exit 0.
    4. If `SafeModeTripped` → load `snapshot.json`, call `restore_all()`, log safe mode, exit 0.
    5. If `Proceed(lock_guard)` → install panic hook (capturing `DataPaths`), apply initial theme (snapshotting first), start `WinEventWatcher`, enter tray message loop.
    6. On clean exit → call `restore_all()`, drop `lock_guard` (removes `running.lock`).

- [ ] **Step 3: Build release binary & run all automated tests**
  - Run: `cargo test --workspace` and `cargo build --release`
  - Expected: PASS, `target\release\glass-daemon.exe` built cleanly.

---

### Task 7: Phase 1 Manual Verification Matrix & 60-Second Idle Benchmarks
**Test type:** **Manual verification (VM primary + Real PC visual check + Multi-monitor / `explorer.exe` restart)**

**Files:**
- Create: `scripts/bench-idle.ps1` (approved 60-second PowerShell sampler measuring Private Working Set MB and CPU % for `glass-daemon.exe`).

- [ ] **Step 1: Prepare safety nets (Manual)**
  - **VM (primary):** Take clean Windows 11 x64 VM snapshot (`Before-GlassShell-P1`). *(Note: VMs without GPU acceleration may not render Mica/Acrylic; use the VM for safety/restore/crash tests and the real PC for visual quality.)*
  - **Host PC (before first real-PC run):** Create one System Restore Point (`Checkpoint-Computer -Description "Before GlassShell Phase 1"`). *(Note: Windows limits restore points to ~1 per 24 hours by default.)*

- [ ] **Step 2: Run Test Matrix #3 & #4 — Apply, Dynamic Windows & Attribute Read-Back (Manual)**
  1. Launch `target\release\glass-daemon.exe --data-dir .\data` with Notepad, Explorer, Windows Terminal, a browser (opaque), and Task Manager (elevated) open.
  2. Open a **new** Notepad window *after* startup; confirm it is added to `snapshot.json` and styled automatically.
  3. Inspect `.\data\logs\glassshell.log`: confirm elevated/unsupported skips and fallbacks are logged with `HWND`, `class`, `attribute`, `HRESULT`, with zero popups/crashes.
  4. Click tray **Restore Windows** (and test `--restore --verify-restore`): confirm read-back of DWM attributes matches the saved snapshot for both startup and dynamically opened windows.

- [ ] **Step 3: Run Test Matrix #5 — Single Instance, Forced Panic & Real `taskkill /f` (Manual, VM)**
  1. Launch a second `glass-daemon.exe` while the first is running → confirm it exits cleanly without incrementing crash count.
  2. Run debug build `target\debug\glass-daemon.exe --test-panic --data-dir .\data` → confirm panic hook runs `restore_all()` and windows revert. *(Also confirm release build rejects `--test-panic` since it is gated behind `#[cfg(debug_assertions)]`.)*
  3. Launch `glass-daemon.exe`, then run `taskkill /f /im glass-daemon.exe` → confirm next start detects the dead PID in `running.lock` and increments unclean exit count. Repeat 3 times within 60 seconds → confirm automatic `restore_all()`, safe-mode log entry, and clean exit.

- [ ] **Step 4: Run Test Matrix #6 — Multi-Monitor Taskbar & `explorer.exe` Restart (Manual)**
  1. If a second monitor is attached, confirm `restore_all()` logs and handles both `Shell_TrayWnd` and `Shell_SecondaryTrayWnd`.
  2. While `glass-daemon.exe` is running, restart `explorer.exe` (Task Manager → Restart Windows Explorer) → confirm daemon does not crash, **re-creates its tray icon** upon receiving `TaskbarCreated`, safely skips stale HWNDs via PID+class checks, and still restores the new taskbar handles cleanly.

- [ ] **Step 5: Run Test Matrix #7 — 60-Second Release Idle Benchmarks (Manual, Real PC)**
  - Run `target\release\glass-daemon.exe` for 60 seconds sampling Private Working Set (MB) and CPU (%) every 1 second:
    1. **Effects ON** → record min / median / max RAM (MB) and avg / peak CPU (%).
    2. **Effects PAUSED** (via tray menu) → record min / median / max RAM (MB) and avg / peak CPU (%).
  - Compare measured RAM against the ~20–35 MB estimate and record the actual numbers in the Phase 1 completion report.
