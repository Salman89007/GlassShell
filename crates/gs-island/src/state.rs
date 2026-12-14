//! Island states, forms, payloads, and logical-pixel pill geometry.

/// Display form of the top-center pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IslandForm {
    /// Quiet small pill at top-center (minimal footprint, e.g. clock/weather dot).
    Idle,
    /// Medium active pill (shows active alert, playing track, or running timer).
    Compact,
    /// Full interactive card (media controls, timer setup, notification details).
    Expanded,
}

/// Discriminant for every content kind the Island supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IslandKind {
    Idle,
    Media,
    Weather,
    Timer,
    Battery,
    Volume,
    Bluetooth,
    Notification,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaState {
    pub title: String,
    pub artist: String,
    pub app: String,
    pub playing: bool,
    pub has_artwork: bool,
    pub can_prev: bool,
    pub can_next: bool,
    /// Normalized 0.0..=1.0 real output audio peak for waveform bars.
    pub audio_level: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WeatherState {
    pub temp_c: f32,
    pub condition: String,
    pub glyph: char,
    pub city: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimerState {
    pub duration_ms: u64,
    pub remaining_ms: u64,
    pub running: bool,
    pub finished: bool,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryState {
    pub percent: u8,
    pub plugged: bool,
    pub low: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeState {
    /// 0.0..=1.0 output volume level.
    pub level: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothState {
    pub device_name: String,
    pub battery: Option<u8>,
    pub connected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationState {
    pub app_name: String,
    pub title: String,
    pub body: String,
}

/// Active payload displayed inside the Island pill.
#[derive(Clone, Debug, PartialEq)]
pub enum IslandContent {
    Idle,
    Media(MediaState),
    Weather(WeatherState),
    Timer(TimerState),
    Battery(BatteryState),
    Volume(VolumeState),
    Bluetooth(BluetoothState),
    Notification(NotificationState),
}

impl IslandContent {
    pub fn kind(&self) -> IslandKind {
        match self {
            IslandContent::Idle => IslandKind::Idle,
            IslandContent::Media(_) => IslandKind::Media,
            IslandContent::Weather(_) => IslandKind::Weather,
            IslandContent::Timer(_) => IslandKind::Timer,
            IslandContent::Battery(_) => IslandKind::Battery,
            IslandContent::Volume(_) => IslandKind::Volume,
            IslandContent::Bluetooth(_) => IslandKind::Bluetooth,
            IslandContent::Notification(_) => IslandKind::Notification,
        }
    }
}

/// Target dimensions of the pill in logical pixels (scaled by monitor DPI in the view).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PillSize {
    pub width: f32,
    pub height: f32,
    pub radius: f32,
}

/// Logical dimensions for each `(kind, form)` combination.
/// Radius is `height / 2.0` for pill forms (fully rounded ends) and `22.0` for expanded cards.
pub const fn pill_size(kind: IslandKind, form: IslandForm) -> PillSize {
    match form {
        IslandForm::Idle => match kind {
            IslandKind::Weather => PillSize {
                width: 148.0,
                height: 32.0,
                radius: 16.0,
            },
            _ => PillSize {
                width: 120.0,
                height: 32.0,
                radius: 16.0,
            },
        },
        IslandForm::Compact => match kind {
            IslandKind::Media => PillSize {
                width: 280.0,
                height: 38.0,
                radius: 19.0,
            },
            IslandKind::Notification => PillSize {
                width: 310.0,
                height: 40.0,
                radius: 20.0,
            },
            IslandKind::Bluetooth => PillSize {
                width: 264.0,
                height: 38.0,
                radius: 19.0,
            },
            IslandKind::Timer => PillSize {
                width: 210.0,
                height: 38.0,
                radius: 19.0,
            },
            IslandKind::Volume | IslandKind::Battery => PillSize {
                width: 224.0,
                height: 36.0,
                radius: 18.0,
            },
            IslandKind::Weather => PillSize {
                width: 220.0,
                height: 36.0,
                radius: 18.0,
            },
            IslandKind::Idle => PillSize {
                width: 120.0,
                height: 32.0,
                radius: 16.0,
            },
        },
        IslandForm::Expanded => match kind {
            IslandKind::Media => PillSize {
                width: 360.0,
                height: 148.0,
                radius: 24.0,
            },
            IslandKind::Notification => PillSize {
                width: 360.0,
                height: 132.0,
                radius: 22.0,
            },
            IslandKind::Timer => PillSize {
                width: 340.0,
                height: 136.0,
                radius: 22.0,
            },
            IslandKind::Weather => PillSize {
                width: 320.0,
                height: 124.0,
                radius: 22.0,
            },
            IslandKind::Bluetooth | IslandKind::Battery | IslandKind::Volume => PillSize {
                width: 320.0,
                height: 112.0,
                radius: 22.0,
            },
            // Clicking the idle pill opens a quick Timer / Weather / status card.
            IslandKind::Idle => PillSize {
                width: 340.0,
                height: 136.0,
                radius: 22.0,
            },
        },
    }
}

/// Fixed bounding box (logical px) for the host window so the OS window never
/// needs to resize mid-spring (only the glass shape and click region morph inside it).
pub const fn max_frame_size() -> (f32, f32) {
    // Largest expanded size (360 x 148) plus shadow/overshoot padding.
    (384.0, 172.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pill_size_fits_inside_max_frame() {
        let (max_w, max_h) = max_frame_size();
        let kinds = [
            IslandKind::Idle,
            IslandKind::Media,
            IslandKind::Weather,
            IslandKind::Timer,
            IslandKind::Battery,
            IslandKind::Volume,
            IslandKind::Bluetooth,
            IslandKind::Notification,
        ];
        let forms = [IslandForm::Idle, IslandForm::Compact, IslandForm::Expanded];
        for k in kinds {
            for f in forms {
                let s = pill_size(k, f);
                assert!(s.width > 0.0 && s.width <= max_w, "{k:?}/{f:?}: w={}", s.width);
                assert!(s.height > 0.0 && s.height <= max_h, "{k:?}/{f:?}: h={}", s.height);
                assert!(s.radius > 0.0 && s.radius <= s.height / 2.0 + 0.01);
            }
        }
    }
}
