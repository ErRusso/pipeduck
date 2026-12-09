//! Pure routing helpers: link planning and routed-stream bookkeeping.

use crate::graph::{Direction, Link, Port, SinkInput};
use crate::identity::source_label;
use anyhow::{bail, Result};

/// A stream PipeDuck moved to its virtual sink, with enough identity to be
/// restored safely even if the server reuses indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutedStream {
    pub index: u32,
    pub original_sink: u32,
    pub object_serial: Option<String>,
    pub node_name: Option<String>,
    pub label: String,
}

impl RoutedStream {
    pub fn from_input(input: &SinkInput, original_sink: u32) -> Self {
        Self {
            index: input.index,
            original_sink,
            object_serial: input.serial().map(str::to_string),
            node_name: input.node_name().map(str::to_string),
            label: source_label(&input.identity()),
        }
    }

    pub fn matches(&self, input: &SinkInput) -> bool {
        if let Some(serial) = &self.object_serial {
            return input.serial() == Some(serial.as_str());
        }
        if let Some(node) = &self.node_name {
            return input.node_name() == Some(node.as_str());
        }
        // Older servers may not expose a serial or node name. The label is the
        // best remaining fingerprint; a mismatch is safer than moving a stranger.
        !self.label.is_empty() && source_label(&input.identity()) == self.label
    }
}

/// Keeps only streams that are still on the virtual sink and still the same stream.
pub fn reconcile_routed(routed: Vec<RoutedStream>, current: &[SinkInput], virtual_sink: u32) -> Vec<RoutedStream> {
    routed
        .into_iter()
        .filter(|s| {
            current
                .iter()
                .find(|i| i.index == s.index)
                .is_some_and(|i| i.sink == virtual_sink && s.matches(i))
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RestorePass {
    pub attempted: usize,
    pub restored: Vec<u32>,
    pub failed: Vec<u32>,
    pub skipped: Vec<u32>,
}

/// One restore pass. `move_to_index` is tried first, `move_to_name` as fallback.
pub fn restore_routed(
    routed: &mut Vec<RoutedStream>,
    current: &[SinkInput],
    virtual_sink: u32,
    mut move_to_index: impl FnMut(u32, u32) -> bool,
    mut move_to_name: impl FnMut(u32) -> bool,
) -> RestorePass {
    let mut pass = RestorePass::default();
    let mut keep = Vec::new();
    for stream in routed.drain(..) {
        let Some(found) = current.iter().find(|i| i.index == stream.index) else {
            pass.skipped.push(stream.index);
            continue;
        };
        if !stream.matches(found) {
            // The server reused this index for another stream. Never move it.
            pass.skipped.push(stream.index);
            continue;
        }
        if found.sink != virtual_sink {
            // Already restored, or moved by the user.
            pass.skipped.push(stream.index);
            continue;
        }
        pass.attempted += 1;
        if move_to_index(stream.index, stream.original_sink) || move_to_name(stream.index) {
            pass.restored.push(stream.index);
        } else {
            pass.failed.push(stream.index);
            keep.push(stream);
        }
    }
    *routed = keep;
    pass
}

fn node_ports<'a>(ports: &'a [Port], node_name: &str, dir: Direction, prefix: &str) -> Vec<&'a Port> {
    ports
        .iter()
        .filter(|p| p.node_name == node_name && p.direction == dir && p.name.starts_with(prefix))
        .collect()
}

fn choose_stereo<'a>(ports: Vec<&'a Port>) -> Vec<&'a Port> {
    for (l, r) in [("FL", "FR"), ("AUX0", "AUX1")] {
        let left = ports.iter().find(|p| p.channel == l);
        let right = ports.iter().find(|p| p.channel == r);
        if let (Some(l), Some(r)) = (left, right) {
            return vec![*l, *r];
        }
    }
    ports.into_iter().take(2).collect()
}

/// Port pairs `(virtual monitor, real playback)` to link so the virtual sink
/// plays through the real output.
pub fn monitor_links(ports: &[Port], virtual_sink: &str, real_sink: &str) -> Result<Vec<(u32, u32)>> {
    let monitors = node_ports(ports, virtual_sink, Direction::Output, "monitor_");
    let playback = node_ports(ports, real_sink, Direction::Input, "playback_");
    if monitors.is_empty() {
        bail!("no monitor ports found for virtual sink {virtual_sink}");
    }
    if playback.is_empty() {
        bail!("no playback ports found for sink {real_sink}");
    }
    let monitors = choose_stereo(monitors);
    let playback = choose_stereo(playback);
    let pairs: Vec<(u32, u32)> = monitors.iter().zip(playback.iter()).map(|(m, p)| (m.id, p.id)).collect();
    if pairs.is_empty() {
        bail!("could not pair monitor ports for {virtual_sink} with {real_sink}");
    }
    Ok(pairs)
}

