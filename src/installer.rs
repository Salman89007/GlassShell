//! Native Windows drive installer & uninstaller for GlassShell.
//!
//! - Lets the user choose ANY drive and folder (e.g. `D:\GlassShell` or `%LOCALAPPDATA%\Programs\GlassShell`)
//!   using the modern Windows folder picker (`IFileOpenDialog` + `FOS_PICKFOLDERS`).
//! - Copies `GlassShell.exe` to the chosen folder, creates Start Menu + Desktop `.lnk` shortcuts,
//!   and registers GlassShell in Windows Installed Apps (`HKCU\...\Uninstall\GlassShell`).
//! - `--uninstall` always restores the Windows taskbar, work area, and stock minimize animation first.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FileOpenDialog, IFileOpenDialog, IShellLinkW, SHGetKnownFolderPath,
    ShellLink, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, KNOWN_FOLDER_FLAG, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO,
};

use crate::shell::wide;

const UNINSTALL_KEY: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\GlassShell");

/// Returns the currently registered install directory, if installed.
pub fn installed_dir() -> Option<PathBuf> {
    let mut buf = [0u16; 520];
    let mut len = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            UNINSTALL_KEY,
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut len),
        )
    }
    .is_ok();
    if !ok || len < 2 {
        return None;
    }
    let slice = &buf[..(len as usize / 2).saturating_sub(1)];
    let s = String::from_utf16_lossy(slice);
    let p = PathBuf::from(s);
    p.join("GlassShell.exe").exists().then_some(p)
}

/// Interactive drive/folder installation flow triggered from Control Center or `--install`.
pub fn interactive_install(owner: HWND) -> Option<PathBuf> {
    let chosen_parent = pick_install_folder(owner)?;
    let target_dir = normalize_install_dir(&chosen_parent);

    match install_to(&target_dir, true, true) {
        Ok(exe_path) => {
            let ask = wide(&format!(
                "GlassShell has been installed to:\n{}\n\nShortcuts were added to your Start Menu and Desktop, and GlassShell is registered in Windows Installed Apps.\n\nStart GlassShell automatically when you sign in to Windows?",
                target_dir.display()
            ));
            let res = unsafe {
                MessageBoxW(
                    owner,
                    PCWSTR(ask.as_ptr()),
                    w!("GlassShell Installed"),
                    MB_YESNO | MB_ICONQUESTION,
                )
            };
            if res == IDYES {
                set_login_for_exe(&exe_path);
            }
            Some(target_dir)
        }
        Err(err) => {
            let msg = wide(&format!("Could not install GlassShell:\n\n{err}"));
            unsafe {
                MessageBoxW(owner, PCWSTR(msg.as_ptr()), w!("GlassShell Installer"), MB_OK | MB_ICONERROR);
            }
            None
        }
    }
}

/// Ensure we install into a dedicated `GlassShell` subfolder unless the chosen folder is already named `GlassShell`.
pub fn normalize_install_dir(chosen: &Path) -> PathBuf {
    let ends_with_name = chosen
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("GlassShell"));
    if ends_with_name {
        chosen.to_path_buf()
    } else {
        chosen.join("GlassShell")
    }
}

/// Non-interactive install helper (also unit-tested). Copies current executable into `target_dir\GlassShell.exe`,
/// creates shortcuts, and writes the HKCU Installed Apps registration.
pub fn install_to(target_dir: &Path, start_menu: bool, desktop: bool) -> Result<PathBuf, String> {
    let src = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    std::fs::create_dir_all(target_dir)
        .map_err(|e| format!("Cannot create folder {}: {e}", target_dir.display()))?;
    let dst = target_dir.join("GlassShell.exe");
    let same = src
        .canonicalize()
        .ok()
        .zip(dst.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    if !same {
        std::fs::copy(&src, &dst)
            .map_err(|e| format!("Cannot copy GlassShell.exe to {}: {e}", dst.display()))?;
    }

    if start_menu {
        if let Some(sm) = start_menu_shortcut() {
            let _ = create_shortcut(&sm, &dst, target_dir, "GlassShell — Liquid Glass Desktop Shell");
        }
    }
    if desktop {
        if let Some(dt) = desktop_shortcut() {
            let _ = create_shortcut(&dt, &dst, target_dir, "GlassShell — Liquid Glass Desktop Shell");
        }
    }
    write_uninstall_entry(target_dir, &dst);
    Ok(dst)
}

/// Uninstall GlassShell cleanly: always restores taskbar/work-area first, then removes shortcuts,
/// startup entry, and Windows Installed Apps registration, and schedules install folder cleanup.
pub fn run_uninstall() {
    let ask = wide(
        "Uninstall GlassShell?\n\nYour Windows taskbar, work area, and stock animations will be restored first.",
    );
    let res = unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(ask.as_ptr()),
            w!("Uninstall GlassShell"),
            MB_YESNO | MB_ICONQUESTION,
        )
    };
    if res != IDYES {
        return;
    }

    crate::guard::run_restore();
    crate::guard::set_login(false);

    if let Some(sm) = start_menu_shortcut() {
        let _ = std::fs::remove_file(sm);
    }
    if let Some(dt) = desktop_shortcut() {
        let _ = std::fs::remove_file(dt);
    }
    let dir = installed_dir();
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, UNINSTALL_KEY);
    }

    let done = wide("GlassShell has been uninstalled and your Windows taskbar has been restored.");
    unsafe {
        MessageBoxW(HWND::default(), PCWSTR(done.as_ptr()), w!("GlassShell Uninstalled"), MB_OK | MB_ICONINFORMATION);
    }

    // Schedule silent delayed removal AFTER the confirmation dialog closes so the process actually exits first.
    // Pass paths through environment variables to avoid cmd.exe quoting/metacharacter issues.
    if let Some(d) = dir {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let exe = d.join("GlassShell.exe");
        let _ = std::process::Command::new("cmd.exe")
            .args([
                "/C",
                "ping 127.0.0.1 -n 3 > nul & del /f /q \"%GS_DEL_EXE%\" & rmdir \"%GS_DEL_DIR%\"",
            ])
            .env("GS_DEL_EXE", &exe)
            .env("GS_DEL_DIR", &d)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

fn pick_install_folder(owner: HWND) -> Option<PathBuf> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dlg.GetOptions().ok()?;
        let _ = dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);
        let title = wide("Choose Drive or Folder to Install GlassShell");
        let _ = dlg.SetTitle(PCWSTR(title.as_ptr()));
        let ok_lbl = wide("Install Here");
        let _ = dlg.SetOkButtonLabel(PCWSTR(ok_lbl.as_ptr()));
        if dlg.Show(owner).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let path = raw.to_string().ok().map(PathBuf::from);
        windows::Win32::System::Com::CoTaskMemFree(Some(raw.0 as *const _));
        path
    }
}

