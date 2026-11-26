//! The interface between the link and the harness behind it.
//!
//! The shim has two halves. The link half holds a socket to the control plane,
//! a bounded spool, redial and settle logic, and none of it depends on which
//! harness runs. The harness half starts the harness, interprets its stdout,
//! and encodes each operator message into the bytes the harness reads on
//! stdin.
//!
//! The link never encodes a harness's stdin format. When link code wrote one
//! harness's format directly, a second harness given those bytes received a
//! record it could not interpret and reported nothing.
//!
//! **Two traits rather than one**, because one object cannot serve both sides.
//! The link spawns a reader thread per connection, which delivers what the
//! operator sent and lives as long as that connection. Meanwhile the main loop
//! holds an exclusive borrow while blocked reading the harness's output. A
//! shared borrow from the reader thread concurrent with the main loop's
//! exclusive one cannot be expressed on one object, and a cross-thread shared
//! call needs `Sync`, not only `Send`.

mod bounded_lines;
mod child_group;
pub mod claude;
pub mod codex;
mod input;
pub mod root_client;

use std::sync::Arc;
use tunel_cp::adapter::{CpToShim, ShimToCp};

/// The exit code reported for a harness that could not be executed at all.
/// It is the shell's code for "command not found", the most likely cause: a
/// harness binary that does not resolve in the unit's own PATH.
pub const HARNESS_NOT_RUNNABLE: i32 = 127;

/// The half the link hands to every reader thread it spawns.
///
/// The link keeps it for the whole life of the resident, because a connection
/// can be made again at any time and each new connection's reader needs a
/// shared handle to the harness's input.
pub trait HarnessSink: Send + Sync {
    /// Delivers a message from the operator to the harness. The implementation
    /// encodes it; the link never writes a harness's wire format.
    ///
    /// A failure is reported and is not fatal. The harness process may already
    /// have ended, and the shim's exit is what stops the unit, so a failed
    /// write must not end the shim early.
    fn deliver(&self, msg: &CpToShim) -> anyhow::Result<()>;
}

/// The half the main loop keeps. It blocks reading the harness's output.
pub trait HarnessSource: Send {
    /// Returns the next message for the control plane, or `None` at end of
    /// stream.
    ///
    /// **One line of harness output may produce more than one message.**
    /// Claude's `system`/`init` line both announces the session and is stored
    /// verbatim as a trace record. An implementation therefore holds an
    /// internal queue, and lines do not map one to one onto messages.
    fn next_message(&mut self) -> Option<ShimToCp>;
    fn wait(&mut self) -> i32;
}

/// The two halves of a started harness, already connected to its process.
pub struct Started {
    pub sink: Arc<dyn HarnessSink>,
    pub source: Box<dyn HarnessSource>,
}

/// Everything a harness needs to start.
///
/// The harness module writes the first prompt, not the caller, because it
/// goes to the harness's stdin in the harness's wire format.
pub struct StartArgs {
    pub model_id: String,
    pub dir: std::path::PathBuf,
    pub harness_bin: String,
    /// Whether this resident's detected installed harness version passed the
    /// no-turn compatibility gate for the private MCP relay.
    pub mcp_enabled: bool,
    /// Whether an exact Claude transcript echo, gated on its own version
    /// check, counts as acceptance of a coordinator message. The flag `mcp_enabled`
    /// does not imply it: relay availability does not show how the harness
    /// reacts to a message.
    pub claude_correlated_echo_acceptance_enabled: bool,
    pub prompt: Option<String>,
    pub resume: Option<String>,
    pub allowed_tools: Option<String>,
    /// The model the harness runs, when the operator has chosen one.
    ///
    /// **Not `model_id`, which identifies this resident.** This is the AI
    /// model, in the harness's own vocabulary, unmapped and exactly as the
    /// control plane stored it.
    ///
    /// A `None` value is not a default to fill in. It means no model was chosen, so
    /// the harness's own configuration selects one, and that configuration is
    /// the operator's choice in a file this process does not read. A name
    /// supplied here would override it without notice.
    ///
    /// It is passed on argv rather than as a first message because a relaunch
    /// has no session to send a message into, and because a switch sent as a
    /// message would appear in the transcript the operator reads on every
    /// pick-up.
    pub harness_model: Option<String>,
    /// The service that serves the model when it is not the harness's own
    /// account. A `None` value means the harness's own configuration. Only a Codex
    /// resident is launched with a provider: the control plane refuses any
    /// other pairing.
    pub provider: Option<proto::harness::Provider>,
    /// The compiled authority identity the control plane passes on argv. An
    /// older launcher passes neither field, and the shim leaves both unknown
    /// rather than inventing a revision.
    pub authority_generation: Option<String>,
    pub authority_revision: Option<String>,
}

/// A harness that did not start, with the records the resident's own trace
/// carries about the failure.
///
/// Without the records, a harness that cannot be executed leaves its resident
/// `starting` on the activity map with no reason shown anywhere. The records
/// put the reason in the trace the phone reads before this process ends. They
/// are empty when the failure happened after the harness was already running
/// and writing its own output.
pub struct StartFailure {
    pub records: Vec<ShimToCp>,
    pub error: anyhow::Error,
}