pub fn missing_links(desired: &[(u32, u32)], existing: &[Link]) -> Vec<(u32, u32)> {
    desired
        .iter()
        .copied()
        .filter(|(o, i)| !existing.iter().any(|l| l.output_port == *o && l.input_port == *i))
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CleanupResult {
    pub complete: bool,
    pub inspection_failed: bool,
    pub sink_left_alive: bool,
    pub failed_inputs: Vec<u32>,
    pub skipped_inputs: Vec<u32>,
    pub detail: String,
}

impl CleanupResult {
    pub fn describe(&self) -> String {
        if self.complete {
            return "all routed streams restored".into();
        }
        let mut msg = if self.detail.is_empty() {
            "could not restore every routed stream".to_string()
        } else {
            self.detail.clone()
        };
        if self.inspection_failed {
            msg.push_str(" (could not inspect the audio graph)");
        }
        if !self.failed_inputs.is_empty() {
            let ids: Vec<String> = self.failed_inputs.iter().map(|i| format!("#{i}")).collect();
            msg.push_str(&format!(" (streams: {})", ids.join(" ")));
        }
        if !self.skipped_inputs.is_empty() {
            let ids: Vec<String> = self.skipped_inputs.iter().map(|i| format!("#{i}")).collect();
            msg.push_str(&format!(" (skipped: {})", ids.join(" ")));
        }
        if self.sink_left_alive {
            msg.push_str("; the virtual sink was left alive to avoid terminating audio");
        }
        msg
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Props;

    fn input(index: u32, sink: u32, serial: &str) -> SinkInput {
        let mut props = Props::new();
        props.insert("object.serial".into(), serial.into());
        props.insert("application.name".into(), format!("app{index}"));
        SinkInput { index, sink, props }
    }

    fn port(id: u32, node: &str, name: &str, dir: Direction, ch: &str) -> Port {
        Port { id, node_id: 0, node_name: node.into(), name: name.into(), direction: dir, channel: ch.into() }
    }

    #[test]
    fn index_reuse_is_never_restored() {
        let routed = vec![RoutedStream::from_input(&input(7, 5, "100"), 1)];
        // Index 7 now belongs to a different stream (serial changed).
        let current = vec![input(7, 5, "999")];
        let mut r = routed.clone();
        let pass = restore_routed(&mut r, &current, 5, |_, _| panic!("must not move"), |_| panic!("must not move"));
        assert_eq!(pass.skipped, vec![7]);
        assert!(r.is_empty());
        assert!(reconcile_routed(routed, &current, 5).is_empty());
    }

    #[test]
    fn restore_falls_back_to_name_and_keeps_failures() {
        let mut routed = vec![
            RoutedStream::from_input(&input(1, 5, "a"), 1),
            RoutedStream::from_input(&input(2, 5, "b"), 1),
            RoutedStream::from_input(&input(3, 9, "c"), 1),
        ];
        let current = vec![input(1, 5, "a"), input(2, 5, "b"), input(3, 9, "c")];
        let pass = restore_routed(&mut routed, &current, 5, |i, _| i == 1, |i| i == 2 && false);
        assert_eq!(pass.restored, vec![1]);
        assert_eq!(pass.failed, vec![2]);
        assert_eq!(pass.skipped, vec![3]);
        assert_eq!(routed.len(), 1);
        assert_eq!(routed[0].index, 2);
    }

    #[test]
    fn links_pair_stereo_channels() {
        let ports = vec![
            port(1, "vs", "monitor_FR", Direction::Output, "FR"),
            port(2, "vs", "monitor_FL", Direction::Output, "FL"),
            port(3, "real", "playback_FL", Direction::Input, "FL"),
            port(4, "real", "playback_FR", Direction::Input, "FR"),
            port(5, "real", "capture_FL", Direction::Output, "FL"),
        ];
        assert_eq!(monitor_links(&ports, "vs", "real").unwrap(), vec![(2, 3), (1, 4)]);
        assert!(monitor_links(&ports, "nope", "real").is_err());
        assert!(monitor_links(&ports, "vs", "nope").is_err());
    }

    #[test]
    fn mono_and_aux_sinks() {
        let ports = vec![
            port(1, "vs", "monitor_FL", Direction::Output, "FL"),
            port(2, "vs", "monitor_FR", Direction::Output, "FR"),
            port(3, "dac", "playback_AUX0", Direction::Input, "AUX0"),
            port(4, "dac", "playback_AUX1", Direction::Input, "AUX1"),
        ];
        assert_eq!(monitor_links(&ports, "vs", "dac").unwrap(), vec![(1, 3), (2, 4)]);
    }

    #[test]
    fn missing_links_skips_existing() {
        let existing = [Link { id: 1, output_port: 2, input_port: 3 }];
        assert_eq!(missing_links(&[(2, 3), (1, 4)], &existing), vec![(1, 4)]);
    }

    #[test]
    fn describe_cleanup_mentions_details() {
        let r = CleanupResult { failed_inputs: vec![7], sink_left_alive: true, ..Default::default() };
        let text = r.describe();
        assert!(text.contains("#7") && text.contains("left alive"));
    }
}
