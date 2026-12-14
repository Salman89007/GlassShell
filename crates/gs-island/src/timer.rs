//! Pure countdown timer for the Dynamic Island (Phase 1B5).
//!
//! Time (`now_ms`) is always passed in so countdown math, pause/resume,
//! and finished alerts are 100% deterministic in tests.

use crate::state::TimerState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CountdownTimer {
    duration_ms: u64,
    remaining_at_anchor_ms: u64,
    anchor_ms: u64,
    running: bool,
    finished: bool,
    label: String,
}

impl CountdownTimer {
    /// Starts a new countdown of `duration_ms` at `now_ms`.
    /// A zero duration starts already finished.
    pub fn start(duration_ms: u64, label: impl Into<String>, now_ms: u64) -> Self {
        let finished = duration_ms == 0;
        Self {
            duration_ms,
            remaining_at_anchor_ms: duration_ms,
            anchor_ms: now_ms,
            running: !finished,
            finished,
            label: label.into(),
        }
    }

    /// Remaining milliseconds at `now_ms` (saturates at 0).
    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        if self.finished {
            return 0;
        }
        if !self.running {
            return self.remaining_at_anchor_ms;
        }
        let elapsed = now_ms.saturating_sub(self.anchor_ms);
        self.remaining_at_anchor_ms.saturating_sub(elapsed)
    }

    /// Returns `true` if this tick transitioned the timer from running -> finished.
    pub fn tick(&mut self, now_ms: u64) -> bool {
        if self.finished || !self.running {
            return false;
        }
        if self.remaining_ms(now_ms) == 0 {
            self.remaining_at_anchor_ms = 0;
            self.running = false;
            self.finished = true;
            return true;
        }
        false
    }

    pub fn pause(&mut self, now_ms: u64) {
        if !self.running || self.finished {
            return;
        }
        self.remaining_at_anchor_ms = self.remaining_ms(now_ms);
        self.anchor_ms = now_ms;
        self.running = false;
        if self.remaining_at_anchor_ms == 0 {
            self.finished = true;
        }
    }

    pub fn resume(&mut self, now_ms: u64) {
        if self.running || self.finished || self.remaining_at_anchor_ms == 0 {
            return;
        }
        self.anchor_ms = now_ms;
        self.running = true;
    }

    /// Adds `delta_ms` to remaining time (e.g. "+1 min" button).
    pub fn add_ms(&mut self, delta_ms: u64, now_ms: u64) {
        let rem = self.remaining_ms(now_ms);
        let new_rem = rem.saturating_add(delta_ms);
        self.remaining_at_anchor_ms = new_rem;
        self.duration_ms = self.duration_ms.max(new_rem);
        self.anchor_ms = now_ms;
        if self.finished && new_rem > 0 {
            self.finished = false;
            self.running = true;
        }
    }

    pub fn is_running(&self) -> bool {
        self.running && !self.finished
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Next timestamp `now_ms` when the displayed whole second changes (or timer finishes),
    /// so the UI wakes only once per second while counting down.
    pub fn next_wake_ms(&self, now_ms: u64) -> Option<u64> {
        if !self.is_running() {
            return None;
        }
        let rem = self.remaining_ms(now_ms);
        if rem == 0 {
            return Some(now_ms);
        }
        // Wake right when the current displayed second ticks down.
        let step = match rem % 1000 {
            0 => 1000,
            r => r,
        };
        Some(now_ms.saturating_add(step))
    }

    pub fn snapshot(&self, now_ms: u64) -> TimerState {
        let rem = self.remaining_ms(now_ms);
        let finished = self.finished || rem == 0;
        TimerState {
            duration_ms: self.duration_ms,
            remaining_ms: rem,
            running: self.running && !finished,
            finished,
            label: self.label.clone(),
        }
    }
}

/// Formats milliseconds as `MM:SS` (or `H:MM:SS` when >= 1 hour).
/// Rounds up sub-second remainders so `00:01` stays visible for the full final second
/// and `00:00` appears only at exact zero.
pub fn format_mm_ss(remaining_ms: u64) -> String {
    let total_secs = remaining_ms.div_ceil(1000);
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_ticks_pauses_resumes_and_finishes() {
        let mut t = CountdownTimer::start(5_000, "Tea", 1_000);
        assert!(t.is_running());
        assert_eq!(t.remaining_ms(1_000), 5_000);
        assert_eq!(t.remaining_ms(3_500), 2_500);

        // Pause at t=3500 -> remaining stays 2500 even as clock advances.
        t.pause(3_500);
        assert!(!t.is_running());
        assert_eq!(t.remaining_ms(10_000), 2_500);
        assert_eq!(t.next_wake_ms(10_000), None);

        // Resume at t=10000 -> finishes at t=12500.
        t.resume(10_000);
        assert!(!t.tick(12_000));
        assert_eq!(t.remaining_ms(12_000), 500);
        assert!(t.tick(12_500), "must signal finished transition once");
        assert!(!t.tick(13_000), "must not signal twice");
        assert!(t.is_finished());
        assert_eq!(t.remaining_ms(13_000), 0);
    }

    #[test]
    fn format_mm_ss_handles_zero_seconds_minutes_and_hours() {
        assert_eq!(format_mm_ss(0), "00:00");
        assert_eq!(format_mm_ss(1), "00:01");
        assert_eq!(format_mm_ss(1_000), "00:01");
        assert_eq!(format_mm_ss(65_000), "01:05");
        assert_eq!(format_mm_ss(3_661_000), "1:01:01");
    }
}
