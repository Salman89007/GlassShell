//! Priority, expiry, and view selection for the Dynamic Island (`IslandModel`).
//!
//! Priority order:
//! 1. Expanded item (locked open until user collapses it; expiry pauses while expanded)
//! 2. Active transient alert (most recent wins: Volume, Bluetooth, Battery, Notification,
//!    or finished Timer alert)
//! 3. Ongoing Timer (running or paused)
//! 4. Ongoing Media (playing, or paused within `PAUSED_MEDIA_GRACE_MS` so user can hit Play)
//! 5. Ambient Weather (shown subtly in Idle pill when available)
//! 6. Plain Idle pill

use crate::state::{
    BatteryState, BluetoothState, IslandContent, IslandForm, IslandKind, MediaState,
    NotificationState, PillSize, VolumeState, WeatherState, pill_size,
};
use crate::timer::CountdownTimer;

/// Auto-hide durations for transient alerts (in milliseconds).
pub const VOLUME_TTL_MS: u64 = 1_800;
pub const BATTERY_TTL_MS: u64 = 3_500;
pub const BLUETOOTH_TTL_MS: u64 = 3_500;
pub const NOTIFICATION_TTL_MS: u64 = 4_500;
pub const TIMER_ALERT_TTL_MS: u64 = 6_000;
/// Keep recently paused media visible briefly so the user can resume it.
pub const PAUSED_MEDIA_GRACE_MS: u64 = 15_000;

#[derive(Clone, Debug, PartialEq)]
struct TransientAlert {
    content: IslandContent,
    expires_at_ms: u64,
    ttl_ms: u64,
}

/// Snapshot consumed by the GPUI view on each render.
#[derive(Clone, Debug, PartialEq)]
pub struct IslandView {
    pub form: IslandForm,
    pub content: IslandContent,
    pub size: PillSize,
}

#[derive(Clone, Debug, Default)]
pub struct IslandModel {
    transient: Option<TransientAlert>,
    timer: Option<CountdownTimer>,
    media: Option<MediaState>,
    media_paused_at_ms: Option<u64>,
    weather: Option<WeatherState>,
    expanded: bool,
    /// Which kind was open when the user clicked Expand, so it stays stable while open.
    expanded_kind: Option<IslandKind>,
}

