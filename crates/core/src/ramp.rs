//! Smooth volume fades, driven by the control tick (never sleeps).

use std::time::{Duration, Instant};

pub const MAX_PERCENT: f64 = 150.0;

pub fn smoothstep(value: f64) -> f64 {
    let t = value.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[derive(Debug, Clone)]
pub struct VolumeRamp {
    start: f64,
    target: f64,
    current: f64,
    duration: Duration,
    started: Instant,
    active: bool,
}

impl VolumeRamp {
    pub fn new(initial: f64) -> Self {
        Self {
            start: initial,
            target: initial,
            current: initial,
            duration: Duration::ZERO,
            started: Instant::now(),
            active: false,
        }
    }

    pub fn start(&mut self, from: f64, to: f64, duration_ms: u32, now: Instant) {
        self.start = from.clamp(0.0, MAX_PERCENT);
        self.target = to.clamp(0.0, MAX_PERCENT);
        self.current = self.start;
        self.duration = Duration::from_millis(duration_ms as u64);
        self.started = now;
        self.active = !self.duration.is_zero() && (self.target - self.start).abs() >= 0.01;
        if !self.active {
            self.current = self.target;
        }
    }

    pub fn active(&self) -> bool {
        self.active
    }
    pub fn target(&self) -> f64 {
        self.target
    }
    pub fn current(&self) -> f64 {
        self.current
    }
    pub fn cancel(&mut self) {
        self.active = false;
    }

    pub fn update(&mut self, now: Instant) -> f64 {
        if !self.active {
            return self.current;
        }
        let elapsed = now.saturating_duration_since(self.started);
        let progress = (elapsed.as_secs_f64() / self.duration.as_secs_f64()).clamp(0.0, 1.0);
        self.current = self.start + (self.target - self.start) * smoothstep(progress);
        if progress >= 1.0 {
            self.current = self.target;
            self.active = false;
        }
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_when_no_duration() {
        let mut r = VolumeRamp::new(100.0);
        r.start(100.0, 25.0, 0, Instant::now());
        assert!(!r.active());
        assert_eq!(r.current(), 25.0);
    }

    #[test]
    fn fades_and_finishes() {
        let mut r = VolumeRamp::new(100.0);
        let t0 = Instant::now();
        r.start(100.0, 0.0, 100, t0);
        assert!(r.active());
        let mid = r.update(t0 + Duration::from_millis(50));
        assert!((mid - 50.0).abs() < 1.0, "{mid}");
        assert_eq!(r.update(t0 + Duration::from_millis(150)), 0.0);
        assert!(!r.active());
    }

    #[test]
    fn re_ducking_mid_release_starts_from_current_level() {
        let mut r = VolumeRamp::new(25.0);
        let t0 = Instant::now();
        r.start(25.0, 100.0, 200, t0);
        let level = r.update(t0 + Duration::from_millis(100));
        r.start(level, 25.0, 100, t0 + Duration::from_millis(100));
        assert_eq!(r.current(), level);
        assert!(r.active());
    }
}
