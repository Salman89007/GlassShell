# GlassShell (Windows 11/12 Desktop Shell)

Runtime-only Windows desktop shell featuring a top-center **Dynamic Island**, a unique merged **Liquid Pill** floating glass dock, GPU-accelerated **Genie minimize/restore** and **close** animations, and an independent safety watchdog.

**Safe-First:** never modifies any file in `C:\Windows` or `System32`, requires no administrator privileges, and starts with all new shell surfaces **OFF** by default. Create a Windows System Restore Point before your first run.

---

## 1. Install

- **Installer (recommended):** run `GlassShell-<version>-Setup.exe` — installs to `%LOCALAPPDATA%\GlassShell` (user-scoped, no admin required) and creates Start Menu shortcuts.
- **Portable:** extract `GlassShell-<version>-win64-portable.zip` to any folder and run `start-glassshell.bat` (starts `gs-guard.exe` + `rustyfiles.exe --dock`).

## 2. Enable features

1. Find **GlassShell Guard** in your system tray (bottom-right, click `^` if hidden) and **right-click** it:
   - **Dynamic Island (Top Center)** — morphing HyperGlass pill with SMTC media + live audio waveform, Open-Meteo weather, countdown timer, battery, volume, Bluetooth, and notification preview.
   - **Merged GlassShell Dock (Replaces Taskbar)** — one floating Liquid Pill dock (`Start · Pinned/Running Apps | Tray · Wi-Fi · Volume · Battery · Clock · Recycle Bin`). Automatically hides the stock Windows taskbar while running and restores it on exit, crash, or kill switch.
2. Open **Settings → Animations** (`rustyfiles.exe --settings=animations`):
   - Master on/off switch (automatically overridden when Windows **Settings → Accessibility → Visual effects → Animation effects** is OFF).
   - Speed presets (**Slow 0.5x**, **Classic 1.0x**, **Fast 2.0x**) + fine slider (`0.5x – 2.0x`).
   - Individual toggles: **Dock magnification**, **Launch bounce**, **Dynamic Island morph**, **Minimize genie effect**, and **Close animation** (applied live without restart).

## 3. Restore Windows (Kill Switch)

Revert everything back to stock Windows at any time:
- Press **`Ctrl+Alt+Shift+R`** anywhere, **or**
- Right-click the **GlassShell Guard** tray icon → **Restore Windows** (or **Exit (Restores Windows)**), **or**
- Run `restore-windows.bat` (`gs-guard.exe --restore`).

This cleanly stops the dock, shows the stock Windows taskbar (`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`), restores any backed-up dock settings, and ensures `explorer.exe` is running. Even if the dock crashes or is hard-killed (`taskkill /f`), `gs-guard` automatically restores the taskbar within ~1 second.

---

## Credits & License

Built on top of **[rustyfiles](https://github.com/gelenmedya/rustyfiles)** by **Özer Güzel (gelenmedya)**, distributed under the [MIT License](LICENSE). All original upstream copyright and license notices are preserved.
