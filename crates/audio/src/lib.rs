//! PipeDuck audio backend: PipeWire for the graph and capture streams,
//! libpulse (via pipewire-pulse) for stream moves, defaults and volume.

pub mod capture;
pub mod pulse;
pub mod pw;

use anyhow::Result;
use pipeduck_core::graph::*;
use std::sync::Arc;

pub struct Backend {
    pw: Arc<pw::PwGraph>,
    pulse: Arc<pulse::Pulse>,
}

impl Backend {
    /// Connects both halves. Fails only if neither server can be reached; each
    /// half reconnects on its own afterwards.
    pub fn connect() -> Result<Arc<Backend>> {
        let pw = pw::PwGraph::new();
        let pulse = pulse::Pulse::new();
        if !pw.connected() && !pulse.available() {
            anyhow::bail!("could not reach PipeWire or its PulseAudio server; is PipeWire running?");
        }
        Ok(Arc::new(Backend { pw, pulse }))
    }
}

impl Graph for Backend {
    fn revision(&self) -> u64 {
        self.pw.revision() + self.pulse.revision()
    }
    fn default_sink(&self) -> Result<String> {
        self.pulse.default_sink()
    }
    fn default_source(&self) -> Result<String> {
        self.pulse.default_source()
    }
    fn sinks(&self) -> Result<Vec<Sink>> {
        self.pulse.sinks()
    }
    fn sources(&self) -> Result<Vec<Source>> {
        self.pulse.sources()
    }
    fn sink_inputs(&self) -> Result<Vec<SinkInput>> {
        self.pulse.sink_inputs()
    }
    fn set_default_sink(&self, name: &str) -> Result<()> {
        self.pulse.set_default_sink(name)
    }
    fn move_sink_input(&self, input: u32, sink_name: &str) -> Result<()> {
        self.pulse.move_sink_input(input, sink_name)
    }
    fn move_sink_input_to_index(&self, input: u32, sink_index: u32) -> Result<()> {
        self.pulse.move_sink_input_to_index(input, sink_index)
    }
    fn set_source_volume(&self, source_name: &str, percent: f64) -> Result<()> {
        self.pulse.set_source_volume(source_name, percent)
    }
    fn set_sink_input_volume(&self, input: u32, channels: u8, percent: f64) -> Result<()> {
        self.pulse.set_sink_input_volume(input, channels, percent)
    }
    fn ports(&self) -> Result<Vec<Port>> {
        self.pw.ports()
    }
    fn links(&self) -> Result<Vec<Link>> {
        self.pw.links()
    }
    fn create_link(&self, output_port: u32, input_port: u32) -> Result<()> {
        self.pw.create_link(output_port, input_port)
    }
    fn remove_link(&self, link: u32) -> Result<()> {
        self.pw.remove_link(link)
    }
    fn create_virtual_sink(&self, name: &str) -> Result<Box<dyn VirtualSink>> {
        self.pw.create_virtual_sink(name)
    }
    fn start_capture(&self, target: &CaptureTarget) -> Result<Box<dyn Capture>> {
        capture::start(target)
    }
}
