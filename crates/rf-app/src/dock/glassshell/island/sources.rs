//! Live system data sources for GlassShell's top-center Dynamic Island (Phase 1B3 + 1B4).
//!
//! Reuses upstream `rf-win` subscriptions directly without modifying any upstream source file:
//! - SMTC Media (`rf_win::sysstatus::media::subscribe`) + Core Audio peak meter (`meter.rs`)
//! - Weather (`rf_win::weather::WeatherFeed`, Open-Meteo)
//! - Volume (`rf_win::sysstatus::audio::subscribe`)
//! - Battery / Charging (`rf_win::sysstatus::power::subscribe`)
//! - Bluetooth connect (`rf_win::sysstatus::bluetooth::subscribe`)
//! - Notification preview (`rf_win::toasts::listener::watch`)
//!
//! Dropping [`Sources`] stops every background subscription immediately.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui_kit::*;
use gs_island::{
    BatteryState, BluetoothState, MediaState, NotificationState, VolumeState, WeatherState,
};
use rf_win::sysstatus::bluetooth::Device;
use rf_win::sysstatus::media::{self, Artwork, MediaSession, Transport};
use rf_win::sysstatus::power::BatterySnapshot;
use rf_win::sysstatus::{Subscription, audio, bluetooth, power};
use rf_win::toasts::{self, Toast};
use rf_win::weather::{self, Condition, WeatherFeed};

use super::IslandEvent;
use super::meter::PeakMeter;

/// Low-battery thresholds announced once as the battery discharges.
const LOW_BATTERY_AT: [u8; 2] = [20, 10];

/// Latest decoded album artwork shared with `TopIslandView`.
static ARTWORK: Mutex<Option<Arc<Artwork>>> = Mutex::new(None);

pub fn current_artwork() -> Option<Arc<Artwork>> {
    ARTWORK.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn store_artwork(art: Option<Arc<Artwork>>) {
    *ARTWORK.lock().unwrap_or_else(|e| e.into_inner()) = art;
}

/// Active subscriptions owned by `TopIsland`; dropping stops all background work.
pub struct Sources {
    _audio: Subscription,
    _power: Subscription,
    _bluetooth: Subscription,
    media: media::Media,
    _toasts: toasts::listener::Watch,
    meter: Arc<Mutex<PeakMeter>>,
    _weather: Task<()>,
    _pump: Task<()>,
}

impl Sources {
    pub fn transport(&self, t: Transport) {
        self.media.transport(t);
    }
}

impl Drop for Sources {
    fn drop(&mut self) {
        if let Ok(mut m) = self.meter.lock() {
            m.set_active(false);
        }
        store_artwork(None);
    }
}

/// Starts all Island data sources and forwards mapped [`IslandEvent`]s to `super::apply`.
pub fn start(cx: &mut App) -> Sources {
    let (tx, mut rx) = unbounded::<IslandEvent>();

    // 1. Core Audio peak meter (activated ONLY while SMTC reports `playing == true`).
    let meter_tx = tx.clone();
    let meter = Arc::new(Mutex::new(PeakMeter::new(move |lvl| {
        let _ = meter_tx.unbounded_send(IslandEvent::AudioLevel(lvl));
    })));

    // 2. SMTC Media session (Chrome, Spotify, Media Player, etc.).
    let media_tx = tx.clone();
    let media_meter = meter.clone();
    let media_sub = media::subscribe(move |snap| {
        let mapped = snap.session.as_ref().and_then(map_media_session);
        let is_playing = mapped.as_ref().is_some_and(|m| m.playing);
        store_artwork(snap.session.as_ref().and_then(|s| s.artwork.clone()));
        if let Ok(mut m) = media_meter.lock() {
            m.set_active(is_playing);
        }
        let _ = media_tx.unbounded_send(IslandEvent::Media(mapped));
    });

    // 3. Output Volume changes (skip the initial baseline snapshot).
    let vol_tx = tx.clone();
    let last_vol = Mutex::new(None::<(u8, bool)>);
    let audio_sub = audio::subscribe(move |snap| {
        if !snap.available {
            return;
        }
        let cur = (audio::percent(snap.volume), snap.muted);
        let mut prev = last_vol.lock().unwrap_or_else(|e| e.into_inner());
        let changed = prev.is_some_and(|p| p != cur);
        *prev = Some(cur);
        if changed {
            let _ = vol_tx.unbounded_send(IslandEvent::Volume(VolumeState {
                level: snap.volume,
                muted: snap.muted,
            }));
        }
    });

    // 4. Battery / Charger state changes.
    let pwr_tx = tx.clone();
    let last_pwr = Mutex::new(None::<BatterySnapshot>);
    let power_sub = power::subscribe(move |now| {
        let mut prev = last_pwr.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(alert) = map_power_alert(*prev, now) {
            let _ = pwr_tx.unbounded_send(IslandEvent::Battery(alert));
        }
        *prev = Some(now);
    });

    // 5. Bluetooth device connection alerts.
    let bt_tx = tx.clone();
    let last_bt = Mutex::new(None::<Vec<Device>>);
    let bt_sub = bluetooth::subscribe(move |snap| {
        let mut prev = last_bt.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(before) = prev.as_ref() {
            for dev in newly_connected_bt(before, &snap.devices) {
                let _ = bt_tx.unbounded_send(IslandEvent::Bluetooth(BluetoothState {
                    device_name: dev.name,
                    battery: dev.battery,
                    connected: true,
                }));
            }
        }
        *prev = Some(snap.devices.clone());
    });

    // 6. Windows Notification preview (only newly arrived toasts after startup).
    let toast_tx = tx.clone();
    let seen_toasts = Mutex::new(None::<HashSet<u32>>);
    let toasts_watch = toasts::listener::watch(Duration::from_secs(4), move |snap| {
        let mut seen = seen_toasts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(note) = pick_new_toast(&mut seen, &snap.toasts) {
            let _ = toast_tx.unbounded_send(IslandEvent::Notification(note));
        }
    });

    // 7. Weather via upstream's Open-Meteo `WeatherFeed` (runs on background executor).
    let city = cx
        .try_global::<crate::settings::Settings>()
        .map(|s| s.dock_weather_city.clone())
        .unwrap_or_default();
    let weather_tx = tx.clone();
    let weather_task = spawn_weather_loop(city, weather_tx, cx);

    // Pump all source events onto the GPUI UI thread.
    let pump = cx.spawn(async move |cx| {
        while let Some(ev) = rx.next().await {
            cx.update(|cx| super::apply(ev, cx));
        }
    });

    Sources {
        _audio: audio_sub,
        _power: power_sub,
        _bluetooth: bt_sub,
        media: media_sub,
        _toasts: toasts_watch,
        meter,
        _weather: weather_task,
        _pump: pump,
    }
}

fn spawn_weather_loop(
    city: String,
    tx: UnboundedSender<IslandEvent>,
    cx: &mut App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let trimmed = city.trim().to_string();
        if trimmed.is_empty() {
            return;
        }
        let feed = Arc::new(Mutex::new(WeatherFeed::new(&trimmed)));
        loop {
            let feed_bg = feed.clone();
            let city_label = trimmed.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut f = feed_bg.lock().unwrap_or_else(|e| e.into_inner());
                    f.refresh().ok().flatten().map(|obs| WeatherState {
                        temp_c: obs.temp_c,
                        condition: condition_label(obs.code).to_string(),
                        glyph: obs.glyph(),
                        city: city_label,
                    })
                })
                .await;
            if let Some(w) = result {
                let _ = tx.unbounded_send(IslandEvent::Weather(Some(w)));
            }
            cx.background_executor().timer(weather::REFRESH_EVERY).await;
        }
    })
}

