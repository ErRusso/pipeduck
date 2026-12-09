//! Live state shared between the engine thread and the UI/tray: the run state,
//! current levels, and a bounded history of what happened.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Idle,
    Starting,
    Waiting,
    Neutral,
    Ducked,
    Recovering,
    Degraded,
    Error,
    Stopping,
}

impl RunState {
    /// Ducking is on (even if currently waiting for a source).
    pub fn visible(self) -> bool {
        matches!(self, RunState::Waiting | RunState::Neutral | RunState::Ducked)
    }
    pub fn attention(self) -> bool {
        matches!(self, RunState::Recovering | RunState::Degraded | RunState::Error)
    }
    pub fn can_toggle(self, quitting: bool) -> bool {
        !quitting && !matches!(self, RunState::Starting | RunState::Stopping)
    }
    /// Routing identity (trigger, sources, profile) is read-only while a route
    /// session is active. While merely waiting for the source, editing stays
    /// open: that is exactly when the selection needs correcting.
    pub fn editing_locked(self, worker_active: bool, quitting: bool) -> bool {
        if quitting || matches!(self, RunState::Starting | RunState::Stopping) {
            return true;
        }
        worker_active && self != RunState::Waiting
    }
    pub fn label(self) -> &'static str {
        match self {
            RunState::Idle => "Off",
            RunState::Starting => "Starting",
            RunState::Waiting => "Waiting for source",
            RunState::Neutral => "Listening",
            RunState::Ducked => "Ducking",
            RunState::Recovering => "Recovering",
            RunState::Degraded => "Degraded",
            RunState::Error => "Needs attention",
            RunState::Stopping => "Stopping",
        }
    }
}

