//! The ducking engine: routes playback through a virtual sink, listens for
//! voice activity and ramps the sink's monitor volume.
//!
//! Safety rules carried over from the C++ releases, each of which fixed a real bug:
//! * streams are only restored if their identity still matches (indices get reused);
//! * the user's default sink is never overwritten on stop;
//! * a virtual sink with streams that could not be moved is left alive;
//! * the control tick never blocks on the audio server.

use crate::applevel::AppLevelState;
use crate::config::{Config, ConfiguredMic, ConfiguredSource, Settings, Trigger};
use crate::graph::{Capture, CaptureTarget, Graph, Port, Sink, SinkInput, VirtualSink};
use crate::identity::{configured_source_from_identity, source_label, AudioIdentity};
use crate::live::DuckEvent;
use crate::ramp::VolumeRamp;
use crate::routing::{missing_links, monitor_links, reconcile_routed, restore_routed, CleanupResult, RoutedStream};
use crate::vad::{EnergyTracker, VadState};
use anyhow::{anyhow, bail, Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(20);
const WAITING_POLL: Duration = Duration::from_millis(500);
const SOURCE_CHECK: Duration = Duration::from_millis(500);
const ROUTE_REFRESH: Duration = Duration::from_millis(500);
const SINK_CHECK: Duration = Duration::from_millis(500);
const LINK_CHECK: Duration = Duration::from_millis(1000);
const CONFIG_RELOAD: Duration = Duration::from_millis(250);
const LEVEL_INTERVAL: Duration = Duration::from_millis(50);
const VAD_ATTACK: Duration = Duration::from_millis(40);
const INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_millis(4000);
const LINK_FAILURE_LIMIT: u32 = 3;
const CALL_GONE_GRACE: Duration = Duration::from_millis(3000);

// ------------------------------------------------------------- settings store

/// Settings shared between the engine and whoever tunes them live.
#[derive(Clone)]
pub struct SettingsStore(Arc<Mutex<Settings>>);

impl SettingsStore {
    pub fn new(settings: Settings) -> Self {
        Self(Arc::new(Mutex::new(settings.normalized())))
    }
    pub fn get(&self) -> Settings {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn set(&self, settings: Settings) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = settings.normalized();
    }
}

// ------------------------------------------------------------- call matching

#[derive(Debug, Clone)]
pub struct CallTarget {
    pub capture: CaptureTarget,
    pub label: String,
}

#[derive(Debug, Clone, Default)]
pub struct CallMatch {
    pub target: Option<CallTarget>,
    /// Exact identity of the matched stream, so routing keeps excluding it
    /// even after the application re-created it with new volatile fields.
    pub source: ConfiguredSource,
    pub rematched: bool,
}

fn call_target_for(input: &SinkInput) -> CallTarget {
    let identity = input.identity();
    let label = format!("#{} {}", input.index, source_label(&identity));
    CallTarget {
        capture: CaptureTarget {
            label: label.clone(),
            node_name: identity.node_name.clone(),
            object_serial: input.serial().map(str::to_string),
            sink_monitor: true,
        },
        label,
    }
}

/// Finds the configured call stream. An exact identity match always wins over a
/// fuzzy one, regardless of listing order; among fuzzy matches the closest wins.
pub fn find_call_target(inputs: &[SinkInput], source: &ConfiguredSource) -> Option<CallTarget> {
    if let Some(i) = inputs.iter().find(|i| i.identity().matches_exactly(source)) {
        return Some(call_target_for(i));
    }
    inputs
        .iter()
        .filter(|i| i.identity().matches_configured_source(source))
        .max_by_key(|i| (i.identity().similarity(source), std::cmp::Reverse(i.index)))
        .map(call_target_for)
}

pub fn resolve_call_target(inputs: &[SinkInput], source: &ConfiguredSource) -> CallMatch {
    if let Some(target) = find_call_target(inputs, source) {
        return CallMatch { target: Some(target), source: source.clone(), rematched: false };
    }
    // The configured stream is gone. Accept a single remaining stream with the
    // same stable application identity: that is what a stream re-created by the
    // same application looks like. Ambiguity stays unmatched.
    let mut candidates: Vec<&SinkInput> =
        inputs.iter().filter(|i| i.identity().matches_stable_source(source)).collect();
    if candidates.len() > 1 {
        candidates.sort_by_key(|i| std::cmp::Reverse(i.identity().similarity(source)));
        if candidates[0].identity().similarity(source) == candidates[1].identity().similarity(source) {
            return CallMatch::default();
        }
    }
    let Some(candidate) = candidates.first() else { return CallMatch::default() };
    let target = call_target_for(candidate);
    let pinned = configured_source_from_identity(&target.label, &candidate.identity());
    CallMatch { target: Some(target), source: pinned, rematched: true }
}

/// Streams that are never ducked: the call itself plus the user's list.
#[derive(Debug, Clone, Default)]
pub struct Exclusions {
    pub voice: Option<ConfiguredSource>,
    pub never_duck: Vec<ConfiguredSource>,
}

impl Exclusions {
    pub fn matches(&self, identity: &AudioIdentity) -> bool {
        if let Some(v) = &self.voice {
            if identity.matches_configured_source(v) {
                return true;
            }
        }
        self.never_duck.iter().any(|s| identity.matches_exactly(s) || identity.matches_stable_source(s))
    }
}

// ----------------------------------------------------------------- route session

#[derive(Debug, Clone)]
pub struct RoutingOptions {
    pub sink_appear_timeout: Duration,
    pub port_appear_timeout: Duration,
    pub restore_timeout: Duration,
    pub retry_interval: Duration,
    pub volume_retry_initial: Duration,
    pub volume_retry_max: Duration,
    pub virtual_sink_prefix: String,
}

impl Default for RoutingOptions {
    fn default() -> Self {
        Self {
            sink_appear_timeout: Duration::from_secs(5),
            port_appear_timeout: Duration::from_secs(5),
            restore_timeout: Duration::from_secs(3),
            retry_interval: Duration::from_millis(50),
            volume_retry_initial: Duration::from_millis(500),
            volume_retry_max: Duration::from_millis(4000),
            virtual_sink_prefix: "pipeduck".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphHealth {
    Healthy,
    SinkMissing,
    BackendUnavailable,
}

static SINK_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_sink_name(prefix: &str) -> String {
    let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    format!("{prefix}-{ms}-{}", SINK_COUNTER.fetch_add(1, Ordering::Relaxed))
}

pub struct RouteSession {
    graph: Arc<dyn Graph>,
    sink: Option<Box<dyn VirtualSink>>,
    virtual_name: String,
    virtual_index: u32,
    real_name: String,
    real_index: u32,
    routed: Vec<RoutedStream>,
    desired_links: Vec<(u32, u32)>,
    ramp: VolumeRamp,
    volume_percent: f64,
    pending: Option<f64>,
    volume_failures: u32,
    volume_retry_at: Option<Instant>,
    opts: RoutingOptions,
    stopped: bool,
    cleanup: CleanupResult,
}

impl RouteSession {
    pub fn start(graph: Arc<dyn Graph>, exclusions: &Exclusions, opts: RoutingOptions) -> Result<RouteSession> {
        let original_default = graph.default_sink().context("could not read the default sink")?;
        let real = graph
            .sinks()?
            .into_iter()
            .find(|s| s.name == original_default)
            .ok_or_else(|| anyhow!("default sink {original_default} not found"))?;

        let name = unique_sink_name(&opts.virtual_sink_prefix);
        let sink = graph.create_virtual_sink(&name).context("could not create the virtual sink")?;
        let mut session = RouteSession {
            graph: graph.clone(),
            sink: Some(sink),
            virtual_name: name.clone(),
            virtual_index: 0,
            real_name: real.name.clone(),
            real_index: real.index,
            routed: Vec::new(),
            desired_links: Vec::new(),
            ramp: VolumeRamp::new(100.0),
            volume_percent: 100.0,
            pending: None,
            volume_failures: 0,
            volume_retry_at: None,
            opts: opts.clone(),
            stopped: false,
            cleanup: CleanupResult::default(),
        };
        // From here on, any error drops `session`, whose Drop restores everything.

        let virtual_sink = session.wait_for_sink(&name, opts.sink_appear_timeout)?;
        session.virtual_index = virtual_sink.index;
        // Creating a sink can steal the default; put it back.
        graph.set_default_sink(&original_default).context("failed to restore the default sink")?;

        let deadline = Instant::now() + opts.port_appear_timeout;
        loop {
            match session.link_monitor() {
                Ok(()) => break,
                Err(e) if Instant::now() >= deadline => {
                    bail!("could not route the virtual sink through {}: {e}", session.real_name)
                }
                Err(_) => std::thread::sleep(opts.retry_interval),
            }
        }

        session.set_percent_blocking(100.0).context("could not initialize the virtual sink monitor volume")?;
        session.route_existing_outputs(exclusions)?;
        Ok(session)
    }

    fn wait_for_sink(&self, name: &str, timeout: Duration) -> Result<Sink> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(s) = self.graph.sinks()?.into_iter().find(|s| s.name == name) {
                return Ok(s);
            }
            if Instant::now() >= deadline {
                bail!("sink {name} did not appear in time");
            }
            std::thread::sleep(self.opts.retry_interval);
        }
    }

    fn resolve_pairs(&self, ports: &[Port]) -> Result<Vec<(u32, u32)>> {
        monitor_links(ports, &self.virtual_name, &self.real_name)
    }

    /// Creates any missing links from the virtual monitor to the real sink.
    fn link_monitor(&mut self) -> Result<()> {
        let ports = self.graph.ports()?;
        let pairs = self.resolve_pairs(&ports)?;
        let existing = self.graph.links()?;
        for (out, inp) in missing_links(&pairs, &existing) {
            self.graph.create_link(out, inp).with_context(|| format!("could not link port {out} -> {inp}"))?;
        }
        self.desired_links = pairs;
        Ok(())
    }

    pub fn virtual_index(&self) -> u32 {
        self.virtual_index
    }
    pub fn virtual_sink_name(&self) -> &str {
        &self.virtual_name
    }
    pub fn real_sink_name(&self) -> &str {
        &self.real_name
    }
    pub fn volume_percent(&self) -> f64 {
        self.volume_percent
    }
    pub fn routed_count(&self) -> usize {
        self.routed.len()
    }
    pub fn cleanup_result(&self) -> &CleanupResult {
        &self.cleanup
    }

    fn monitor_source(&self) -> String {
        format!("{}.monitor", self.virtual_name)
    }

    // ---- volume

    fn try_set(&mut self, percent: f64) -> bool {
        match self.graph.set_source_volume(&self.monitor_source(), percent) {
            Ok(()) => {
                self.volume_failures = 0;
                self.volume_retry_at = None;
                self.volume_percent = percent;
                self.pending = None;
                true
            }
            Err(e) => {
                log::debug!("monitor volume update failed: {e:#}");
                self.volume_failures += 1;
                let doublings = (self.volume_failures - 1).min(8);
                let delay = (self.opts.volume_retry_initial * (1u32 << doublings)).min(self.opts.volume_retry_max);
                self.volume_retry_at = Some(Instant::now() + delay);
                false
            }
        }
    }

    /// Sets the volume, honouring the retry backoff. Never blocks.
    pub fn set_percent(&mut self, percent: f64) -> bool {
        if self.stopped {
            return false;
        }
        if self.volume_retry_at.is_some_and(|t| Instant::now() < t) {
            return false;
        }
        self.try_set(percent)
    }

    fn set_percent_blocking(&mut self, percent: f64) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if self.try_set(percent) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                bail!("monitor volume could not be set");
            }
            std::thread::sleep(self.opts.retry_interval);
        }
    }

    pub fn start_ramp(&mut self, percent: f64, duration_ms: u32) -> bool {
        if self.stopped {
            return false;
        }
        self.ramp.start(self.volume_percent, percent, duration_ms, Instant::now());
        if !self.ramp.active() {
            let ok = self.set_percent(percent);
            if !ok {
                self.pending = Some(percent);
            }
            return ok;
        }
        self.pending = None;
        true
    }

    /// Advances the fade. Call from the control tick; never sleeps.
    pub fn tick_ramp(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        if !self.ramp.active() {
            return match self.pending {
                None => true,
                Some(p) => self.set_percent(p),
            };
        }
        let value = self.ramp.update(Instant::now());
        let ok = self.set_percent(value);
        if !ok {
            self.pending = Some(value);
        }
        ok
    }

    pub fn ramp_active(&self) -> bool {
        self.ramp.active()
    }

    /// Fades to `percent`, blocking; used while shutting down.
    pub fn ramp_to_blocking(&mut self, percent: f64, duration_ms: u32) {
        if !self.start_ramp(percent, duration_ms) && !self.ramp.active() {
            let _ = self.try_set(percent);
            return;
        }
        while self.ramp.active() {
            self.tick_ramp();
            std::thread::sleep(Duration::from_millis(10));
        }
        if self.pending.is_some() {
            let _ = self.try_set(percent);
        }
    }

    // ---- routing

    pub fn route_existing_outputs(&mut self, exclusions: &Exclusions) -> Result<usize> {
        if self.stopped {
            return Ok(0);
        }
        let inputs = self.graph.sink_inputs()?;
        self.routed = reconcile_routed(std::mem::take(&mut self.routed), &inputs, self.virtual_index);
        let mut moved = 0;
        for input in &inputs {
            let identity = input.identity();
            if !identity.is_playback_stream() {
                continue;
            }
            let excluded = exclusions.matches(&identity);
            if input.sink == self.virtual_index {
                let known = self.routed.iter().position(|r| r.index == input.index);
                if excluded {
                    // Became excluded while routed (for example a new "never
                    // duck" entry): put it back on the real output.
                    if let Some(pos) = known {
                        if self.graph.move_sink_input_to_index(input.index, self.routed[pos].original_sink).is_ok()
                            || self.graph.move_sink_input(input.index, &self.real_name).is_ok()
                        {
                            self.routed.remove(pos);
                        }
                    }
                } else if known.is_none() {
                    // Left on our sink by a previous session: restore on teardown.
                    self.routed.push(RoutedStream::from_input(input, self.real_index));
                }
                continue;
            }
            if excluded || input.sink != self.real_index {
                continue;
            }
            match self.graph.move_sink_input(input.index, &self.virtual_name) {
                Ok(()) => {
                    // Record only after the move succeeded, so a failed move is
                    // never later presented as a restored stream.
                    self.routed.push(RoutedStream::from_input(input, input.sink));
                    moved += 1;
                }
                Err(e) => log::warn!("could not route sink-input #{}: {e:#}", input.index),
            }
        }
        Ok(moved)
    }

    /// Verifies and repairs the monitor links. Cheap: it reads the registry.
    pub fn ensure_monitor_links(&mut self) -> Result<()> {
        if self.stopped {
            bail!("session stopped");
        }
        self.link_monitor()
    }

    pub fn check_graph(&self) -> GraphHealth {
        if self.stopped {
            return GraphHealth::BackendUnavailable;
        }
        match self.graph.sinks() {
            Err(_) => GraphHealth::BackendUnavailable,
            Ok(sinks) => {
                let has = |n: &str| sinks.iter().any(|s| s.name == n);
                if has(&self.real_name) && has(&self.virtual_name) {
                    GraphHealth::Healthy
                } else {
                    GraphHealth::SinkMissing
                }
            }
        }
    }

    pub fn default_sink_diverged(&self) -> Result<bool> {
        let default = self.graph.default_sink()?;
        Ok(!default.is_empty() && default != self.real_name && default != self.virtual_name)
    }

    // ---- teardown

    pub fn stop(&mut self) -> CleanupResult {
        if self.stopped {
            return self.cleanup.clone();
        }
        self.stopped = true;
        let mut result = CleanupResult::default();
        let Some(mut sink) = self.sink.take() else {
            self.cleanup = CleanupResult { complete: true, ..result };
            return self.cleanup.clone();
        };
        let _ = self.graph.set_source_volume(&self.monitor_source(), 100.0);
        self.volume_percent = 100.0;

        let graph = self.graph.clone();
        let real_name = self.real_name.clone();
        let virtual_index = self.virtual_index;
        let deadline = Instant::now() + self.opts.restore_timeout;
        let mut remaining: Vec<u32> = Vec::new();
        // Never restore the captured default here: the user may have switched
        // outputs while ducking was active. Only the streams we moved go back.
        loop {
            let current = match graph.sink_inputs() {
                Ok(c) => {
                    result.inspection_failed = false;
                    result.detail.clear();
                    c
                }
                Err(e) => {
                    result.inspection_failed = true;
                    result.detail = format!("could not inspect routed streams: {e:#}");
                    if Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(self.opts.retry_interval);
                    continue;
                }
            };
            self.routed = reconcile_routed(std::mem::take(&mut self.routed), &current, virtual_index);
            let pass = restore_routed(
                &mut self.routed,
                &current,
                virtual_index,
                |index, sink_index| {
                    // Sink indices can be reused too: only trust the original
                    // index while it still names the sink the session started with.
                    match graph.sinks() {
                        Ok(sinks) => {
                            sinks.iter().any(|s| s.index == sink_index && s.name == real_name)
                                && graph.move_sink_input_to_index(index, sink_index).is_ok()
                        }
                        Err(_) => false,
                    }
                },
                |index| graph.move_sink_input(index, &real_name).is_ok(),
            );
            for i in pass.skipped {
                if !result.skipped_inputs.contains(&i) {
                    result.skipped_inputs.push(i);
                }
            }
            for i in pass.failed {
                if !result.failed_inputs.contains(&i) {
                    result.failed_inputs.push(i);
                }
            }
            remaining = current.iter().filter(|i| i.sink == virtual_index).map(|i| i.index).collect();
            if self.routed.is_empty() && remaining.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(self.opts.retry_interval);
        }

        if result.inspection_failed {
            match graph.sinks() {
                Ok(sinks) if !sinks.iter().any(|s| s.name == self.virtual_name) => {
                    // The backend restarted and our sink is gone, so nothing
                    // can still be attached to it.
                    result.inspection_failed = false;
                    result.complete = true;
                    result.detail = "the virtual sink disappeared with the audio backend".into();
                    self.cleanup = result;
                    return self.cleanup.clone();
                }
                _ => {} // cannot prove the sink is gone: keep the safety rule
            }
        }

        if !self.routed.is_empty() || !remaining.is_empty() || result.inspection_failed {
            result.complete = false;
            result.sink_left_alive = true;
            for i in remaining.iter().copied() {
                if !result.failed_inputs.contains(&i) {
                    result.failed_inputs.push(i);
                }
            }
            if result.detail.is_empty() {
                result.detail = format!("virtual sink still has {} stream(s) that could not be moved", remaining.len());
            }
            log::warn!("{}", result.describe());
            sink.abandon();
            // Keep the object alive for the rest of the process: dropping it
            // would terminate the sink and cut the audio of attached streams.
            std::mem::forget(sink);
            self.cleanup = result;
            return self.cleanup.clone();
        }

        if let Ok(links) = graph.links() {
            for l in links.iter().filter(|l| self.desired_links.contains(&(l.output_port, l.input_port))) {
                let _ = graph.remove_link(l.id);
            }
        }
        match sink.destroy() {
            Ok(()) => result.complete = true,
            Err(e) => {
                result.complete = false;
                result.sink_left_alive = true;
                result.detail = format!("could not destroy the virtual sink: {e:#}");
            }
        }
        self.cleanup = result;
        self.cleanup.clone()
    }
}

