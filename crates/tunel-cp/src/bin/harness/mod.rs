//! The seam between the link and the harness behind it.
//!
//! The shim's job splits in two. One half is the link: a socket to the control
//! plane, a bounded spool, a redial and a settle. None of that has an opinion
//! about what a harness is. The other half is the harness itself: how it is
//! started, what its stdout means, and what bytes a message from the operator
//! has to become before it will read them.
//!
//! Those two halves used to be one file, and the harness half had leaked into
//! places that read as link code — the link held the harness's `ChildStdin`
//! and each connection's reader thread encoded the harness's stdin format
//! directly. The cost of that shape is silent: a second harness handed those
//! bytes receives a record it has no idea what to do with and says nothing
//! about it.
//!
//! **Two traits rather than one**, because a single object cannot serve both
//! sides. The reader thread that hands the harness what the operator sent is
//! spawned inside the link, once per connection, and lives as long as that
//! connection does — while the main loop is parked in a blocking read of the
//! harness's output. A shared borrow from a reader thread, concurrent with the
//! main loop's exclusive one, is not expressible on one object, and a
//! cross-thread shared call needs `Sync` and not merely `Send`.

mod bounded_lines;
mod child_group;
pub mod claude;
pub mod codex;
mod input;
pub mod root_client;

use std::sync::Arc;
use tunel_cp::adapter::{CpToShim, ShimToCp};

/// The exit code reported for a harness that could not be executed at all.
/// The shell's convention for "command not found", which is the overwhelmingly
/// likely cause: a harness binary that does not resolve in the unit's own PATH.
pub const HARNESS_NOT_RUNNABLE: i32 = 127;

/// The half the link hands to every reader thread it spawns.
///
/// This is the typed successor of the `ChildStdin` the link used to hold, not
/// its deletion: the link must have something durable and shareable to give
/// each new connection's reader, and a connection can be made and remade for
/// the whole life of the resident.
pub trait HarnessSink: Send + Sync {
    /// Hand the harness something the operator sent. The harness owns the
    /// encoding: the link never writes a harness's wire format.
    ///
    /// A failure here is reported and not fatal. The harness is a process that
    /// may have already ended, and the shim's exit is what tears the unit
    /// down — so a write that fails must not be allowed to do it early.
    fn deliver(&self, msg: &CpToShim) -> anyhow::Result<()>;
}

/// The half the main loop keeps. Blocks on the harness's output.
pub trait HarnessSource: Send {
    /// The next thing the control plane should hear, or `None` at end of
    /// stream.
    ///
    /// **One line of harness output may produce more than one message** —
    /// Claude's `system`/`init` line is both the news that a session exists
    /// and a record the transcript wants verbatim — so an implementation holds
    /// an internal queue and the mapping is deliberately not one to one.
    fn next_message(&mut self) -> Option<ShimToCp>;
    /// Wait for the harness process and report its exit code.
    fn wait(&mut self) -> i32;
}

/// A harness that started: the two halves of it, already wired to the process.
pub struct Started {
    pub sink: Arc<dyn HarnessSink>,
    pub source: Box<dyn HarnessSource>,
}

/// Everything a harness needs to start.
///
/// The first prompt is written by the harness module rather than by the
/// caller: it goes to the harness's stdin, and that is harness wire format
/// like any other.
pub struct StartArgs {
    pub model_id: String,
    pub dir: std::path::PathBuf,
    pub harness_bin: String,
    /// Whether this resident's detected installed harness version passed the
    /// no-turn compatibility gate for the private MCP relay.
    pub mcp_enabled: bool,
    /// Whether an exact, separately version-gated Claude transcript echo may
    /// be treated as coordinator-message acceptance. This is not implied by
    /// `mcp_enabled`: transport availability does not measure the reaction.
    pub claude_correlated_echo_acceptance_enabled: bool,
    pub prompt: Option<String>,
    pub resume: Option<String>,
    pub allowed_tools: Option<String>,
    /// Which model the harness is to run, where the operator has chosen one.
    ///
    /// **Not `model_id`, which is this resident.** This is the AI model behind
    /// it, in the harness's own vocabulary and unmapped, exactly as the control
    /// plane stored it.
    ///
    /// `None` is not a default to fill in: it means nobody has chosen, and the
    /// harness's own configuration decides — which is the operator's decision
    /// too, made somewhere this process cannot see. A name invented here would
    /// override it silently.
    ///
    /// It arrives on argv rather than as a first message because a relaunch has
    /// no session to send a message into, and because a switch injected as a
    /// message would appear in the transcript the operator reads on every
    /// pick-up.
    pub harness_model: Option<String>,
    /// Who serves the model, where it is not the harness's own account.
    /// `None` is the harness's own configuration. Only a Codex resident is
    /// ever launched with one: the control plane refuses any other pairing.
    pub provider: Option<proto::harness::Provider>,
    /// Compiled authority identity handed through argv by the control plane.
    /// An older launcher leaves both absent, which remains unknown rather
    /// than receiving a revision invented by the shim.
    pub authority_generation: Option<String>,
    pub authority_revision: Option<String>,
}

/// A harness that did not start, and the account of it the resident's own
/// trace should carry.
///
/// The records are the whole point. A harness that cannot be executed would
/// otherwise leave its model sitting on the activity map as `starting` with
/// nothing anywhere saying why — so the reason goes where the phone reads it,
/// before this process ends. They are empty when the failure happened after
/// the harness was already running and speaking for itself.
pub struct StartFailure {
    pub records: Vec<ShimToCp>,
    pub error: anyhow::Error,
}