/// Events emitted by the engine thread.
#[derive(Debug, Clone, PartialEq)]
pub enum DuckEvent {
    Waiting(String),
    Started {
        label: String,
        call_threshold: f64,
        mic_threshold: f64,
        hold_ms: i32,
    },
    VoiceActive {
        level: f64,
        duck_percent: i32,
    },
    VoiceInactive {
        level: f64,
    },
    RoutingFailed(String),
    Recovering(String),
    Degraded(String),
    RestoreFailed(String),
    Message(String),
    /// Current capture levels (about 20 per second while a session runs).
    Levels {
        call: f64,
        mic: f64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryKind {
    Ducked,
    Released,
    Problem,
    Info,
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub at: SystemTime,
    pub kind: HistoryKind,
    pub text: String,
}

pub const HISTORY_CAPACITY: usize = 200;

#[derive(Debug, Clone)]
pub struct LiveSnapshot {
    pub state: RunState,
    pub message: String,
    pub call_level: f64,
    pub mic_level: f64,
    pub call_start_threshold: f64,
    pub mic_start_threshold: f64,
    pub source_label: Option<String>,
    pub mic_label: Option<String>,
    pub history: VecDeque<HistoryEntry>,
    pub duck_count: u64,
    pub ducked_total: Duration,
    ducked_since: Option<Instant>,
    /// An incomplete restore left streams on an abandoned sink.
    pub restore_failed: bool,
    pub revision: u64,
}

impl Default for LiveSnapshot {
    fn default() -> Self {
        Self {
            state: RunState::Idle,
            message: "Ready".into(),
            call_level: 0.0,
            mic_level: 0.0,
            call_start_threshold: 0.02,
            mic_start_threshold: 0.02,
            source_label: None,
            mic_label: None,
            history: VecDeque::new(),
            duck_count: 0,
            ducked_total: Duration::ZERO,
            ducked_since: None,
            restore_failed: false,
            revision: 0,
        }
    }
}

impl LiveSnapshot {
    pub fn ducked_now(&self) -> Duration {
        self.ducked_total + self.ducked_since.map(|t| t.elapsed()).unwrap_or_default()
    }

    fn push(&mut self, kind: HistoryKind, text: impl Into<String>) {
        if self.history.len() >= HISTORY_CAPACITY {
            self.history.pop_front();
        }
        self.history.push_back(HistoryEntry { at: SystemTime::now(), kind, text: text.into() });
    }

    fn end_duck(&mut self) {
        if let Some(t) = self.ducked_since.take() {
            self.ducked_total += t.elapsed();
        }
    }

    /// Returns true when something the UI shows (beyond levels) changed.
    pub fn apply(&mut self, event: &DuckEvent) -> bool {
        let before = (self.state, self.message.clone());
        match event {
            DuckEvent::Levels { call, mic } => {
                self.call_level = *call;
                self.mic_level = *mic;
                return false;
            }
            DuckEvent::Waiting(msg) => {
                self.end_duck();
                self.state = RunState::Waiting;
                self.message = if msg.is_empty() { "Waiting for configured voice source".into() } else { msg.clone() };
            }
            DuckEvent::Started { label, call_threshold, mic_threshold, hold_ms } => {
                self.state = RunState::Neutral;
                self.call_start_threshold = crate::vad::start_threshold(*call_threshold);
                self.mic_start_threshold = crate::vad::start_threshold(*mic_threshold);
                self.message = format!("Ready: {label}, hold {hold_ms} ms");
                self.push(HistoryKind::Info, format!("Listening: {label}"));
            }
            DuckEvent::VoiceActive { level, duck_percent } => {
                if self.state != RunState::Ducked {
                    self.duck_count += 1;
                    self.ducked_since = Some(Instant::now());
                    self.push(HistoryKind::Ducked, format!("Ducked to {duck_percent}% (level {level:.4})"));
                }
                self.state = RunState::Ducked;
                self.message = format!("Voice active, ducking to {duck_percent}%");
            }
            DuckEvent::VoiceInactive { level } => {
                self.end_duck();
                if self.state == RunState::Ducked {
                    self.push(HistoryKind::Released, format!("Volume restored (level {level:.4})"));
                }
                self.state = RunState::Neutral;
                self.message = "Voice inactive".into();
            }
            DuckEvent::RoutingFailed(msg) => {
                self.end_duck();
                self.state = RunState::Recovering;
                self.message = format!("Routing failed: {msg}; retrying");
                self.push(HistoryKind::Problem, self.message.clone());
            }
            DuckEvent::Recovering(msg) => {
                self.end_duck();
                self.state = RunState::Recovering;
                self.message = if msg.is_empty() { "Rebuilding the route".into() } else { msg.clone() };
                self.push(HistoryKind::Problem, self.message.clone());
            }
            DuckEvent::Degraded(msg) => {
                self.state = RunState::Degraded;
                self.message = if msg.is_empty() { "Ducking is degraded".into() } else { msg.clone() };
                self.push(HistoryKind::Problem, self.message.clone());
            }
            DuckEvent::RestoreFailed(msg) => {
                self.end_duck();
                self.restore_failed = true;
                self.state = RunState::Error;
                self.message = format!("Restore incomplete: {msg}");
                self.push(HistoryKind::Problem, self.message.clone());
            }
            DuckEvent::Message(msg) => {
                self.message = msg.clone();
                self.push(HistoryKind::Info, msg.clone());
            }
        }
        (self.state, self.message.clone()) != before
    }

    /// The worker finished. A partial cleanup must stay visible.
    pub fn worker_stopped(&mut self) {
        self.end_duck();
        self.call_level = 0.0;
        self.mic_level = 0.0;
        if self.state != RunState::Error {
            self.state = RunState::Idle;
            self.message = "Off".into();
        }
    }

    pub fn worker_failed(&mut self, message: &str) {
        self.end_duck();
        self.state = RunState::Error;
        self.message = message.to_string();
        self.push(HistoryKind::Problem, message.to_string());
    }
}

/// Cheaply cloneable handle to the shared snapshot.
#[derive(Clone, Default)]
pub struct Live(Arc<Mutex<LiveSnapshot>>);

impl Live {
    pub fn lock(&self) -> MutexGuard<'_, LiveSnapshot> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn snapshot(&self) -> LiveSnapshot {
        self.lock().clone()
    }
    pub fn apply(&self, event: &DuckEvent) -> bool {
        let mut s = self.lock();
        let changed = s.apply(event);
        if changed {
            s.revision += 1;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_failure_stays_visible_after_stop() {
        let mut s = LiveSnapshot::default();
        s.apply(&DuckEvent::RestoreFailed("stream #7".into()));
        s.worker_stopped();
        assert_eq!(s.state, RunState::Error);
        assert!(s.restore_failed);
    }

    #[test]
    fn counts_ducks_and_records_history() {
        let mut s = LiveSnapshot::default();
        s.apply(&DuckEvent::Started { label: "x".into(), call_threshold: 0.01, mic_threshold: 0.01, hold_ms: 700 });
        assert!(s.apply(&DuckEvent::VoiceActive { level: 0.1, duck_percent: 25 }));
        assert_eq!(s.state, RunState::Ducked);
        s.apply(&DuckEvent::VoiceActive { level: 0.1, duck_percent: 20 });
        assert_eq!(s.duck_count, 1);
        s.apply(&DuckEvent::VoiceInactive { level: 0.0 });
        assert_eq!(s.state, RunState::Neutral);
        assert!(s.history.iter().any(|h| h.kind == HistoryKind::Released));
    }

    #[test]
    fn levels_do_not_count_as_changes() {
        let mut s = LiveSnapshot::default();
        assert!(!s.apply(&DuckEvent::Levels { call: 0.1, mic: 0.0 }));
        assert_eq!(s.call_level, 0.1);
    }

    #[test]
    fn history_is_bounded() {
        let mut s = LiveSnapshot::default();
        for i in 0..(HISTORY_CAPACITY + 50) {
            s.apply(&DuckEvent::Message(format!("m{i}")));
        }
        assert_eq!(s.history.len(), HISTORY_CAPACITY);
    }

    #[test]
    fn editing_lock_rules() {
        assert!(RunState::Starting.editing_locked(true, false));
        assert!(RunState::Neutral.editing_locked(true, false));
        assert!(!RunState::Waiting.editing_locked(true, false));
        assert!(!RunState::Idle.editing_locked(false, false));
        assert!(RunState::Idle.editing_locked(false, true));
    }
}
