//! The control plane: the server side that launches, tracks and stops resident
//! models. The tunnel daemon carries frames between the devices and this
//! crate and makes no decisions about residents.

pub mod adapter;
pub mod app;
pub mod approval;
pub mod browse;
pub mod claude_native;
pub mod daemon;
pub mod diagnostics;
pub mod exchange;
pub mod finished_children;
pub mod found;
pub mod grant;
pub mod harness_probe;
pub mod launch_models;
pub mod launcher;
pub mod lifecycle;
pub mod lockfile;
pub mod logging;
pub mod mcp;
pub mod message_journal;
pub mod native;
pub mod ollama;
pub mod pending;
pub mod preview;
pub mod read;
pub mod registry;
pub mod resident_slice;
pub mod resolve_paths;
pub mod retirement;
pub mod sandbox_policy;
pub mod spawn;
pub mod spool;
pub mod store;
#[cfg(feature = "testing")]
pub mod testing;
pub mod trace_images;
pub mod usage;
pub mod write;
