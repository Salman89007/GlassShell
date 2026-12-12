//! Window DWM snapshot model for Safe-First Restore Windows.
//!
//! Rust note for C/C++ devs:
//! - `SavedAttr` is a tagged union (`enum` with data): it is either a concrete
//!   `u32` read from `DwmGetWindowAttribute`, or `UseWindowsDefault` when the
//!   attribute could not be read. The compiler forces `match` to handle both.

use serde::{Deserialize, Serialize};

/// Saved value of a single DWM window attribute before GlassShell modified it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SavedAttr {
    /// Original raw `u32` value returned by `DwmGetWindowAttribute`.
    Value(u32),
    /// Attribute could not be read on snapshot; `restore_all` resets to Windows default.
    UseWindowsDefault,
}

/// Snapshot of one top-level window's identity and pre-GlassShell DWM attributes.
///
/// Storing `pid` + `window_class` alongside `hwnd` prevents `restore_all()` from
/// touching an unrelated window if Windows reuses the same `HWND` later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowSnapshot {
    pub hwnd: isize,
    pub pid: u32,
    pub window_class: String,
    pub backdrop: SavedAttr,
    pub corner: SavedAttr,
    pub border_color: SavedAttr,
    pub dark_mode: SavedAttr,
}

/// On-disk format for `snapshot.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotFile {
    pub version: u32,
    pub windows: Vec<WindowSnapshot>,
}

impl Default for SnapshotFile {
    fn default() -> Self {
        Self {
            version: 1,
            windows: Vec::new(),
        }
    }
}

impl SnapshotFile {
    /// Inserts `entry` only if no snapshot for `entry.hwnd` exists yet.
    ///
    /// Preserving the first entry ensures re-styling a window never overwrites
    /// its true pre-GlassShell Windows defaults.
    pub fn upsert(&mut self, entry: WindowSnapshot) {
        if !self.windows.iter().any(|w| w.hwnd == entry.hwnd) {
            self.windows.push(entry);
        }
    }

    /// Returns `true` only if `live_pid` and `live_class` match the saved snapshot.
    /// Protects against Windows reusing a closed window's `HWND`.
    pub fn matches_identity(entry: &WindowSnapshot, live_pid: u32, live_class: &str) -> bool {
        entry.pid == live_pid && entry.window_class == live_class
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(hwnd: isize, pid: u32, class: &str, backdrop: SavedAttr) -> WindowSnapshot {
        WindowSnapshot {
            hwnd,
            pid,
            window_class: class.to_string(),
            backdrop,
            corner: SavedAttr::Value(2),
            border_color: SavedAttr::UseWindowsDefault,
            dark_mode: SavedAttr::Value(0),
        }
    }

    #[test]
    fn test_snapshot_upsert_preserves_original_state() {
        let mut snap = SnapshotFile::default();
        let original = sample_entry(0x1001, 500, "Notepad", SavedAttr::Value(0));
        let restyled = sample_entry(0x1001, 500, "Notepad", SavedAttr::Value(3));

        snap.upsert(original.clone());
        snap.upsert(restyled);

        assert_eq!(snap.windows.len(), 1);
        assert_eq!(snap.windows[0], original);
    }

    #[test]
    fn test_snapshot_identity_check_rejects_reused_hwnd() {
        let entry = sample_entry(0x2002, 1234, "Notepad", SavedAttr::Value(0));

        assert!(SnapshotFile::matches_identity(&entry, 1234, "Notepad"));
        assert!(!SnapshotFile::matches_identity(&entry, 9999, "Notepad"));
        assert!(!SnapshotFile::matches_identity(&entry, 1234, "CabinetWClass"));
    }
}
