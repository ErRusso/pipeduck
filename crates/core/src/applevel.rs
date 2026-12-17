//! Per-app duck levels.
//!
//! PipeDuck ducks by lowering one virtual sink. An app with its own level gets
//! a matching change of its own stream volume, so that
//! `stream volume x sink volume` follows a line from 100% (not ducked) to the
//! app's level (fully ducked). The stream's original volume is recorded first
//! and written back when ducking ends or the app is removed from the list.

use crate::config::AppLevel;
use crate::graph::{Graph, SinkInput};
use crate::identity::AudioIdentity;

/// The highest stream volume PipeDuck will ask for.
pub const MAX_STREAM_PERCENT: f64 = 150.0;
/// Ignore changes smaller than this (percentage points) to avoid server chatter.
const MIN_STEP: f64 = 0.4;

/// Stream volume (percent) that gives `level` at full duck for a stream that
/// plays at `original` normally.
///
/// `sink_percent` is the current volume of the virtual sink, `duck_percent` the
/// global duck level it is heading to.
pub fn stream_target(original: f64, level: f64, sink_percent: f64, duck_percent: f64) -> f64 {
    if duck_percent >= 99.9 || sink_percent >= 99.9 {
        return original;
    }
    let progress = ((100.0 - sink_percent) / (100.0 - duck_percent)).clamp(0.0, 1.0);
    let effective = 100.0 + (level - 100.0) * progress;
    let scale = effective / sink_percent.max(1.0);
    (original * scale).clamp(0.0, MAX_STREAM_PERCENT)
}

fn level_for<'a>(levels: &'a [AppLevel], identity: &AudioIdentity) -> Option<&'a AppLevel> {
    levels.iter().find(|l| identity.matches_exactly(&l.source) || identity.matches_stable_source(&l.source))
}

#[derive(Debug, Clone)]
struct Adjusted {
    index: u32,
    serial: Option<String>,
    node_name: Option<String>,
    channels: u8,
    original: f64,
    last: f64,
}

impl Adjusted {
    fn is(&self, input: &SinkInput) -> bool {
        if input.index != self.index {
            return false;
        }
        match (&self.serial, input.serial()) {
            (Some(a), Some(b)) => a == b,
            (Some(_), None) => false,
            // Without a serial, a stream must at least share its node name.
            _ => self.node_name.is_some() && self.node_name.as_deref() == input.node_name(),
        }
    }
}

/// Streams whose own volume PipeDuck has changed.
#[derive(Debug, Default)]
pub struct AppLevelState {
    adjusted: Vec<Adjusted>,
}

impl AppLevelState {
    pub fn is_idle(&self) -> bool {
        self.adjusted.is_empty()
    }

    /// Brings every listed stream on the virtual sink to its target volume.
    /// Streams that left the list, the sink or the graph are put back first.
    pub fn apply(
        &mut self,
        graph: &dyn Graph,
        levels: &[AppLevel],
        virtual_sink: u32,
        sink_percent: f64,
        duck_percent: f64,
    ) {
        let Ok(inputs) = graph.sink_inputs() else { return };

        // Put back streams that no longer qualify (still the same stream only).
        let mut keep = Vec::new();
        for a in std::mem::take(&mut self.adjusted) {
            match inputs.iter().find(|i| a.is(i)) {
                None => {} // the stream is gone; nothing to restore
                Some(i) => {
                    let wanted = i.sink == virtual_sink && level_for(levels, &i.identity()).is_some();
                    if wanted {
                        keep.push(a);
                    } else if graph.set_sink_input_volume(a.index, a.channels, a.original).is_err() {
                        keep.push(a); // retry on the next call
                    }
                }
            }
        }
        self.adjusted = keep;

        let idle = sink_percent >= 99.9 || duck_percent >= 99.9;
        let mut done: Vec<u32> = Vec::new();
        for input in inputs.iter().filter(|i| i.sink == virtual_sink) {
            let identity = input.identity();
            if !identity.is_playback_stream() {
                continue;
            }
            let Some(level) = level_for(levels, &identity) else { continue };
            let pos = match self.adjusted.iter().position(|a| a.is(input)) {
                Some(p) => p,
                None => {
                    // Record the volume before touching it. Without a known
                    // volume the stream is left alone.
                    let Some(original) = input.volume_percent() else { continue };
                    self.adjusted.push(Adjusted {
                        index: input.index,
                        serial: input.serial().map(str::to_string),
                        node_name: input.node_name().map(str::to_string),
                        channels: input.channels.max(1),
                        original,
                        last: original,
                    });
                    self.adjusted.len() - 1
                }
            };
            let a = &mut self.adjusted[pos];
            let target = stream_target(a.original, f64::from(level.percent), sink_percent, duck_percent);
            if (target - a.last).abs() >= MIN_STEP || (target == a.original && a.last != a.original) {
                if graph.set_sink_input_volume(a.index, a.channels, target).is_ok() {
                    a.last = target;
                } else {
                    log::debug!("could not set the volume of stream #{}", a.index);
                    continue;
                }
            }
            // Not ducked and back at its own volume: forget it, so a volume the
            // user sets between ducks is recorded fresh at the next duck.
            if idle && a.last == a.original {
                done.push(a.index);
            }
        }
        self.adjusted.retain(|a| !done.contains(&a.index));
    }

    /// Writes every recorded original volume back. Returns the streams that
    /// could not be restored (they stay recorded, so a later call can retry).
    pub fn restore_all(&mut self, graph: &dyn Graph) -> Vec<u32> {
        // If the streams cannot be listed, restore nothing and keep every record.
        let Ok(inputs) = graph.sink_inputs() else {
            return self.adjusted.iter().map(|a| a.index).collect();
        };
        let mut failed = Vec::new();
        self.adjusted.retain(|a| {
            // A stream that vanished, or an index the server reused, needs nothing.
            if !inputs.iter().any(|i| a.is(i)) {
                return false;
            }
            if graph.set_sink_input_volume(a.index, a.channels, a.original).is_ok() {
                false
            } else {
                failed.push(a.index);
                true
            }
        });
        failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_follows_the_sink_ramp() {
        // Global duck 25%, app level 50%, original volume 100%.
        assert_eq!(stream_target(100.0, 50.0, 100.0, 25.0), 100.0);
        // Fully ducked: sink 25% x stream 200% = 50% effective.
        assert!((stream_target(100.0, 50.0, 25.0, 25.0) - 150.0).abs() < 1e-9, "capped at 150%");
        // A level below the global duck lowers the stream: 25% x 80% = 20%.
        assert!((stream_target(100.0, 20.0, 25.0, 25.0) - 80.0).abs() < 1e-9);
        // Halfway down the ramp (sink 62.5%): effective 75%, stream 120%.
        assert!((stream_target(100.0, 50.0, 62.5, 25.0) - 120.0).abs() < 1e-9);
    }

    #[test]
    fn no_duck_means_no_change() {
        assert_eq!(stream_target(70.0, 10.0, 40.0, 100.0), 70.0);
        assert_eq!(stream_target(70.0, 10.0, 100.0, 25.0), 70.0);
    }

    #[test]
    fn target_never_exceeds_the_cap() {
        assert_eq!(stream_target(100.0, 100.0, 5.0, 5.0), MAX_STREAM_PERCENT);
        assert_eq!(stream_target(100.0, 0.0, 25.0, 25.0), 0.0);
    }
}
