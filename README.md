# GlassShell

A lightweight (~1.5 MB), native Win32 + D3D11 Liquid Glass desktop shell for Windows 11 featuring GlassShell's own **Control Center UI**, floating **Liquid Glass Dock** with **GPU Genie** minimize/restore, top-center **Dynamic Island**, and a built-in **Drive Installer**.

Dock & GPU Genie engine adapted from [**MacDock**](https://github.com/GodrezJr2/MacDock) by **GodrezJr2 (Jayson Christopher Lim)** under the MIT License. See [`LICENSE`](LICENSE) and [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).

## Features

- **GlassShell Control Center** — native Windows 11/12 Liquid Glass settings app with live customization across Overview, Dock, Dynamic Island, Appearance, Animations, and Safety.
- **Liquid Glass Dock + GPU Genie** — live glass refraction, magnification, auto-hide, window fan previews, Downloads stack, Recycle Bin, and Direct3D 11 / DirectComposition Genie minimize & restore (Slow 800 ms / Classic 500 ms / Fast 300 ms + custom 150–1500 ms sliders).
- **Dynamic Island** — top-center spring-animated Liquid Glass pill with live Windows SMTC media controls (Chrome, Spotify, Edge, etc.), Open-Meteo weather, and Volume HUD; auto-hides in fullscreen.
- **Install onto Any Drive** — click **Install to Drive…** in Control Center or run `GlassShell.exe --install` to choose any drive/folder (`C:\...`, `D:\...`, etc.), create Start Menu & Desktop shortcuts, and register cleanly in Windows Installed Apps (`--uninstall` restores the taskbar first).
- **Runtime-only & Safe** — never edits files in `C:\Windows` or `System32`. Protected by a global **`Ctrl+Alt+Shift+R`** kill switch, an out-of-process **`--guard`** crash watchdog, and **`GlassShell.exe --restore`**.

## Quick Start

```powershell
# Launch GlassShell (Control Center + Dock + Dynamic Island)
.\GlassShell.exe

# Install onto any drive / folder
.\GlassShell.exe --install

# Restore Windows taskbar, work area, and stock animations anytime
.\GlassShell.exe --restore
```

## Building from Source

```powershell
cargo test --locked
cargo build --release --locked
```

Produces `target\release\GlassShell.exe`.

## License & Attribution

Licensed under the [MIT License](LICENSE).

Dock & GPU Genie engine adapted from **MacDock** by [GodrezJr2](https://github.com/GodrezJr2/MacDock) (`Copyright (c) 2026 Jayson Christopher Lim`, MIT License).
