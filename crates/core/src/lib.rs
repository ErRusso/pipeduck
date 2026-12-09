//! PipeDuck core: everything that does not touch the audio server directly.
//!
//! The audio server is reached through the [`graph::Graph`] trait, so the whole
//! ducking engine (routing, restore safety, recovery) is testable with a mock.

pub mod config;
pub mod engine;
pub mod graph;
pub mod identity;
pub mod live;
#[cfg(test)]
pub mod mock;
pub mod paths;
pub mod ramp;
pub mod routing;
pub mod vad;

pub use config::{Config, ConfiguredMic, ConfiguredSource, Profile, Trigger};
pub use identity::AudioIdentity;