impl IslandModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded
    }

    pub fn push_volume(&mut self, state: VolumeState, now_ms: u64) {
        self.push_transient(IslandContent::Volume(state), VOLUME_TTL_MS, now_ms);
    }

    pub fn push_battery(&mut self, state: BatteryState, now_ms: u64) {
        self.push_transient(IslandContent::Battery(state), BATTERY_TTL_MS, now_ms);
    }

    pub fn push_bluetooth(&mut self, state: BluetoothState, now_ms: u64) {
        self.push_transient(IslandContent::Bluetooth(state), BLUETOOTH_TTL_MS, now_ms);
    }

    pub fn push_notification(&mut self, state: NotificationState, now_ms: u64) {
        self.push_transient(
            IslandContent::Notification(state),
            NOTIFICATION_TTL_MS,
            now_ms,
        );
    }

    fn push_transient(&mut self, content: IslandContent, ttl_ms: u64, now_ms: u64) {
        self.transient = Some(TransientAlert {
            content,
            expires_at_ms: now_ms.saturating_add(ttl_ms),
            ttl_ms,
        });
    }

    /// Updates SMTC media session state.
    pub fn set_media(&mut self, media: Option<MediaState>, now_ms: u64) {
        match media {
            Some(m) => {
                if m.playing {
                    self.media_paused_at_ms = None;
                } else if self.media_paused_at_ms.is_none() {
                    self.media_paused_at_ms = Some(now_ms);
                }
                self.media = Some(m);
            }
            None => {
                self.media = None;
                self.media_paused_at_ms = None;
            }
        }
    }

    /// Updates real-time audio level (0.0..=1.0) on the active media state without
    /// changing pause timestamps.
    pub fn set_media_audio_level(&mut self, level: f32) {
        if let Some(m) = self.media.as_mut() {
            m.audio_level = level.clamp(0.0, 1.0);
        }
    }

    pub fn set_weather(&mut self, weather: Option<WeatherState>) {
        self.weather = weather;
    }

    pub fn start_timer(&mut self, duration_ms: u64, label: impl Into<String>, now_ms: u64) {
        let timer = CountdownTimer::start(duration_ms, label, now_ms);
        if timer.is_finished() {
            let snap = timer.snapshot(now_ms);
            self.push_transient(IslandContent::Timer(snap), TIMER_ALERT_TTL_MS, now_ms);
            self.timer = None;
        } else {
            self.timer = Some(timer);
        }
    }

    pub fn pause_timer(&mut self, now_ms: u64) {
        if let Some(t) = self.timer.as_mut() {
            t.pause(now_ms);
        }
    }

    pub fn resume_timer(&mut self, now_ms: u64) {
        if let Some(t) = self.timer.as_mut() {
            t.resume(now_ms);
        }
    }

    pub fn add_timer_ms(&mut self, delta_ms: u64, now_ms: u64) {
        if let Some(t) = self.timer.as_mut() {
            t.add_ms(delta_ms, now_ms);
        }
    }

    pub fn cancel_timer(&mut self) {
        self.timer = None;
        if self
            .transient
            .as_ref()
            .is_some_and(|a| a.content.kind() == IslandKind::Timer)
        {
            self.transient = None;
        }
    }

    /// Opens the expanded interactive card for whatever is currently shown.
    pub fn expand(&mut self, now_ms: u64) {
        if self.expanded {
            return;
        }
        let current = self.select_content(now_ms);
        self.expanded = true;
        self.expanded_kind = Some(current.kind());
    }

    /// Collapses the expanded card and restarts any active transient alert's TTL
    /// so it doesn't vanish the instant the user lets go.
    pub fn collapse(&mut self, now_ms: u64) {
        if !self.expanded {
            return;
        }
        self.expanded = false;
        self.expanded_kind = None;
        if let Some(alert) = self.transient.as_mut() {
            alert.expires_at_ms = now_ms.saturating_add(alert.ttl_ms);
        }
    }

    pub fn toggle_expand(&mut self, now_ms: u64) {
        if self.expanded {
            self.collapse(now_ms);
        } else {
            self.expand(now_ms);
        }
    }

    /// Advances expiry and timer finished transitions at `now_ms`.
    /// Returns the next timestamp `now_ms` when the model needs to wake up again
    /// (`None` when completely quiet — zero idle timers!).
    pub fn tick(&mut self, now_ms: u64) -> Option<u64> {
        // 1. Check timer completion first (even while expanded).
        if let Some(t) = self.timer.as_mut()
            && t.tick(now_ms)
        {
            let snap = t.snapshot(now_ms);
            self.timer = None;
            self.push_transient(IslandContent::Timer(snap), TIMER_ALERT_TTL_MS, now_ms);
        }

        // 2. Expire transient alert only while collapsed.
        if !self.expanded
            && let Some(alert) = self.transient.as_ref()
            && now_ms >= alert.expires_at_ms
        {
            self.transient = None;
        }

        // 3. Compute earliest upcoming deadline.
        let mut next: Option<u64> = None;
        let mut consider = |ts: u64| {
            next = Some(match next {
                Some(cur) => cur.min(ts),
                None => ts,
            });
        };

        if !self.expanded
            && let Some(alert) = self.transient.as_ref()
        {
            consider(alert.expires_at_ms);
        }
        if let Some(t) = self.timer.as_ref()
            && let Some(wake) = t.next_wake_ms(now_ms)
        {
            consider(wake);
        }
        if let Some(paused_at) = self.media_paused_at_ms {
            let expire = paused_at.saturating_add(PAUSED_MEDIA_GRACE_MS);
            if now_ms < expire {
                consider(expire);
            }
        }

        next
    }

    /// Computes what the view should render right now.
    pub fn view(&self, now_ms: u64) -> IslandView {
        let content = self.select_content(now_ms);
        let kind = content.kind();
        let form = if self.expanded {
            IslandForm::Expanded
        } else {
            match kind {
                IslandKind::Idle | IslandKind::Weather => IslandForm::Idle,
                _ => IslandForm::Compact,
            }
        };
        let size = pill_size(kind, form);
        IslandView {
            form,
            content,
            size,
        }
    }

    fn select_content(&self, now_ms: u64) -> IslandContent {
        // When expanded, keep showing the chosen kind if its data still exists.
        if self.expanded
            && let Some(kind) = self.expanded_kind
            && let Some(c) = self.content_for_kind(kind, now_ms)
        {
            return c;
        }

        // 1. Active transient alert (unless expired while collapsed).
        if let Some(alert) = self.transient.as_ref()
            && (self.expanded || now_ms < alert.expires_at_ms)
        {
            return alert.content.clone();
        }

        // 2. Ongoing countdown timer.
        if let Some(t) = self.timer.as_ref() {
            return IslandContent::Timer(t.snapshot(now_ms));
        }

        // 3. Active media (playing, or paused within grace period).
        if let Some(m) = self.active_media(now_ms) {
            return IslandContent::Media(m.clone());
        }

        // 4. Ambient weather in the idle pill.
        if let Some(w) = self.weather.as_ref() {
            return IslandContent::Weather(w.clone());
        }

        IslandContent::Idle
    }

    fn content_for_kind(&self, kind: IslandKind, now_ms: u64) -> Option<IslandContent> {
        match kind {
            IslandKind::Media => self.media.clone().map(IslandContent::Media),
            IslandKind::Timer => self
                .timer
                .as_ref()
                .map(|t| IslandContent::Timer(t.snapshot(now_ms)))
                .or_else(|| {
                    self.transient
                        .as_ref()
                        .filter(|a| a.content.kind() == IslandKind::Timer)
                        .map(|a| a.content.clone())
                }),
            IslandKind::Weather => self.weather.clone().map(IslandContent::Weather),
            IslandKind::Volume
            | IslandKind::Battery
            | IslandKind::Bluetooth
            | IslandKind::Notification => self
                .transient
                .as_ref()
                .filter(|a| a.content.kind() == kind)
                .map(|a| a.content.clone()),
            IslandKind::Idle => Some(IslandContent::Idle),
        }
    }

    fn active_media(&self, now_ms: u64) -> Option<&MediaState> {
        let m = self.media.as_ref()?;
        if m.playing {
            return Some(m);
        }
        let paused_at = self.media_paused_at_ms?;
        if now_ms.saturating_sub(paused_at) < PAUSED_MEDIA_GRACE_MS {
            Some(m)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_media(playing: bool) -> MediaState {
        MediaState {
            title: "Midnight City".into(),
            artist: "M83".into(),
            app: "Spotify".into(),
            playing,
            has_artwork: true,
            can_prev: true,
            can_next: true,
            audio_level: 0.4,
        }
    }

    fn sample_weather() -> WeatherState {
        WeatherState {
            temp_c: 22.0,
            condition: "Clear".into(),
            glyph: '☀',
            city: "Lahore".into(),
        }
    }

    #[test]
    fn idle_falls_back_to_weather_when_present_and_schedules_no_timers() {
        let mut m = IslandModel::new();
        assert_eq!(m.view(0).form, IslandForm::Idle);
        assert_eq!(m.view(0).content, IslandContent::Idle);
        assert_eq!(m.tick(0), None, "completely quiet -> zero timers");

        m.set_weather(Some(sample_weather()));
        let v = m.view(100);
        assert_eq!(v.form, IslandForm::Idle);
        assert_eq!(v.content.kind(), IslandKind::Weather);
        assert_eq!(m.tick(100), None, "ambient weather still needs zero timers");
    }

    #[test]
    fn transient_volume_overrides_media_then_expires_back_to_media() {
        let mut m = IslandModel::new();
        m.set_media(Some(sample_media(true)), 1_000);
        assert_eq!(m.view(1_000).content.kind(), IslandKind::Media);
        assert_eq!(m.view(1_000).form, IslandForm::Compact);

        m.push_volume(VolumeState { level: 0.65, muted: false }, 2_000);
        assert_eq!(m.view(2_500).content.kind(), IslandKind::Volume);
        assert_eq!(m.tick(2_500), Some(2_000 + VOLUME_TTL_MS));

        // After TTL passes, Volume expires cleanly back to playing Media.
        assert_eq!(m.tick(2_000 + VOLUME_TTL_MS), None);
        assert_eq!(m.view(2_000 + VOLUME_TTL_MS).content.kind(), IslandKind::Media);
    }

    #[test]
    fn expanded_pauses_expiry_and_collapse_restarts_ttl() {
        let mut m = IslandModel::new();
        m.push_notification(
            NotificationState {
                app_name: "Mail".into(),
                title: "Build green".into(),
                body: "All checks passed".into(),
            },
            1_000,
        );
        m.expand(1_500);
        assert_eq!(m.view(20_000).form, IslandForm::Expanded);
        assert_eq!(m.view(20_000).content.kind(), IslandKind::Notification);
        assert_eq!(m.tick(20_000), None, "no expiry while expanded");

        m.collapse(20_000);
        assert_eq!(m.view(20_500).form, IslandForm::Compact);
        assert_eq!(m.view(20_500).content.kind(), IslandKind::Notification);
        assert_eq!(m.tick(20_000 + NOTIFICATION_TTL_MS), None);
        assert_eq!(m.view(20_000 + NOTIFICATION_TTL_MS).content, IslandContent::Idle);
    }

    #[test]
    fn running_timer_outranks_media_and_fires_finished_alert() {
        let mut m = IslandModel::new();
        m.set_media(Some(sample_media(true)), 0);
        m.start_timer(3_000, "Focus", 1_000);

        assert_eq!(m.view(1_500).content.kind(), IslandKind::Timer);
        assert_eq!(m.tick(1_500), Some(2_000));

        // Timer finishes at 4_000 -> converts to finished transient alert for TIMER_ALERT_TTL_MS.
        let wake = m.tick(4_000);
        assert_eq!(wake, Some(4_000 + TIMER_ALERT_TTL_MS));
        match m.view(4_000).content {
            IslandContent::Timer(ts) => assert!(ts.finished && ts.remaining_ms == 0),
            other => panic!("expected finished Timer, got {other:?}"),
        }

        // After alert expires, falls back to playing Media.
        m.tick(4_000 + TIMER_ALERT_TTL_MS);
        assert_eq!(m.view(4_000 + TIMER_ALERT_TTL_MS).content.kind(), IslandKind::Media);
    }

    #[test]
    fn paused_media_drops_to_idle_after_grace_period() {
        let mut m = IslandModel::new();
        m.set_media(Some(sample_media(false)), 1_000);
        assert_eq!(m.view(5_000).content.kind(), IslandKind::Media);
        assert_eq!(m.tick(5_000), Some(1_000 + PAUSED_MEDIA_GRACE_MS));

        assert_eq!(m.tick(1_000 + PAUSED_MEDIA_GRACE_MS), None);
        assert_eq!(m.view(1_000 + PAUSED_MEDIA_GRACE_MS).content, IslandContent::Idle);
    }
}