fn start_menu_shortcut() -> Option<PathBuf> {
    let appdata = std::env::var("APPDATA").ok()?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("GlassShell.lnk"),
    )
}

fn desktop_shortcut() -> Option<PathBuf> {
    if let Ok(raw) = unsafe { SHGetKnownFolderPath(&FOLDERID_Desktop, KNOWN_FOLDER_FLAG(0), None) } {
        let path = unsafe { raw.to_string().ok().map(PathBuf::from) };
        unsafe { CoTaskMemFree(Some(raw.0 as *const _)) };
        if let Some(p) = path {
            return Some(p.join("GlassShell.lnk"));
        }
    }
    let profile = std::env::var("USERPROFILE").ok()?;
    Some(PathBuf::from(profile).join("Desktop").join("GlassShell.lnk"))
}

fn create_shortcut(lnk_path: &Path, target_exe: &Path, work_dir: &Path, desc: &str) -> Result<(), String> {
    if let Some(parent) = lnk_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("ShellLink: {e}"))?;
        let t = wide(&target_exe.to_string_lossy());
        let w = wide(&work_dir.to_string_lossy());
        let d = wide(desc);
        link.SetPath(PCWSTR(t.as_ptr())).map_err(|e| e.to_string())?;
        link.SetWorkingDirectory(PCWSTR(w.as_ptr())).map_err(|e| e.to_string())?;
        link.SetDescription(PCWSTR(d.as_ptr())).map_err(|e| e.to_string())?;
        link.SetIconLocation(PCWSTR(t.as_ptr()), 0).map_err(|e| e.to_string())?;
        let pf: IPersistFile = link.cast().map_err(|e| e.to_string())?;
        let out = wide(&lnk_path.to_string_lossy());
        pf.Save(PCWSTR(out.as_ptr()), true).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn reg_set_str(key: windows::Win32::System::Registry::HKEY, name: PCWSTR, val: &str) {
    let w = wide(val);
    unsafe {
        let bytes = std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2);
        let _ = RegSetValueExW(key, name, 0, REG_SZ, Some(bytes));
    }
}

fn write_uninstall_entry(dir: &Path, exe: &Path) {
    unsafe {
        let mut key = Default::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            UNINSTALL_KEY,
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .is_ok()
        {
            reg_set_str(key, w!("DisplayName"), "GlassShell");
            reg_set_str(key, w!("DisplayVersion"), crate::update::CURRENT);
            reg_set_str(key, w!("Publisher"), "GlassShell");
            reg_set_str(key, w!("InstallLocation"), &dir.to_string_lossy());
            reg_set_str(key, w!("DisplayIcon"), &exe.to_string_lossy());
            reg_set_str(
                key,
                w!("UninstallString"),
                &format!("\"{}\" --uninstall", exe.to_string_lossy()),
            );
            let one = 1u32.to_le_bytes();
            let _ = RegSetValueExW(key, w!("NoModify"), 0, REG_DWORD, Some(&one));
            let _ = RegSetValueExW(key, w!("NoRepair"), 0, REG_DWORD, Some(&one));
            let _ = RegCloseKey(key);
        }
    }
}

fn set_login_for_exe(exe: &Path) {
    unsafe {
        let mut key = Default::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .is_ok()
        {
            reg_set_str(key, w!("GlassShell"), &format!("\"{}\" --minimized", exe.to_string_lossy()));
            let _ = RegCloseKey(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_appends_glassshell_unless_already_named() {
        assert_eq!(normalize_install_dir(Path::new(r"D:\Apps")), PathBuf::from(r"D:\Apps\GlassShell"));
        assert_eq!(normalize_install_dir(Path::new(r"D:\GlassShell")), PathBuf::from(r"D:\GlassShell"));
        assert_eq!(normalize_install_dir(Path::new(r"C:\")), PathBuf::from(r"C:\GlassShell"));
    }
}
