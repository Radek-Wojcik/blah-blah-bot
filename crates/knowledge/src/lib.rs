//! Project knowledge base, application side.
//!
//! One folder per project under `<local data>/knowledge/<cycle_id>/`, never in the recordings
//! folder (which a cloud client may synchronise). The worker alone writes the index
//! (`kb.sqlite`); this side keeps the list of sources and controls the worker processes.

pub mod brief;
pub mod meetings;
pub mod paths;
pub mod runner;
pub mod sources;
pub mod state;
