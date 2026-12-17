//! In-memory audio graph for tests, with failure injection.

use crate::graph::*;
use crate::identity::Props;
use crate::vad::EnergySource;
use anyhow::{anyhow, bail, Result};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub struct State {
    pub sinks: Vec<Sink>,
    pub sources: Vec<Source>,
    pub inputs: Vec<SinkInput>,
    pub ports: Vec<Port>,
    pub links: Vec<Link>,
    pub default_sink: String,
    pub default_source: String,
    pub volumes: Vec<(String, f64)>,
    pub next_id: u32,
    /// Streams whose moves fail.
    pub failing_moves: HashSet<u32>,
    pub fail_sink_inputs: bool,
    pub fail_volume: bool,
    pub fail_input_volume: bool,
    pub fail_links: bool,
    pub fail_capture: bool,
    pub captures: Vec<Arc<CaptureCell>>,
    pub destroyed: Vec<String>,
    pub abandoned: Vec<String>,
}

#[derive(Default)]
pub struct CaptureCell {
    pub frames: AtomicU64,
    pub energy_bits: AtomicU64,
    pub stopped: std::sync::atomic::AtomicBool,
    pub target: Mutex<CaptureTarget>,
}

impl CaptureCell {
    pub fn set_energy(&self, e: f64) {
        self.energy_bits.store(e.to_bits(), Ordering::SeqCst);
        self.frames.fetch_add(1, Ordering::SeqCst);
    }
}

struct MockCapture(Arc<CaptureCell>);
impl EnergySource for MockCapture {
    fn frames(&self) -> u64 {
        self.0.frames.load(Ordering::SeqCst)
    }
    fn energy(&self) -> f64 {
        f64::from_bits(self.0.energy_bits.load(Ordering::SeqCst))
    }
}
impl Capture for MockCapture {
    fn audio_seen(&self) -> bool {
        self.0.frames.load(Ordering::SeqCst) > 0
    }
    fn stop(&mut self) {
        self.0.stopped.store(true, Ordering::SeqCst);
    }
}

struct MockSink {
    name: String,
    state: Arc<Mutex<State>>,
}
impl VirtualSink for MockSink {
    fn name(&self) -> &str {
        &self.name
    }
    fn destroy(&mut self) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        s.sinks.retain(|x| x.name != self.name);
        s.ports.retain(|p| p.node_name != self.name);
        // Streams still attached would be orphaned.
        s.destroyed.push(self.name.clone());
        Ok(())
    }
    fn abandon(&mut self) {
        self.state.lock().unwrap().abandoned.push(self.name.clone());
    }
}

#[derive(Clone)]
pub struct MockGraph {
    pub state: Arc<Mutex<State>>,
}

