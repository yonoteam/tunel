//! The control plane: everything on the server that knows about resident
//! models. The tunnel is a dumb secure pipe; this is what it connects to.

pub mod adapter;
pub mod app;
pub mod approval;
pub mod browse;
pub mod claude_native;
pub mod daemon;
pub mod exchange;
pub mod finished_children;
pub mod found;
pub mod grant;
pub mod harness_probe;
pub mod launch_models;
pub mod launcher;
pub mod lifecycle;
pub mod lockfile;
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