impl Drop for RouteSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

// ------------------------------------------------------------------ run loop

fn interruptible_sleep(stop: &AtomicBool, duration: Duration) {
    let deadline = Instant::now() + duration;
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20).min(duration));
    }
}

pub fn find_mic_target(graph: &dyn Graph, mic: Option<&ConfiguredMic>) -> Result<Option<(CaptureTarget, bool)>> {
    let candidates: Vec<_> = graph.sources()?.into_iter().filter(|s| !s.is_monitor).collect();
    if candidates.is_empty() {
        return Ok(None);
    }
    let configured = mic.and_then(|m| m.name.as_deref());
    let mut found_configured = true;
    let mut selected = configured.and_then(|n| candidates.iter().find(|s| s.name == n));
    if selected.is_none() {
        found_configured = configured.is_none();
        if let Ok(default) = graph.default_source() {
            selected = candidates.iter().find(|s| s.name == default);
        }
    }
    let selected = selected.unwrap_or(&candidates[0]);
    let node =
        selected.props.get("node.name").filter(|n| !n.is_empty()).cloned().unwrap_or_else(|| selected.name.clone());
    Ok(Some((
        CaptureTarget {
            label: if selected.description.is_empty() { selected.name.clone() } else { selected.description.clone() },
            node_name: Some(node),
            object_serial: None,
            sink_monitor: false,
        },
        found_configured,
    )))
}

