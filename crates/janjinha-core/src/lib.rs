//! Janjinha's decision logic, kept free of GStreamer, iroh and egui so it
//! can be tested on any machine.
//!
//! Functions that depend on time take the current instant as a `now`
//! argument instead of reading the clock, so tests can replay minutes of
//! signals deterministically in microseconds.

pub mod codec;
pub mod delivery;
pub mod forwarding;
pub mod keyframe;
pub mod lag;
pub mod network;
pub mod playback;
pub mod preset;
pub mod probe;
pub mod quality;
pub mod route;
pub mod simulcast;