pub fn props(pairs: &[(&str, &str)]) -> Props {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

impl MockGraph {
    pub fn new() -> Self {
        let mut s =
            State { next_id: 100, default_sink: "real".into(), default_source: "mic0".into(), ..Default::default() };
        s.sinks.push(Sink { index: 1, name: "real".into(), description: "Speakers".into() });
        for (i, (name, ch)) in [("playback_FL", "FL"), ("playback_FR", "FR")].iter().enumerate() {
            s.ports.push(Port {
                id: 10 + i as u32,
                node_id: 1,
                node_name: "real".into(),
                name: name.to_string(),
                direction: Direction::Input,
                channel: ch.to_string(),
            });
        }
        s.sources.push(Source {
            index: 50,
            name: "mic0".into(),
            description: "Microphone".into(),
            is_monitor: false,
            props: props(&[("node.name", "mic0")]),
        });
        Self { state: Arc::new(Mutex::new(s)) }
    }

    pub fn add_stream(&self, index: u32, sink: u32, pairs: &[(&str, &str)]) {
        let mut p = props(pairs);
        p.entry("media.class".into()).or_insert_with(|| "Stream/Output/Audio".into());
        p.entry("object.serial".into()).or_insert_with(|| format!("serial-{index}"));
        self.state.lock().unwrap().inputs.push(SinkInput {
            index,
            sink,
            props: p,
            volume_centi: Some(10000),
            channels: 2,
        });
    }

    pub fn sink_of(&self, index: u32) -> Option<u32> {
        self.state.lock().unwrap().inputs.iter().find(|i| i.index == index).map(|i| i.sink)
    }

    pub fn last_volume(&self) -> Option<f64> {
        self.state.lock().unwrap().volumes.last().map(|v| v.1)
    }

    pub fn virtual_sinks(&self) -> Vec<Sink> {
        self.state.lock().unwrap().sinks.iter().filter(|s| s.name.starts_with("pipeduck")).cloned().collect()
    }
}

impl Graph for MockGraph {
    fn revision(&self) -> u64 {
        0
    }
    fn default_sink(&self) -> Result<String> {
        Ok(self.state.lock().unwrap().default_sink.clone())
    }
    fn default_source(&self) -> Result<String> {
        Ok(self.state.lock().unwrap().default_source.clone())
    }
    fn sinks(&self) -> Result<Vec<Sink>> {
        Ok(self.state.lock().unwrap().sinks.clone())
    }
    fn sources(&self) -> Result<Vec<Source>> {
        Ok(self.state.lock().unwrap().sources.clone())
    }
    fn sink_inputs(&self) -> Result<Vec<SinkInput>> {
        let s = self.state.lock().unwrap();
        if s.fail_sink_inputs {
            bail!("simulated sink-input failure");
        }
        Ok(s.inputs.clone())
    }
    fn set_default_sink(&self, name: &str) -> Result<()> {
        self.state.lock().unwrap().default_sink = name.to_string();
        Ok(())
    }
    fn move_sink_input(&self, input: u32, sink_name: &str) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.failing_moves.contains(&input) {
            bail!("simulated move failure");
        }
        let sink = s
            .sinks
            .iter()
            .find(|x| x.name == sink_name)
            .map(|x| x.index)
            .ok_or_else(|| anyhow!("no sink {sink_name}"))?;
        if let Some(i) = s.inputs.iter_mut().find(|i| i.index == input) {
            i.sink = sink;
        }
        Ok(())
    }
    fn move_sink_input_to_index(&self, input: u32, sink_index: u32) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.failing_moves.contains(&input) {
            bail!("simulated move failure");
        }
        if !s.sinks.iter().any(|x| x.index == sink_index) {
            bail!("no sink #{sink_index}");
        }
        if let Some(i) = s.inputs.iter_mut().find(|i| i.index == input) {
            i.sink = sink_index;
        }
        Ok(())
    }
    fn set_source_volume(&self, source_name: &str, percent: f64) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.fail_volume {
            bail!("simulated volume failure");
        }
        s.volumes.push((source_name.to_string(), percent));
        Ok(())
    }
    fn set_sink_input_volume(&self, input: u32, _channels: u8, percent: f64) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.fail_input_volume {
            bail!("simulated input volume failure");
        }
        let Some(i) = s.inputs.iter_mut().find(|i| i.index == input) else { bail!("no sink input #{input}") };
        i.volume_centi = Some((percent * 100.0).round() as u32);
        Ok(())
    }
    fn ports(&self) -> Result<Vec<Port>> {
        Ok(self.state.lock().unwrap().ports.clone())
    }
    fn links(&self) -> Result<Vec<Link>> {
        Ok(self.state.lock().unwrap().links.clone())
    }
    fn create_link(&self, output_port: u32, input_port: u32) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.fail_links {
            bail!("simulated link failure");
        }
        s.next_id += 1;
        let id = s.next_id;
        s.links.push(Link { id, output_port, input_port });
        Ok(())
    }
    fn remove_link(&self, link: u32) -> Result<()> {
        self.state.lock().unwrap().links.retain(|l| l.id != link);
        Ok(())
    }
    fn create_virtual_sink(&self, name: &str) -> Result<Box<dyn VirtualSink>> {
        let mut s = self.state.lock().unwrap();
        s.next_id += 3;
        let index = s.next_id;
        s.sinks.push(Sink { index, name: name.into(), description: "PipeDuck".into() });
        for (i, (pn, ch)) in [("monitor_FL", "FL"), ("monitor_FR", "FR")].iter().enumerate() {
            let id = s.next_id * 10 + i as u32;
            s.ports.push(Port {
                id,
                node_id: index,
                node_name: name.into(),
                name: pn.to_string(),
                direction: Direction::Output,
                channel: ch.to_string(),
            });
        }
        drop(s);
        Ok(Box::new(MockSink { name: name.into(), state: self.state.clone() }))
    }
    fn start_capture(&self, target: &CaptureTarget) -> Result<Box<dyn Capture>> {
        let mut s = self.state.lock().unwrap();
        if s.fail_capture {
            bail!("simulated capture failure");
        }
        let cell = Arc::new(CaptureCell::default());
        *cell.target.lock().unwrap() = target.clone();
        s.captures.push(cell.clone());
        Ok(Box::new(MockCapture(cell)))
    }
}