/// Pure mapper: `rf_win::MediaSession` -> `gs_island::MediaState`.
pub fn map_media_session(s: &MediaSession) -> Option<MediaState> {
    if s.title.trim().is_empty() {
        return None;
    }
    Some(MediaState {
        title: s.title.clone(),
        artist: s.artist.clone(),
        app: s.app.clone(),
        playing: s.playing,
        has_artwork: s.artwork.is_some(),
        can_prev: s.can_previous,
        can_next: s.can_next,
        audio_level: 0.0,
    })
}

/// Pure mapper: battery charger toggle or low-battery threshold crossing.
pub fn map_power_alert(
    before: Option<BatterySnapshot>,
    now: BatterySnapshot,
) -> Option<BatteryState> {
    let b = before?;
    if !b.present || !now.present {
        return None;
    }
    let pct = now.percent.unwrap_or(0);
    if b.on_ac != now.on_ac {
        return Some(BatteryState {
            percent: pct,
            plugged: now.on_ac,
            low: false,
        });
    }
    let (Some(was), Some(is)) = (b.percent, now.percent) else {
        return None;
    };
    if !now.on_ac && LOW_BATTERY_AT.iter().any(|&at| was > at && is <= at) {
        return Some(BatteryState {
            percent: is,
            plugged: false,
            low: true,
        });
    }
    None
}

/// Pure mapper: Bluetooth devices newly connected since `before`.
pub fn newly_connected_bt(before: &[Device], now: &[Device]) -> Vec<Device> {
    let same = |a: &Device, b: &Device| match (&a.address, &b.address) {
        (Some(x), Some(y)) => x == y,
        _ => a.name == b.name,
    };
    now.iter()
        .filter(|d| d.connected && !before.iter().any(|b| b.connected && same(b, d)))
        .cloned()
        .collect()
}

