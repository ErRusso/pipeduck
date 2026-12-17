//! The seam between the ducking engine and the audio server.
//!
//! The real implementation lives in `pipeduck-audio` (PipeWire registry and
//! streams, libpulse for stream moves). Tests use an in-memory mock, which is
//! what makes the restore-safety and recovery logic verifiable.

use crate::identity::{AudioIdentity, Props};
use crate::vad::EnergySource;
use anyhow::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sink {
    pub index: u32,
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub index: u32,
    pub name: String,
    pub description: String,
    pub is_monitor: bool,
    pub props: Props,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinkInput {
    pub index: u32,
    pub sink: u32,
    pub props: Props,
    /// The stream's own volume as a percentage (average over channels), if known.
    /// Stored as hundredths of a percent so the type stays `Eq`.
    pub volume_centi: Option<u32>,
    pub channels: u8,
}

impl SinkInput {
    pub fn identity(&self) -> AudioIdentity {
        AudioIdentity::from_props(&self.props)
    }
    pub fn volume_percent(&self) -> Option<f64> {
        self.volume_centi.map(|v| f64::from(v) / 100.0)
    }
    pub fn serial(&self) -> Option<&str> {
        self.props.get("object.serial").map(String::as_str).filter(|s| !s.is_empty())
    }
    pub fn node_name(&self) -> Option<&str> {
        self.props.get("node.name").map(String::as_str).filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub id: u32,
    pub node_id: u32,
    pub node_name: String,
    pub name: String,
    pub direction: Direction,
    pub channel: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub id: u32,
    pub output_port: u32,
    pub input_port: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureTarget {
    pub label: String,
    pub node_name: Option<String>,
    pub object_serial: Option<String>,
    /// Capture what a playback stream/sink plays (its monitor) instead of a source.
    pub sink_monitor: bool,
}

pub trait Capture: EnergySource + Send {
    fn audio_seen(&self) -> bool;
    fn stop(&mut self);
}

pub trait VirtualSink: Send {
    fn name(&self) -> &str;
    /// Removes the sink from the graph.
    fn destroy(&mut self) -> Result<()>;
    /// Keeps the sink alive for as long as the process runs. Used when streams
    /// could not be moved off it: terminating the sink would cut their audio.
    fn abandon(&mut self);
}

pub trait Graph: Send + Sync {
    /// Increases whenever the cached view of the graph changes.
    fn revision(&self) -> u64;
    fn default_sink(&self) -> Result<String>;
    fn default_source(&self) -> Result<String>;
    fn sinks(&self) -> Result<Vec<Sink>>;
    fn sources(&self) -> Result<Vec<Source>>;
    fn sink_inputs(&self) -> Result<Vec<SinkInput>>;
    fn set_default_sink(&self, name: &str) -> Result<()>;
    fn move_sink_input(&self, input: u32, sink_name: &str) -> Result<()>;
    fn move_sink_input_to_index(&self, input: u32, sink_index: u32) -> Result<()>;
    /// Sets the volume of a source (here: a virtual sink's monitor).
    fn set_source_volume(&self, source_name: &str, percent: f64) -> Result<()>;
    /// Sets one playback stream's own volume (all channels the same).
    fn set_sink_input_volume(&self, input: u32, channels: u8, percent: f64) -> Result<()>;

    fn ports(&self) -> Result<Vec<Port>>;
    fn links(&self) -> Result<Vec<Link>>;
    fn create_link(&self, output_port: u32, input_port: u32) -> Result<()>;
    fn remove_link(&self, link: u32) -> Result<()>;

    fn create_virtual_sink(&self, name: &str) -> Result<Box<dyn VirtualSink>>;
    fn start_capture(&self, target: &CaptureTarget) -> Result<Box<dyn Capture>>;
}

pub fn sink_by_name(graph: &dyn Graph, name: &str) -> Result<Option<Sink>> {
    Ok(graph.sinks()?.into_iter().find(|s| s.name == name))
}
