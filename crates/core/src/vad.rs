//! Voice activity detection with hysteresis, an attack delay and a hold time.

use std::time::{Duration, Instant};

pub const MIN_THRESHOLD: f64 = 0.0025;
pub const MAX_THRESHOLD: f64 = 0.2;

/// A threshold at the top of the range means "never trigger".
pub fn is_disabled(threshold: f64) -> bool {
    threshold >= MAX_THRESHOLD
}

pub fn start_threshold(threshold: f64) -> f64 {
    if is_disabled(threshold) {
        f64::INFINITY
    } else {
        threshold * 2.0
    }
}

pub fn release_threshold(threshold: f64) -> f64 {
    if is_disabled(threshold) {
        f64::INFINITY
    } else {
        threshold * 0.75
    }
}

#[derive(Debug, Default, Clone)]
pub struct VadState {
    voice_active: bool,
    above_since: Option<Instant>,
    last_above: Option<Instant>,
}

impl VadState {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn active(&self) -> bool {
        self.voice_active
    }

    pub fn step(
        &mut self,
        energy: f64,
        threshold: f64,
        attack: Duration,
        hold: Duration,
        now: Instant,
    ) -> bool {
        if is_disabled(threshold) {
            self.reset();
            return false;
        }
        let limit = if self.voice_active {
            release_threshold(threshold)
        } else {
            start_threshold(threshold)
        };
        if energy > limit {
            self.last_above = Some(now);
            if !self.voice_active {
                if attack.is_zero() {
                    self.voice_active = true;
                    self.above_since = None;
                } else {
                    let since = *self.above_since.get_or_insert(now);
                    if now.saturating_duration_since(since) >= attack {
                        self.voice_active = true;
                        self.above_since = None;
                    }
                }
            }
        } else {
            self.above_since = None;
            if self.voice_active {
                let expired = hold.is_zero()
                    || self
                        .last_above
                        .map(|t| now.saturating_duration_since(t) >= hold)
                        .unwrap_or(true);
                if expired {
                    self.voice_active = false;
                    self.last_above = None;
                }
            }
        }
        self.voice_active
    }
}

/// Source of capture readings; implemented by the audio backend.
pub trait EnergySource {
    fn frames(&self) -> u64;
    fn energy(&self) -> f64;
}

/// How long the last reading stays valid when no new buffer arrived. Large
/// graph quantums deliver buffers less often than the control tick, and that
/// gap must not look like silence.
pub const ENERGY_STALE_AFTER: Duration = Duration::from_millis(250);

#[derive(Debug, Default)]
pub struct EnergyTracker {
    last_frames: u64,
    last_energy: f64,
    last_update: Option<Instant>,
}

impl EnergyTracker {
    pub fn sample(&mut self, source: &dyn EnergySource, now: Instant) -> f64 {
        let frames = source.frames();
        if frames != self.last_frames {
            self.last_frames = frames;
            self.last_energy = source.energy();
            self.last_update = Some(now);
        } else {
            match self.last_update {
                Some(t) if now.saturating_duration_since(t) <= ENERGY_STALE_AFTER => {}
                _ => return 0.0,
            }
        }
        self.last_energy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    const ATTACK: Duration = Duration::from_millis(40);
    const HOLD: Duration = Duration::from_millis(100);

    #[test]
    fn needs_sustained_energy_to_start() {
        let mut vad = VadState::default();
        let t0 = Instant::now();
        assert!(!vad.step(0.5, 0.01, ATTACK, HOLD, t0));
        assert!(!vad.step(0.5, 0.01, ATTACK, HOLD, t0 + Duration::from_millis(20)));
        assert!(vad.step(0.5, 0.01, ATTACK, HOLD, t0 + Duration::from_millis(45)));
    }

    #[test]
    fn hysteresis_and_hold() {
        let mut vad = VadState::default();
        let t0 = Instant::now();
        vad.step(0.5, 0.01, Duration::ZERO, HOLD, t0);
        assert!(vad.active());
        // Above the release threshold (0.0075) but below the start threshold (0.02).
        assert!(vad.step(0.01, 0.01, Duration::ZERO, HOLD, t0 + Duration::from_millis(500)));
        // Silence: held until the hold time passes.
        assert!(vad.step(0.0, 0.01, Duration::ZERO, HOLD, t0 + Duration::from_millis(550)));
        assert!(!vad.step(0.0, 0.01, Duration::ZERO, HOLD, t0 + Duration::from_millis(700)));
    }

    #[test]
    fn max_threshold_disables_detection() {
        let mut vad = VadState::default();
        assert!(!vad.step(10.0, 0.2, Duration::ZERO, Duration::ZERO, Instant::now()));
    }

    struct Fake {
        frames: Cell<u64>,
        energy: Cell<f64>,
    }
    impl EnergySource for Fake {
        fn frames(&self) -> u64 {
            self.frames.get()
        }
        fn energy(&self) -> f64 {
            self.energy.get()
        }
    }

    #[test]
    fn stale_energy_is_held_then_expires() {
        let fake = Fake { frames: Cell::new(1), energy: Cell::new(0.3) };
        let mut tracker = EnergyTracker::default();
        let t0 = Instant::now();
        assert_eq!(tracker.sample(&fake, t0), 0.3);
        // No new buffer between ticks (large quantum): reading is kept.
        assert_eq!(tracker.sample(&fake, t0 + Duration::from_millis(75)), 0.3);
        // A dead capture eventually reads as silence.
        assert_eq!(tracker.sample(&fake, t0 + Duration::from_millis(400)), 0.0);
        fake.frames.set(2);
        assert_eq!(tracker.sample(&fake, t0 + Duration::from_millis(410)), 0.3);
    }

    #[test]
    fn sparse_buffers_still_complete_the_attack() {
        // 85 ms buffers (quantum 4096 @ 48 kHz) with a 25 ms tick.
        let fake = Fake { frames: Cell::new(0), energy: Cell::new(0.5) };
        let mut tracker = EnergyTracker::default();
        let mut vad = VadState::default();
        let t0 = Instant::now();
        let mut triggered = false;
        for tick in 0..20u64 {
            let now = t0 + Duration::from_millis(tick * 25);
            if tick % 3 == 0 {
                fake.frames.set(tick + 1);
            }
            let e = tracker.sample(&fake, now);
            triggered |= vad.step(e, 0.01, ATTACK, HOLD, now);
        }
        assert!(triggered);
    }
}