/// Pure mapper: tracks seen toast IDs, skips the initial backlog on startup,
/// and returns the newest unseen toast when new notifications arrive.
pub fn pick_new_toast(
    seen: &mut Option<HashSet<u32>>,
    toasts: &[Toast],
) -> Option<NotificationState> {
    let current_ids: HashSet<u32> = toasts.iter().map(|t| t.id).collect();
    let Some(known) = seen.as_mut() else {
        // First snapshot: record existing notifications without alerting.
        *seen = Some(current_ids);
        return None;
    };
    let newest = toasts
        .iter()
        .filter(|t| !known.contains(&t.id))
        .max_by_key(|t| t.created)
        .map(|t| NotificationState {
            app_name: if t.app.is_empty() {
                "Notification".to_string()
            } else {
                t.app.clone()
            },
            title: if t.title.is_empty() {
                t.app.clone()
            } else {
                t.title.clone()
            },
            body: t.body.clone(),
        });
    *known = current_ids;
    newest
}

/// Pure mapper: WMO weather code -> short English label for the Island pill.
pub fn condition_label(code: u8) -> &'static str {
    match weather::condition(code) {
        Condition::Clear => "Clear",
        Condition::MainlyClear => "Mostly Clear",
        Condition::PartlyCloudy => "Partly Cloudy",
        Condition::Overcast => "Cloudy",
        Condition::Fog => "Fog",
        Condition::Drizzle => "Drizzle",
        Condition::Rain | Condition::RainShowers => "Rain",
        Condition::FreezingRain => "Freezing Rain",
        Condition::Snow | Condition::SnowGrains | Condition::SnowShowers => "Snow",
        Condition::Thunderstorm | Condition::ThunderstormHail => "Storm",
        Condition::Unknown => "Weather",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        condition_label, map_media_session, map_power_alert, newly_connected_bt, pick_new_toast,
    };
    use rf_win::sysstatus::bluetooth::Device;
    use rf_win::sysstatus::media::MediaSession;
    use rf_win::sysstatus::power::BatterySnapshot;
    use rf_win::toasts::Toast;
    use std::collections::HashSet;

    #[test]
    fn power_alert_detects_plug_unplug_and_low_threshold() {
        let on_bat = BatterySnapshot {
            present: true,
            on_ac: false,
            percent: Some(25),
            charging: false,
            saver: false,
            minutes_left: None,
        };
        // First snapshot -> no alert.
        assert_eq!(map_power_alert(None, on_bat), None);

        // Plugged in -> alert.
        let plugged = BatterySnapshot { on_ac: true, charging: true, ..on_bat };
        let alert = map_power_alert(Some(on_bat), plugged).unwrap();
        assert!(alert.plugged && !alert.low);

        // Crosses 20% discharging -> low alert.
        let low = BatterySnapshot { percent: Some(20), ..on_bat };
        let alert = map_power_alert(Some(on_bat), low).unwrap();
        assert!(!alert.plugged && alert.low && alert.percent == 20);
    }

    #[test]
    fn bluetooth_detects_only_newly_connected_devices() {
        let dev = |name: &str, connected: bool| Device {
            name: name.into(),
            connected,
            address: Some(name.into()),
            battery: Some(80),
            audio: true,
            music: false,
            voice: false,
        };
        let before = vec![dev("Mouse", true), dev("Buds", false)];
        let now = vec![dev("Mouse", true), dev("Buds", true)];
        let added = newly_connected_bt(&before, &now);
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].name, "Buds");
    }

    #[test]
    fn toast_picker_ignores_initial_backlog_and_emits_new_toast() {
        let mk = |id: u32, title: &str, created: i64| Toast {
            id,
            app_id: String::new(),
            app: "Mail".into(),
            title: title.into(),
            body: "Hello".into(),
            created,
        };
        let mut seen: Option<HashSet<u32>> = None;
        let first = vec![mk(1, "Old", 100)];
        assert_eq!(pick_new_toast(&mut seen, &first), None);

        let second = vec![mk(1, "Old", 100), mk(2, "New mail", 200)];
        let note = pick_new_toast(&mut seen, &second).unwrap();
        assert_eq!(note.title, "New mail");
        assert_eq!(note.app_name, "Mail");

        // Same list again -> no duplicate alert.
        assert_eq!(pick_new_toast(&mut seen, &second), None);
    }

    #[test]
    fn media_mapper_skips_empty_title_and_weather_labels_codes() {
        let empty = MediaSession {
            app: "Chrome".into(),
            title: "  ".into(),
            artist: String::new(),
            playing: true,
            can_previous: true,
            can_next: true,
            can_toggle: true,
            artwork: None,
        };
        assert!(map_media_session(&empty).is_none());
        assert_eq!(condition_label(0), "Clear");
        assert_eq!(condition_label(95), "Storm");
    }
}