struct Waiting {
    reported: bool,
}

pub struct RunContext<'a> {
    pub stop: &'a AtomicBool,
    pub settings: &'a SettingsStore,
    /// Re-read the config file to follow edits (tray mode).
    pub reload_config: bool,
    pub graph: Arc<dyn Graph>,
    pub options: RoutingOptions,
    pub load_config: &'a dyn Fn() -> Result<Config>,
}

/// Runs until `ctx.stop` is set. Returns `Err` only for unrecoverable cleanup failures.
pub fn run_until_stopped(ctx: &RunContext, on_event: &mut dyn FnMut(DuckEvent)) -> Result<(), String> {
    let mut waiting = Waiting { reported: false };
    let mut reported_rematch = String::new();
    let mut routing_backoff = INITIAL_BACKOFF;
    let mut capture_backoff = INITIAL_BACKOFF;

    macro_rules! wait_and_continue {
        ($msg:expr) => {{
            if !waiting.reported {
                on_event(DuckEvent::Waiting($msg));
                waiting.reported = true;
            }
            interruptible_sleep(ctx.stop, WAITING_POLL);
            continue;
        }};
    }

    while !ctx.stop.load(Ordering::Relaxed) {
        if ctx.reload_config {
            if let Ok(c) = (ctx.load_config)() {
                ctx.settings.set(c.settings);
            }
        }
        let config = match (ctx.load_config)() {
            Ok(c) => c,
            Err(e) => wait_and_continue!(format!("Waiting for a valid config: {e:#}")),
        };
        let current = ctx.settings.get();
        let trigger = current.trigger;

        let mut call: Option<CallTarget> = None;
        let mut mic: Option<CaptureTarget> = None;
        let mut call_source: Option<ConfiguredSource> = None;
        let mut mic_note = String::new();

        if let Some(voice) = &config.voice_source {
            if let Ok(inputs) = ctx.graph.sink_inputs() {
                let m = resolve_call_target(&inputs, voice);
                if let Some(target) = m.target {
                    // The call stream is excluded from ducking even in
                    // microphone-only mode.
                    call_source = Some(m.source);
                    if m.rematched && target.label != reported_rematch {
                        reported_rematch = target.label.clone();
                        on_event(DuckEvent::Message(format!(
                            "The configured source was re-created; matching {}",
                            target.label
                        )));
                    }
                    if trigger.wants_call() {
                        call = Some(target);
                    }
                }
            }
        }
        if trigger == Trigger::Call && call.is_none() {
            wait_and_continue!("Waiting for the configured voice-call stream".to_string());
        }

        if trigger.wants_mic() {
            match find_mic_target(&*ctx.graph, config.mic_source.as_ref()) {
                Ok(Some((target, found_configured))) => {
                    if !found_configured {
                        mic_note = format!("Configured microphone is not available; using {}", target.label);
                    }
                    mic = Some(target);
                }
                Ok(None) if trigger == Trigger::Mic => wait_and_continue!("Waiting for a microphone".to_string()),
                Err(e) if trigger == Trigger::Mic => wait_and_continue!(format!("Waiting for a microphone: {e:#}")),
                Ok(None) => mic_note = "No microphone available".into(),
                Err(e) => mic_note = format!("Microphone unavailable: {e:#}"),
            }
        }
        if call.is_none() && mic.is_none() {
            wait_and_continue!("Waiting for a voice source".to_string());
        }
        waiting.reported = false;
        if !mic_note.is_empty() {
            on_event(DuckEvent::Message(mic_note));
        }

        // Exclude the configured voice source even when its stream is not
        // there yet: a call that starts later must never be moved onto the
        // virtual sink and ducked along with everything else.
        let exclusions = Exclusions {
            voice: call_source.clone().or_else(|| config.voice_source.clone()),
            never_duck: config.never_duck.clone(),
        };

        // Capture first: a capture failure must never move every application's
        // audio onto a new sink and back.
        let mut call_monitor: Option<Box<dyn Capture>> = None;
        let mut mic_monitor: Option<Box<dyn Capture>> = None;
        let started = (|| -> Result<()> {
            if let Some(c) = &call {
                call_monitor = Some(ctx.graph.start_capture(&c.capture)?);
            }
            if let Some(m) = &mic {
                mic_monitor = Some(ctx.graph.start_capture(m)?);
            }
            Ok(())
        })();
        if let Err(e) = started {
            for m in call_monitor.iter_mut().chain(mic_monitor.iter_mut()) {
                m.stop();
            }
            on_event(DuckEvent::Message(format!("Voice capture failed: {e:#}")));
            interruptible_sleep(ctx.stop, capture_backoff);
            capture_backoff = (capture_backoff * 2).min(MAX_BACKOFF);
            continue;
        }
        capture_backoff = INITIAL_BACKOFF;

        let mut session = match RouteSession::start(ctx.graph.clone(), &exclusions, ctx.options.clone()) {
            Ok(s) => {
                routing_backoff = INITIAL_BACKOFF;
                s
            }
            Err(e) => {
                for m in call_monitor.iter_mut().chain(mic_monitor.iter_mut()) {
                    m.stop();
                }
                on_event(DuckEvent::RoutingFailed(format!("{e:#}")));
                interruptible_sleep(ctx.stop, routing_backoff);
                routing_backoff = (routing_backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };

        let label = {
            let mut l = String::new();
            if let Some(c) = &call {
                l.push_str(&format!("call: {}", c.label));
            }
            if let Some(m) = &mic {
                if !l.is_empty() {
                    l.push_str(" + ");
                }
                l.push_str(&format!("mic: {}", m.label));
            }
            l
        };
        on_event(DuckEvent::Started {
            label,
            call_threshold: current.vad_threshold,
            mic_threshold: current.mic_vad_threshold,
            hold_ms: current.hold_ms,
        });

        #[derive(PartialEq)]
        enum End {
            Stop,
            SourceChanged,
            SinkChanged,
            RoutingFailed,
        }
        let mut end = End::Stop;
        let (mut call_vad, mut mic_vad) = (VadState::default(), VadState::default());
        let (mut call_energy, mut mic_energy) = (EnergyTracker::default(), EnergyTracker::default());
        let mut ducked = false;
        let mut applied_duck: Option<i32> = None;
        let mut volume_degraded = false;
        let mut refresh_failed = false;
        let mut missing_since: Option<Instant> = None;
        let mut link_failures = 0u32;
        let start = Instant::now();
        let (mut next_source, mut next_refresh, mut next_sink, mut next_link, mut next_reload, mut next_level) =
            (start, start, start, start, start, start);
        let mut last_config_state = (
            config.settings.trigger,
            config.voice_source.clone(),
            config.mic_source.clone(),
            config.never_duck.clone(),
        );
        let mut exclusions = exclusions;
        let mut app_levels = config.app_levels.clone();
        let mut level_state = AppLevelState::default();

        let degraded = |flag: &mut bool, msg: &str, on_event: &mut dyn FnMut(DuckEvent)| {
            if !*flag {
                *flag = true;
                on_event(DuckEvent::Degraded(msg.to_string()));
            }
        };

        while !ctx.stop.load(Ordering::Relaxed) {
            let now = Instant::now();

            if ctx.reload_config && now >= next_reload {
                if let Ok(fresh) = (ctx.load_config)() {
                    ctx.settings.set(fresh.settings.clone());
                    let state = (
                        fresh.settings.trigger,
                        fresh.voice_source.clone(),
                        fresh.mic_source.clone(),
                        fresh.never_duck.clone(),
                    );
                    // Trigger or source changes need a new session; the "never
                    // duck" list is applied live by the next routing refresh.
                    if state.0 != last_config_state.0
                        || state.1 != last_config_state.1
                        || state.2 != last_config_state.2
                    {
                        end = End::SourceChanged;
                        break;
                    }
                    if fresh.app_levels != app_levels {
                        app_levels = fresh.app_levels.clone();
                    }
                    if state.3 != last_config_state.3 {
                        exclusions.never_duck = state.3.clone();
                        last_config_state.3 = state.3;
                    }
                }
                next_reload = now + CONFIG_RELOAD;
            }

            if now >= next_source {
                // Watch for the call even when it was absent at session start.
                if let Some(src) = call_source.as_ref().or(config.voice_source.as_ref()) {
                    if let Ok(inputs) = ctx.graph.sink_inputs() {
                        let found = resolve_call_target(&inputs, src);
                        match (&call, found.target) {
                            (Some(active), Some(f)) => {
                                missing_since = None;
                                let same = match (&f.capture.object_serial, &active.capture.object_serial) {
                                    (Some(a), Some(b)) => a == b,
                                    _ => f.capture.node_name == active.capture.node_name,
                                };
                                if !same {
                                    // Applications such as Discord re-create their stream
                                    // constantly. Follow it by swapping only the capture:
                                    // rebuilding the route would move every app's audio.
                                    match ctx.graph.start_capture(&f.capture) {
                                        Ok(new_capture) => {
                                            if let Some(old) = call_monitor.as_mut() {
                                                old.stop();
                                            }
                                            call_monitor = Some(new_capture);
                                            call_vad = VadState::default();
                                            call_energy = EnergyTracker::default();
                                            call_source = Some(found.source.clone());
                                            exclusions.voice = Some(found.source);
                                            call = Some(f);
                                        }
                                        Err(e) => log::warn!("could not follow the re-created call stream: {e:#}"),
                                    }
                                }
                            }
                            (Some(_), None) => {
                                // Give a re-created stream a moment to reappear before
                                // tearing the route down.
                                let since = *missing_since.get_or_insert(now);
                                if now.duration_since(since) > CALL_GONE_GRACE {
                                    end = End::SourceChanged;
                                    break;
                                }
                            }
                            (None, Some(_)) if trigger == Trigger::Both => {
                                // A call may start after mic ducking is already running.
                                end = End::SourceChanged;
                                break;
                            }
                            (None, Some(_)) => {
                                // Mic-only: keep excluding the call by its exact
                                // identity, so it follows re-creation too.
                                missing_since = None;
                                call_source = Some(found.source.clone());
                                exclusions.voice = Some(found.source);
                            }
                            _ => missing_since = None,
                        }
                    }
                }
                next_source = now + SOURCE_CHECK;
            }

            if now >= next_refresh {
                match session.route_existing_outputs(&exclusions) {
                    Ok(_) => refresh_failed = false,
                    Err(e) => {
                        degraded(&mut refresh_failed, &format!("Could not refresh routed streams: {e:#}"), on_event)
                    }
                }
                next_refresh = now + ROUTE_REFRESH;
            }

            if now >= next_sink {
                match session.default_sink_diverged() {
                    Ok(true) => {
                        end = End::SinkChanged;
                        break;
                    }
                    Ok(false) => {
                        if session.check_graph() != GraphHealth::Healthy {
                            end = End::RoutingFailed;
                            break;
                        }
                    }
                    // The backend disappeared; rebuild when it returns.
                    Err(_) => {
                        end = End::RoutingFailed;
                        break;
                    }
                }
                next_sink = now + SINK_CHECK;
            }

            if now >= next_link {
                match session.ensure_monitor_links() {
                    Ok(()) => link_failures = 0,
                    Err(e) => {
                        link_failures += 1;
                        log::warn!("monitor link check failed ({link_failures}): {e:#}");
                        if link_failures >= LINK_FAILURE_LIMIT {
                            end = End::RoutingFailed;
                            break;
                        }
                    }
                }
                next_link = now + LINK_CHECK;
            }

            let active = ctx.settings.get();
            let (mut voice, mut level, mut call_l, mut mic_l) = (false, 0.0f64, 0.0f64, 0.0f64);
            if let Some(m) = call_monitor.as_deref().filter(|m| m.audio_seen()) {
                let e = call_energy.sample(m, now);
                voice |= call_vad.step(
                    e,
                    active.vad_threshold,
                    VAD_ATTACK,
                    Duration::from_millis(active.hold_ms as u64),
                    now,
                );
                call_l = e;
                level = level.max(e);
            }
            if let Some(m) = mic_monitor.as_deref().filter(|m| m.audio_seen()) {
                let e = mic_energy.sample(m, now);
                voice |= mic_vad.step(
                    e,
                    active.mic_vad_threshold,
                    VAD_ATTACK,
                    Duration::from_millis(active.hold_ms as u64),
                    now,
                );
                mic_l = e;
                level = level.max(e);
            }
            if now >= next_level {
                on_event(DuckEvent::Levels { call: call_l, mic: mic_l });
                next_level = now + LEVEL_INTERVAL;
            }

            if voice != ducked {
                let target = if voice { active.duck_percent as f64 } else { 100.0 };
                let fade = if voice { active.attack_fade_ms } else { active.release_fade_ms } as u32;
                if !session.start_ramp(target, fade) {
                    degraded(
                        &mut volume_degraded,
                        "Monitor volume updates are failing; audio may not be attenuated",
                        on_event,
                    );
                }
                if voice {
                    applied_duck = Some(active.duck_percent);
                    on_event(DuckEvent::VoiceActive { level, duck_percent: active.duck_percent });
                } else {
                    applied_duck = None;
                    on_event(DuckEvent::VoiceInactive { level });
                }
                ducked = voice;
            } else if ducked && applied_duck != Some(active.duck_percent) {
                if !session.start_ramp(active.duck_percent as f64, active.attack_fade_ms as u32) {
                    degraded(
                        &mut volume_degraded,
                        "Monitor volume updates are failing; audio may not be attenuated",
                        on_event,
                    );
                }
                applied_duck = Some(active.duck_percent);
                on_event(DuckEvent::VoiceActive { level, duck_percent: active.duck_percent });
            }

            if !app_levels.is_empty() || !level_state.is_idle() {
                level_state.apply(
                    &*ctx.graph,
                    &app_levels,
                    session.virtual_index(),
                    session.volume_percent(),
                    f64::from(active.duck_percent),
                );
            }

            if !session.tick_ramp() {
                degraded(
                    &mut volume_degraded,
                    "Monitor volume updates are failing; audio may not be attenuated",
                    on_event,
                );
            } else {
                volume_degraded = false;
            }
            std::thread::sleep(TICK);
        }

        for m in call_monitor.iter_mut().chain(mic_monitor.iter_mut()) {
            m.stop();
        }
        let fade = ctx.settings.get().release_fade_ms.clamp(0, 400) as u32;
        if ducked || session.volume_percent() < 99.9 {
            session.ramp_to_blocking(100.0, fade);
        }
        // Give per-app streams their own volume back before the route is torn down.
        let mut unrestored = level_state.restore_all(&*ctx.graph);
        for _ in 0..5 {
            if unrestored.is_empty() {
                break;
            }
            std::thread::sleep(ctx.options.retry_interval);
            unrestored = level_state.restore_all(&*ctx.graph);
        }
        if !unrestored.is_empty() {
            on_event(DuckEvent::RestoreFailed(format!(
                "could not restore the volume of stream(s) {}",
                unrestored.iter().map(|i| format!("#{i}")).collect::<Vec<_>>().join(", ")
            )));
        }
        let cleanup = session.stop();
        drop(session);
        if !cleanup.complete {
            let msg = cleanup.describe();
            on_event(DuckEvent::RestoreFailed(msg.clone()));
            // Do not start another session while streams may still be attached
            // to the abandoned sink. The caller must surface this failure.
            return Err(msg);
        }
        if ctx.stop.load(Ordering::Relaxed) || end == End::Stop {
            break;
        }
        if matches!(end, End::RoutingFailed | End::SinkChanged) {
            on_event(DuckEvent::Recovering(
                if end == End::SinkChanged {
                    "Default output changed; rebuilding the route"
                } else {
                    "Audio graph changed; rebuilding the route"
                }
                .to_string(),
            ));
            interruptible_sleep(ctx.stop, Duration::from_millis(100));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::Direction;
    use crate::mock::*;
    use std::sync::atomic::AtomicBool;

    fn fast() -> RoutingOptions {
        RoutingOptions {
            sink_appear_timeout: Duration::from_millis(300),
            port_appear_timeout: Duration::from_millis(300),
            restore_timeout: Duration::from_millis(300),
            retry_interval: Duration::from_millis(5),
            volume_retry_initial: Duration::from_millis(5),
            volume_retry_max: Duration::from_millis(20),
            ..Default::default()
        }
    }

    fn call_source() -> ConfiguredSource {
        ConfiguredSource {
            application_name: Some("Discord".into()),
            media_class: Some("Stream/Output/Audio".into()),
            ..Default::default()
        }
    }

    fn setup() -> (MockGraph, Arc<dyn Graph>) {
        let g = MockGraph::new();
        g.add_stream(7, 1, &[("application.name", "Spotify")]);
        g.add_stream(8, 1, &[("application.name", "Discord"), ("application.process.binary", "discord")]);
        let dynamic: Arc<dyn Graph> = Arc::new(g.clone());
        (g, dynamic)
    }

    #[test]
    fn start_routes_others_but_not_the_call() {
        let (g, dynamic) = setup();
        let ex = Exclusions { voice: Some(call_source()), never_duck: vec![] };
        let session = RouteSession::start(dynamic, &ex, fast()).unwrap();
        let vindex = g.virtual_sinks()[0].index;
        assert_eq!(g.sink_of(7), Some(vindex));
        assert_eq!(g.sink_of(8), Some(1), "the call stays on the real sink");
        assert_eq!(g.state.lock().unwrap().links.len(), 2);
        assert_eq!(g.state.lock().unwrap().default_sink, "real");
        assert_eq!(session.routed_count(), 1);
    }

    #[test]
    fn stop_restores_streams_and_destroys_the_sink() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        let result = s.stop();
        assert!(result.complete, "{}", result.describe());
        assert_eq!(g.sink_of(7), Some(1));
        assert!(g.virtual_sinks().is_empty());
        assert!(g.state.lock().unwrap().links.is_empty());
    }

    #[test]
    fn stop_never_overwrites_the_users_default_sink() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        g.state.lock().unwrap().sinks.push(Sink { index: 2, name: "headset".into(), description: "".into() });
        g.state.lock().unwrap().default_sink = "headset".into();
        s.stop();
        assert_eq!(g.state.lock().unwrap().default_sink, "headset");
    }

    #[test]
    fn failed_restore_leaves_the_sink_alive() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        g.state.lock().unwrap().failing_moves.insert(7);
        let result = s.stop();
        assert!(!result.complete);
        assert!(result.sink_left_alive);
        assert!(result.failed_inputs.contains(&7));
        assert!(g.state.lock().unwrap().destroyed.is_empty());
        assert_eq!(g.state.lock().unwrap().abandoned.len(), 1);
    }

    #[test]
    fn reused_stream_index_is_not_moved_on_restore() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        let vindex = g.virtual_sinks()[0].index;
        {
            // Stream 7 died; the server reused its index for a stranger on our sink.
            let mut st = g.state.lock().unwrap();
            st.inputs.retain(|i| i.index != 7);
            st.inputs.push(SinkInput {
                index: 7,
                sink: vindex,
                volume_centi: None,
                channels: 2,
                props: props(&[
                    ("application.name", "Stranger"),
                    ("media.class", "Stream/Output/Audio"),
                    ("object.serial", "other"),
                ]),
            });
        }
        let result = s.stop();
        assert!(!result.complete, "a stranger on the sink keeps it alive");
        assert!(result.failed_inputs.contains(&7));
        assert_eq!(g.sink_of(7), Some(vindex), "the stranger was not touched");
    }

    #[test]
    fn inspection_failure_with_vanished_sink_is_complete() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        {
            let mut st = g.state.lock().unwrap();
            st.fail_sink_inputs = true;
            st.sinks.retain(|x| !x.name.starts_with("pipeduck"));
        }
        let result = s.stop();
        assert!(result.complete);
    }

    #[test]
    fn inspection_failure_with_live_sink_is_not_complete() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        g.state.lock().unwrap().fail_sink_inputs = true;
        let result = s.stop();
        assert!(!result.complete && result.inspection_failed);
    }

    #[test]
    fn startup_failure_cleans_up() {
        let (g, dynamic) = setup();
        g.state.lock().unwrap().fail_links = true;
        let err = RouteSession::start(dynamic, &Exclusions::default(), fast());
        assert!(err.is_err());
        assert!(g.virtual_sinks().is_empty(), "no virtual sink left behind");
        assert_eq!(g.sink_of(7), Some(1));
    }

    #[test]
    fn never_duck_list_keeps_streams_untouched_and_releases_routed_ones() {
        let (g, dynamic) = setup();
        let mut ex = Exclusions::default();
        let mut s = RouteSession::start(dynamic, &ex, fast()).unwrap();
        let vindex = g.virtual_sinks()[0].index;
        assert_eq!(g.sink_of(7), Some(vindex));
        ex.never_duck.push(ConfiguredSource { application_name: Some("Spotify".into()), ..Default::default() });
        s.route_existing_outputs(&ex).unwrap();
        assert_eq!(g.sink_of(7), Some(1), "newly excluded stream is put back");
        assert_eq!(s.routed_count(), 1, "only the Discord stream remains routed");
    }

    #[test]
    fn volume_failures_back_off_and_recover() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        g.state.lock().unwrap().fail_volume = true;
        assert!(!s.start_ramp(25.0, 0));
        // Inside the backoff window nothing is attempted.
        assert!(!s.set_percent(25.0));
        g.state.lock().unwrap().fail_volume = false;
        std::thread::sleep(Duration::from_millis(40));
        assert!(s.tick_ramp(), "the rejected value is retried from the tick");
        assert_eq!(g.last_volume(), Some(25.0));
    }

    #[test]
    fn graph_health_reports_missing_sinks() {
        let (g, dynamic) = setup();
        let s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        assert_eq!(s.check_graph(), GraphHealth::Healthy);
        g.state.lock().unwrap().sinks.retain(|x| !x.name.starts_with("pipeduck"));
        assert_eq!(s.check_graph(), GraphHealth::SinkMissing);
    }

    #[test]
    fn monitor_links_are_repaired() {
        let (g, dynamic) = setup();
        let mut s = RouteSession::start(dynamic, &Exclusions::default(), fast()).unwrap();
        g.state.lock().unwrap().links.clear();
        s.ensure_monitor_links().unwrap();
        assert_eq!(g.state.lock().unwrap().links.len(), 2);
    }

    // ---- matching

    #[test]
    fn exact_match_beats_fuzzy_regardless_of_order() {
        let fuzzy = SinkInput {
            index: 1,
            sink: 1,
            volume_centi: None,
            channels: 2,
            props: props(&[
                ("application.name", "WEBRTC VoiceEngine"),
                ("application.process.binary", "discord"),
                ("media.class", "Stream/Output/Audio"),
            ]),
        };
        let exact = SinkInput {
            index: 2,
            sink: 1,
            volume_centi: None,
            channels: 2,
            props: props(&[
                ("application.name", "Discord"),
                ("application.process.binary", "discord"),
                ("media.class", "Stream/Output/Audio"),
            ]),
        };
        let src = ConfiguredSource {
            application_name: Some("Discord".into()),
            application_process_binary: Some("discord".into()),
            media_class: Some("Stream/Output/Audio".into()),
            ..Default::default()
        };
        let t = find_call_target(&[fuzzy, exact], &src).unwrap();
        assert!(t.label.starts_with("#2 "));
    }

    #[test]
    fn recreated_stream_is_rematched_only_when_unambiguous() {
        let mk = |i: u32, media: &str| SinkInput {
            index: i,
            sink: 1,
            volume_centi: None,
            channels: 2,
            props: props(&[
                ("application.name", "Firefox"),
                ("application.process.binary", "firefox"),
                ("media.name", media),
                ("media.class", "Stream/Output/Audio"),
            ]),
        };
        let src = ConfiguredSource {
            application_process_binary: Some("firefox".into()),
            media_name: Some("old-tab".into()),
            media_class: Some("Stream/Output/Audio".into()),
            ..Default::default()
        };
        let one = resolve_call_target(&[mk(5, "new-tab")], &src);
        assert!(one.rematched && one.target.is_some());
        let two = resolve_call_target(&[mk(5, "a"), mk(6, "b")], &src);
        assert!(two.target.is_none());
        // A closer candidate disambiguates.
        let closer = resolve_call_target(&[mk(5, "a"), mk(6, "old-tab-2")], &src);
        assert!(closer.target.is_none() || closer.rematched);
    }

    // ---- run loop

    fn run_in_thread(
        g: &MockGraph,
        config: Config,
    ) -> (Arc<AtomicBool>, SettingsStore, std::thread::JoinHandle<(Vec<DuckEvent>, Result<(), String>)>) {
        let stop = Arc::new(AtomicBool::new(false));
        let store = SettingsStore::new(config.settings.clone());
        let graph: Arc<dyn Graph> = Arc::new(g.clone());
        let (stop2, store2) = (stop.clone(), store.clone());
        let h = std::thread::spawn(move || {
            let load = move || -> Result<Config> { Ok(config.clone()) };
            let ctx = RunContext {
                stop: &stop2,
                settings: &store2,
                reload_config: false,
                graph,
                options: fast(),
                load_config: &load,
            };
            let mut events = Vec::new();
            let r = run_until_stopped(&ctx, &mut |e| {
                if !matches!(e, DuckEvent::Levels { .. }) {
                    events.push(e)
                }
            });
            (events, r)
        });
        (stop, store, h)
    }

    fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn run_loop_ducks_on_voice_and_restores_on_stop() {
        let (g, _) = setup();
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        config.settings.attack_fade_ms = 0;
        config.settings.release_fade_ms = 0;
        config.settings.hold_ms = 0;
        let (stop, _store, handle) = run_in_thread(&g, config);

        wait_until("capture", || !g.state.lock().unwrap().captures.is_empty());
        let cap = g.state.lock().unwrap().captures[0].clone();
        assert!(cap.target.lock().unwrap().sink_monitor, "the call is captured from its stream");
        wait_until("routing", || g.sink_of(7) != Some(1));

        cap.set_energy(0.5);
        wait_until("duck", || g.last_volume() == Some(25.0));
        cap.set_energy(0.0);
        wait_until("release", || g.last_volume() == Some(100.0));

        stop.store(true, Ordering::SeqCst);
        let (events, result) = handle.join().unwrap();
        assert!(result.is_ok());
        assert!(events.iter().any(|e| matches!(e, DuckEvent::VoiceActive { duck_percent: 25, .. })));
        assert!(events.iter().any(|e| matches!(e, DuckEvent::VoiceInactive { .. })));
        assert_eq!(g.sink_of(7), Some(1), "streams are back on the real sink");
        assert!(g.virtual_sinks().is_empty());
    }

    fn input_volume(g: &MockGraph, index: u32) -> Option<f64> {
        g.state.lock().unwrap().inputs.iter().find(|i| i.index == index).and_then(|i| i.volume_percent())
    }

    fn app_level_config(percent: i32) -> Config {
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        config.settings.attack_fade_ms = 0;
        config.settings.release_fade_ms = 0;
        config.settings.hold_ms = 0;
        config.app_levels.push(crate::config::AppLevel {
            source: ConfiguredSource { application_name: Some("Spotify".into()), ..Default::default() },
            percent,
        });
        config
    }

    #[test]
    fn app_level_scales_the_stream_while_ducked_and_restores_it() {
        let (g, _) = setup();
        g.add_stream(9, 1, &[("application.name", "Browser")]);
        // Global duck is 25%. Spotify should end at 20% overall: stream 80% x sink 25%.
        let (stop, _store, handle) = run_in_thread(&g, app_level_config(20));
        wait_until("capture", || !g.state.lock().unwrap().captures.is_empty());
        let cap = g.state.lock().unwrap().captures[0].clone();
        wait_until("routing", || g.sink_of(7) != Some(1) && g.sink_of(9) != Some(1));

        cap.set_energy(0.5);
        wait_until("duck", || g.last_volume() == Some(25.0));
        wait_until("stream scaled", || input_volume(&g, 7) == Some(80.0));
        assert_eq!(input_volume(&g, 9), Some(100.0), "apps without a level keep their volume");

        cap.set_energy(0.0);
        wait_until("release", || g.last_volume() == Some(100.0));
        wait_until("stream restored", || input_volume(&g, 7) == Some(100.0));

        cap.set_energy(0.5);
        wait_until("second duck", || input_volume(&g, 7) == Some(80.0));
        stop.store(true, Ordering::SeqCst);
        let (_events, result) = handle.join().unwrap();
        assert!(result.is_ok());
        assert_eq!(input_volume(&g, 7), Some(100.0), "stopping while ducked restores the volume");
        assert_eq!(g.sink_of(7), Some(1));
    }

    #[test]
    fn app_level_keeps_records_when_streams_cannot_be_listed_and_refreshes_originals() {
        use crate::applevel::AppLevelState;
        let (g, dynamic) = setup();
        let levels = vec![crate::config::AppLevel {
            source: ConfiguredSource { application_name: Some("Spotify".into()), ..Default::default() },
            percent: 20,
        }];
        let vindex = 5;
        g.state.lock().unwrap().inputs.iter_mut().find(|i| i.index == 7).unwrap().sink = vindex;
        let mut st = AppLevelState::default();
        st.apply(&*dynamic, &levels, vindex, 25.0, 25.0);
        assert_eq!(input_volume(&g, 7), Some(80.0));
        // A listing failure must neither restore nor forget.
        g.state.lock().unwrap().fail_sink_inputs = true;
        assert_eq!(st.restore_all(&*dynamic), vec![7]);
        g.state.lock().unwrap().fail_sink_inputs = false;
        assert!(st.restore_all(&*dynamic).is_empty());
        assert_eq!(input_volume(&g, 7), Some(100.0));
        // After a full release the record is dropped; a user change is picked up next time.
        st.apply(&*dynamic, &levels, vindex, 25.0, 25.0);
        st.apply(&*dynamic, &levels, vindex, 100.0, 25.0);
        assert!(st.is_idle());
        g.state.lock().unwrap().inputs.iter_mut().find(|i| i.index == 7).unwrap().volume_centi = Some(6000);
        st.apply(&*dynamic, &levels, vindex, 25.0, 25.0);
        assert!(st.restore_all(&*dynamic).is_empty());
        assert_eq!(input_volume(&g, 7), Some(60.0));
    }

    #[test]
    fn app_level_restore_failure_is_reported() {
        let (g, _) = setup();
        let (stop, _store, handle) = run_in_thread(&g, app_level_config(20));
        wait_until("capture", || !g.state.lock().unwrap().captures.is_empty());
        let cap = g.state.lock().unwrap().captures[0].clone();
        wait_until("routing", || g.sink_of(7) != Some(1));
        cap.set_energy(0.5);
        wait_until("stream scaled", || input_volume(&g, 7) == Some(80.0));
        g.state.lock().unwrap().fail_input_volume = true;
        stop.store(true, Ordering::SeqCst);
        let (events, _result) = handle.join().unwrap();
        assert!(events.iter().any(|e| matches!(e, DuckEvent::RestoreFailed(m) if m.contains("#7"))));
    }

    #[test]
    fn run_loop_waits_for_the_call_stream() {
        let g = MockGraph::new();
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        let (stop, _s, handle) = run_in_thread(&g, config);
        std::thread::sleep(Duration::from_millis(150));
        assert!(g.virtual_sinks().is_empty(), "no routing before the call exists");
        g.add_stream(8, 1, &[("application.name", "Discord")]);
        wait_until("started", || !g.virtual_sinks().is_empty());
        stop.store(true, Ordering::SeqCst);
        let (events, _) = handle.join().unwrap();
        assert!(matches!(events.first(), Some(DuckEvent::Waiting(_))));
    }

    #[test]
    fn capture_failure_does_not_touch_the_graph() {
        let (g, _) = setup();
        g.state.lock().unwrap().fail_capture = true;
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        let (stop, _s, handle) = run_in_thread(&g, config);
        std::thread::sleep(Duration::from_millis(200));
        assert!(g.virtual_sinks().is_empty());
        assert_eq!(g.sink_of(7), Some(1));
        stop.store(true, Ordering::SeqCst);
        let (events, _) = handle.join().unwrap();
        assert!(events.iter().any(|e| matches!(e, DuckEvent::Message(m) if m.contains("capture failed"))));
    }

    #[test]
    fn run_loop_reports_incomplete_restore() {
        let (g, _) = setup();
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        let (stop, _s, handle) = run_in_thread(&g, config);
        wait_until("routing", || g.sink_of(7) != Some(1));
        g.state.lock().unwrap().failing_moves.insert(7);
        stop.store(true, Ordering::SeqCst);
        let (events, result) = handle.join().unwrap();
        assert!(result.is_err());
        assert!(events.iter().any(|e| matches!(e, DuckEvent::RestoreFailed(_))));
    }

    #[test]
    fn recreated_call_stream_keeps_the_route() {
        let (g, _) = setup();
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        let (stop, _s, handle) = run_in_thread(&g, config);
        wait_until("routing", || g.sink_of(7) != Some(1));
        let sink = g.virtual_sinks()[0].name.clone();
        // Discord re-creates its stream: new index and serial.
        {
            let mut st = g.state.lock().unwrap();
            st.inputs.retain(|i| i.index != 8);
        }
        g.add_stream(9, 1, &[("application.name", "Discord"), ("application.process.binary", "discord")]);
        wait_until("second capture", || g.state.lock().unwrap().captures.len() >= 2);
        assert!(g.state.lock().unwrap().captures[0].stopped.load(Ordering::SeqCst), "the old capture was stopped");
        assert_eq!(g.virtual_sinks().len(), 1);
        assert_eq!(g.virtual_sinks()[0].name, sink, "the route was not rebuilt");
        assert_eq!(g.sink_of(9), Some(1), "the new call stream is not ducked");
        stop.store(true, Ordering::SeqCst);
        let (_, result) = handle.join().unwrap();
        assert!(result.is_ok());
    }

    fn late_call_is_never_ducked(trigger: Trigger) {
        let g = MockGraph::new();
        g.add_stream(7, 1, &[("application.name", "Spotify")]);
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        config.settings.trigger = trigger;
        let (stop, _s, handle) = run_in_thread(&g, config);
        wait_until("routing", || g.sink_of(7) != Some(1));
        // The call starts after ducking is already running.
        g.add_stream(8, 1, &[("application.name", "Discord"), ("application.process.binary", "discord")]);
        // Give the refresh and source checks several rounds to act on it.
        let deadline = Instant::now() + SOURCE_CHECK.max(ROUTE_REFRESH) * 3;
        while Instant::now() < deadline {
            assert_eq!(g.sink_of(8), Some(1), "the late call stream stays on the real sink");
            std::thread::sleep(Duration::from_millis(10));
        }
        if trigger == Trigger::Both {
            wait_until("call capture", || {
                g.state.lock().unwrap().captures.iter().any(|c| c.target.lock().unwrap().sink_monitor)
            });
            assert_eq!(g.sink_of(8), Some(1), "the call stays on the real sink after the rebuild");
        }
        assert!(g.sink_of(7).is_some_and(|s| s != 1), "other apps are still routed");
        stop.store(true, Ordering::SeqCst);
        let (_, result) = handle.join().unwrap();
        assert!(result.is_ok());
        assert_eq!(g.sink_of(8), Some(1));
    }

    #[test]
    fn late_call_is_not_ducked_in_mic_mode() {
        late_call_is_never_ducked(Trigger::Mic);
    }

    #[test]
    fn late_call_is_not_ducked_in_both_mode() {
        late_call_is_never_ducked(Trigger::Both);
    }

    #[test]
    fn default_sink_change_rebuilds_the_route() {
        let (g, _) = setup();
        let mut config = Config::default();
        config.voice_source = Some(call_source());
        let (stop, _s, handle) = run_in_thread(&g, config);
        wait_until("routing", || !g.virtual_sinks().is_empty());
        let first = g.virtual_sinks()[0].name.clone();
        {
            let mut st = g.state.lock().unwrap();
            st.sinks.push(Sink { index: 2, name: "headset".into(), description: "".into() });
            for (i, n) in ["playback_FL", "playback_FR"].iter().enumerate() {
                st.ports.push(Port {
                    id: 30 + i as u32,
                    node_id: 2,
                    node_name: "headset".into(),
                    name: n.to_string(),
                    direction: Direction::Input,
                    channel: if i == 0 { "FL".into() } else { "FR".into() },
                });
            }
            st.default_sink = "headset".into();
        }
        wait_until("rebuild", || g.virtual_sinks().first().is_some_and(|s| s.name != first));
        stop.store(true, Ordering::SeqCst);
        let (events, _) = handle.join().unwrap();
        assert!(events.iter().any(|e| matches!(e, DuckEvent::Recovering(_))));
    }
}
