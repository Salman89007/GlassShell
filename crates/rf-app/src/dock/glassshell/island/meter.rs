//! Real Windows output audio peak meter for the Dynamic Island media waveform (Phase 1B3).
//!
//! Uses Core Audio `IAudioMeterInformation::GetPeakValue()` on the default render endpoint.
//! Lifecycle rule: the sampling thread is started ONLY while media is actively playing
//! and stopped immediately on pause/close -> 0% idle CPU when nothing is playing.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

/// Sample interval (~20 Hz): smooth waveform motion with negligible CPU overhead.
const SAMPLE_EVERY: Duration = Duration::from_millis(50);

/// Handle to the optional background audio peak meter thread.
pub struct PeakMeter {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    cb: Arc<dyn Fn(f32) + Send + Sync>,
}

impl PeakMeter {
    pub fn new(on_level: impl Fn(f32) + Send + Sync + 'static) -> Self {
        Self {
            stop: Arc::new(AtomicBool::new(true)),
            thread: None,
            cb: Arc::new(on_level),
        }
    }

    /// Starts or stops peak sampling. Calling with the same state is a no-op.
    pub fn set_active(&mut self, active: bool) {
        if active {
            if self.thread.is_some() {
                return;
            }
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            let cb = self.cb.clone();
            let handle = thread::Builder::new()
                .name("gs-audio-meter".into())
                .spawn(move || run_meter_loop(stop_bg, cb))
                .ok();
            self.stop = stop;
            self.thread = handle;
        } else {
            self.stop_now();
        }
    }

    fn stop_now(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            // Detach or short wait: thread sleeps at most 50 ms so joining is fast,
            // and never blocks the UI thread if called from Drop on shutdown.
            let _ = h.join();
        }
    }
}

impl Drop for PeakMeter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run_meter_loop(stop: Arc<AtomicBool>, cb: Arc<dyn Fn(f32) + Send + Sync>) {
    unsafe {
        let com_ok = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let meter = open_default_meter();
        let mut smoothed = 0.0f32;
        while !stop.load(Ordering::Relaxed) {
            let raw = meter
                .as_ref()
                .and_then(|m| m.GetPeakValue().ok())
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            // Fast attack, gentle decay so bars look responsive without jitter.
            smoothed = if raw > smoothed {
                smoothed * 0.35 + raw * 0.65
            } else {
                smoothed * 0.72 + raw * 0.28
            };
            cb(smoothed);
            thread::sleep(SAMPLE_EVERY);
        }
        drop(meter);
        if com_ok {
            CoUninitialize();
        }
    }
}

unsafe fn open_default_meter() -> Option<IAudioMeterInformation> {
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()? };
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()? };
    unsafe { device.Activate::<IAudioMeterInformation>(CLSCTX_ALL, None).ok() }
}

/// Pure function turning one scalar audio level (`0.0..=1.0`) and a frame counter
/// into 5 normalized bar heights (`0.18..=1.0`) for the Island waveform.
pub fn waveform_bars(level: f32, playing: bool, phase: u32) -> [f32; 5] {
    if !playing {
        return [0.20; 5];
    }
    let amp = level.clamp(0.0, 1.0);
    // Boost quiet tracks slightly with a square-root curve so soft music still moves.
    let shaped = amp.sqrt();
    let weights = [0.55f32, 0.85, 1.0, 0.78, 0.50];
    let mut out = [0.20f32; 5];
    for (i, w) in weights.iter().enumerate() {
        let angle = (phase as f32 * 0.45) + (i as f32 * 1.15);
        let ripple = 0.72 + 0.28 * angle.sin();
        out[i] = (0.18 + 0.82 * shaped * w * ripple).clamp(0.18, 1.0);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_waveform_is_flat_and_playing_scales_with_level() {
        assert_eq!(waveform_bars(0.9, false, 10), [0.20; 5]);

        let quiet = waveform_bars(0.02, true, 3);
        let loud = waveform_bars(0.85, true, 3);
        for i in 0..5 {
            assert!(loud[i] > quiet[i], "bar {i}: loud={} quiet={}", loud[i], quiet[i]);
            assert!((0.18..=1.0).contains(&loud[i]));
        }
    }
}
