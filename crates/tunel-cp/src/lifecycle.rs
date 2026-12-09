//! The resident lifecycle: the states a session can be in, the events that move
//! it between them, and the actions each state permits.
//!
//! The module is pure: it uses no registry, no locks and no launcher. A caller
//! passes an event it observed, and the functions return what the event means.
//! A refusal is therefore a returned value, not an ordering of calls: `verdict`
//! can require a liveness check but never substitutes for one, so a handler
//! cannot return before making the check the verdict asked for.

use crate::launcher::Liveness;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResidentState {
    /// A launch is in flight and the harness has sent no message yet.
    Starting,
    /// The harness has sent a message.
    Running,
    /// A handoff's kill is in flight and unconfirmed. It is separate from
    /// `HandedOff` because only a completed handoff passes the transcript to a
    /// terminal. An abandoned handoff passes it to nobody, and the record must
    /// leave this state on a later event.
    HandingOff,
    /// A handoff completed. A terminal may hold the transcript. Only a check
    /// for a process using the session can establish that, so the state itself
    /// refuses nothing.
    HandedOff,
    /// The launcher positively confirmed the unit down.
    Stopped,
    /// A grant reconfiguration is in progress. Generic lifecycle events cannot
    /// settle either the old generation or the replacement.
    Reconfiguring,
    /// The shim is gone and the launcher does not confirm the unit dead. It is
    /// distinct from `Stopped` because `Stopped` authorizes resume and
    /// irreversible removal, and neither is safe while a harness may still be
    /// writing to the transcript.
    Unreachable,
}

impl ResidentState {
    pub const ALL: [Self; 7] = [
        Self::Starting,
        Self::Running,
        Self::HandingOff,
        Self::HandedOff,
        Self::Stopped,
        Self::Reconfiguring,
        Self::Unreachable,
    ];
    /// The wire word the phone displays. It is written out here so an internal
    /// rename of a variant cannot change it.
    pub fn as_wire(&self) -> &'static str {
        match self {
            ResidentState::Starting => "starting",
            ResidentState::Running => "running",
            ResidentState::HandingOff => "handing-off",
            ResidentState::HandedOff => "handed-off",
            ResidentState::Stopped => "stopped",
            ResidentState::Reconfiguring => "reconfiguring",
            ResidentState::Unreachable => "unreachable",
        }
    }
}

/// Something a caller observed or did. It is never a target state: the caller
/// reports the event and [`next`] returns the transition, so no call site can
/// write a state the table forbids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    DiskEmergency,
    DiskEmergencyStopConfirmed,
    Launched,
    /// Any message from the harness other than the shim's own `Hello`.
    HarnessSpoke,
    /// A handoff wrote its intent to the registry before its kill.
    HandoffDeclared,
    /// An interrupt wrote its relaunch intent to the registry before its kill.
    RestartDeclared,
    /// The launcher positively reported the unit gone after a kill.
    KillConfirmed,
    /// The launcher could not confirm a kill.
    KillFailed,
    /// The harness reported its own clean exit.
    ///
    /// The caller read a message the harness sent and ran no launcher probe.
    /// That distinguishes it from `ShimLost`, which carries a probe's result,
    /// and from `KillConfirmed`, which follows an ordered kill.
    HarnessExited,
    /// A connection claimed a model the control plane could not verify, and
    /// the caller has already confirmed the record's unit gone. The event
    /// carries no liveness because the caller may raise it only after that
    /// check.
    ConnectionRefused,
    /// A shim connection ended. The liveness is the launcher's probe result
    /// taken after the close.
    ShimLost {
        liveness: Liveness,
    },
    /// A record stayed in `Starting` past the startup deadline.
    StartupDeadlinePassed {
        liveness: Liveness,
    },
    /// A reconciliation pass probed the unit. The caller must have confirmed
    /// that no shim is connected before raising this: a message on a
    /// connected shim is stronger evidence and is raised as `HarnessSpoke`.
    Swept {
        liveness: Liveness,
    },
    /// Raised only for a unit the caller has already confirmed gone, and only
    /// when the service manager's journal reports the ceiling kill. It is a
    /// narrower claim than `Swept { Gone }` about the same probe, and the
    /// caller raises it instead of `Swept { Gone }`.
    KilledAtLimit,
    /// A signed or otherwise authorized write-grant operation was durably
    /// recorded against this running owner.
    ReconfigurationDeclared,
    /// The durable grant store accepted registration evidence for either the
    /// desired policy or a proven rollback policy.
    ReconfigurationRegistered,
    /// The durable grant store positively established that no generation for
    /// this operation remains running.
    ReconfigurationGone,
}

/// What an event means for a record. A `Stay` is not an error: most events
/// do not apply to most states, and returning `Stay` for them keeps the table
/// total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    To(ResidentState, Option<&'static str>),
    /// The record is already in the destination state but has no reason, and
    /// this event supplies one.
    ///
    /// It writes the reason and nothing else: no state, no new `state_since`,
    /// no mark. Each omission is required. The `state_since` field is the
    /// generation check every probe outside the registry lock compares against, so moving
    /// it would invalidate readings taken about a record that did not change.
    /// A mark appends a line to the conversation, so queuing one would record
    /// a second ending for a resident that ended once.
    ///
    /// For those two reasons it is not equivalent to
    /// `To(same_state, Some(reason))`, although the two look equivalent.
    Explain(&'static str),
    Stay,
}

/// The reasons shown on the activity map beside a state the operator did not
/// choose. They are defined here rather than at the call sites, so one state
/// cannot get two captions depending on which sweep moved it.
///
/// Each is a caption under a resident's name: it says what happened in a few
/// words and not how the control plane detected it. A caption for a state in
/// which the process may still be alive says so, because that decides the
/// operator's next action.
const REASON_KILL_FAILED: &str = "Handoff failed — may still be running";
const REASON_UNREACHABLE: &str = "Lost contact — may still be running";
const REASON_NEVER_ARRIVED: &str = "Never started";
const REASON_NEVER_ARRIVED_UNKNOWN: &str = "Never started";
const REASON_SWEPT_GONE: &str = "Ended unexpectedly";
const REASON_SWEPT_ALIVE: &str = "Still running";
const REASON_HANDOFF_ABANDONED: &str = "Handoff unconfirmed — stopped";
/// It describes the unit, not the work: the model did not stop on its own, the
/// unit was stopped. The resident cannot report it, because the shim runs
/// inside the same cgroup and is killed with the rest of the unit. The control
/// plane writes it, and it is the only account the operator receives.
const REASON_MEMORY_LIMIT: &str = "stopped at a memory limit";
pub const REASON_DISK_EMERGENCY: &str =
    "Tunel stopped this resident because a writable filesystem reached its emergency reserve.";
/// The only account the operator receives of a refused connection: the unit
/// ended before the control plane verified which model the connection belonged
/// to, so none of its messages were accepted.
const REASON_CONNECTION_REFUSED: &str = "Ended before it could be verified";

/// Every reason above, in declaration order. The app holds a sentence for
/// each, and its test compares that table against this list through a file
/// generated from it, so a reason added here without words in the app fails
/// there rather than reaching a device as raw prose.
pub const ROW_REASONS: &[&str] = &[
    REASON_KILL_FAILED,
    REASON_UNREACHABLE,
    REASON_NEVER_ARRIVED,
    REASON_NEVER_ARRIVED_UNKNOWN,
    REASON_SWEPT_GONE,
    REASON_SWEPT_ALIVE,
    REASON_HANDOFF_ABANDONED,
    REASON_MEMORY_LIMIT,
    REASON_DISK_EMERGENCY,
    REASON_CONNECTION_REFUSED,
];

/// The transition table, total over state and event.
///
/// Every inner match is exhaustive over `ResidentState` with no wildcard arm,
/// so a new state is a compile error here rather than a silent `Stay`. A
/// wildcard would let a new state reach `Stopped` through `KillConfirmed` or
/// `Running` through `HarnessSpoke` without an explicit decision.
pub fn next(from: ResidentState, ev: &Event) -> Step {
    use Event as E;
    use ResidentState as S;
    match ev {
        // A harness message proves the process is alive and overrides any
        // recorded reason for another state, with one exception.
        //
        // The state `HandingOff` is a declared kill not yet confirmed, so a
        // message in that window comes from the process the kill targets. Staying cannot
        // leave the record stuck, because every exit from `HandingOff` has its
        // own event: `KillConfirmed`, `KillFailed`, or a sweep that probes the
        // unit. Moving to `Running` instead would drop the `handed-off` word
        // the operator was shown, and the session would end up recorded as
        // stopped when it was handed to a terminal.
        //
        // The other down states move to `Running`, for a different reason:
        // `ConnectionRefused` reaches `Stopped` with no kill at all, raised
        // when the peer of a healthy shim could not be read, and the shim's
        // reconnect (every `RECONNECT_INTERVAL` in `tunel-resident`) is the
        // only way back for such a record. A `Stay` there would hold a live
        // resident at `stopped`, which authorizes an irreversible `forget`.
        // This table does not receive the connection a message arrived on, so
        // it cannot stop a dead process's buffered message from undoing a
        // stop. The registration-time rule in `Cp::promote_if_fresh` does.
        E::HarnessSpoke => match from {
            S::Running | S::HandingOff | S::Reconfiguring => Step::Stay,
            S::Starting | S::HandedOff | S::Stopped | S::Unreachable => Step::To(S::Running, None),
        },
        // Raised only for a record `verdict` permitted, so only the down states
        // can legitimately receive it.
        E::Launched => match from {
            S::HandedOff | S::Stopped => Step::To(S::Starting, None),
            S::Starting | S::Running | S::HandingOff | S::Unreachable | S::Reconfiguring => {
                Step::Stay
            }
        },
        E::HandoffDeclared => match from {
            S::Starting | S::Running => Step::To(S::HandingOff, None),
            S::HandingOff | S::HandedOff | S::Stopped | S::Unreachable | S::Reconfiguring => {
                Step::Stay
            }
        },
        E::RestartDeclared => match from {
            S::Running => Step::To(S::Starting, None),
            S::Starting
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => Step::Stay,
        },
        E::KillConfirmed => match from {
            S::HandingOff => Step::To(S::HandedOff, None),
            S::Stopped => Step::Stay,
            S::Starting | S::Running | S::HandedOff | S::Unreachable => Step::To(S::Stopped, None),
            S::Reconfiguring => Step::To(S::Stopped, None),
        },
        E::DiskEmergency => Step::Explain(REASON_DISK_EMERGENCY),
        E::DiskEmergencyStopConfirmed => match from {
            S::Stopped => Step::Explain(REASON_DISK_EMERGENCY),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Unreachable
            | S::Reconfiguring => Step::To(S::Stopped, Some(REASON_DISK_EMERGENCY)),
        },
        // An unconfirmed kill cannot justify a down state. Only a declared
        // handoff has a state to undo. Every other caller left the record
        // unchanged before the kill and has nothing to restore.
        E::KillFailed => match from {
            S::HandingOff => Step::To(S::Running, Some(REASON_KILL_FAILED)),
            S::Starting
            | S::Running
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => Step::Stay,
        },
        // The harness's own report of a clean exit is direct evidence that it
        // ended, and needs no launcher probe.
        //
        // The three `Stay`s on live states are deliberate. A `Starting` record
        // may be a replacement whose predecessor is the one exiting, so moving
        // it would mark the replacement launch stopped. The two handoff states
        // record a requested transfer whose kill is what makes the harness
        // exit. Treating that exit as the session ending would replace
        // `handed-off`, the only word on the activity map that says why the
        // session is down, with `stopped`.
        //
        // A `Stopped` record stays so an exit is recorded once. The record is already in
        // the destination state. A new `state_since` would reset the age that
        // reconciliation measures from it, and a second mark would record an
        // ending the trace already holds.
        E::HarnessExited => match from {
            S::Running | S::Unreachable => Step::To(S::Stopped, None),
            S::Starting | S::HandingOff | S::HandedOff | S::Stopped | S::Reconfiguring => {
                Step::Stay
            }
        },
        // Only a launch still in flight can be ended by an unverified
        // connection. Every other state was reached by evidence about the
        // resident itself, which an unverified claim must not overwrite.
        E::ConnectionRefused => match from {
            S::Starting => Step::To(S::Stopped, Some(REASON_CONNECTION_REFUSED)),
            S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => Step::Stay,
        },
        // A `Starting` record may be a replacement launch whose predecessor's
        // connection is closing, and a shim is expected to end during a
        // handoff. Both settle on other events. A unit probed alive with its
        // shim gone may still reconnect, so it stays `Running` rather than
        // moving to `Unreachable`.
        E::ShimLost { liveness } => match from {
            S::Running => match liveness {
                Liveness::Gone => Step::To(S::Stopped, None),
                Liveness::Unknown(_) => Step::To(S::Unreachable, Some(REASON_UNREACHABLE)),
                Liveness::Alive => Step::Stay,
            },
            S::Starting
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => Step::Stay,
        },
        E::StartupDeadlinePassed { liveness } => match from {
            S::Starting => match liveness {
                Liveness::Gone => Step::To(S::Stopped, Some(REASON_NEVER_ARRIVED)),
                Liveness::Unknown(_) => {
                    Step::To(S::Unreachable, Some(REASON_NEVER_ARRIVED_UNKNOWN))
                }
                // A live unit that has sent nothing is not dead. Later sweeps
                // probe it again.
                Liveness::Alive => Step::Stay,
            },
            S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => Step::Stay,
        },
        // A ceiling kill is an ending with a known cause, so it says more than
        // `Swept { Gone }` about the same unit, but only for states in which
        // the resident was expected to be running. The two handoff states are
        // a session a terminal is taking over, not one the ceiling ended.
        //
        // From `Stopped` the arm moves no state, since it is the destination.
        // The ordinary path reaches `Stopped` with no reason, and this arm
        // exists for that case. A ceiling kill empties the cgroup the shim
        // runs in, so the connection closes and `ShimLost { Gone }` writes
        // `Stopped` with no reason at once, long before any sweep can ask the
        // service manager what happened. Answering `Stay` there left the
        // operator's row reading only that the session stopped: observed on
        // 7 September 2026, when a resident was killed at its memory ceiling
        // and the row gave no reason. The `Explain` step writes the reason onto
        // the record without queuing a second ending.
        E::KilledAtLimit => match from {
            S::Starting | S::Running | S::Unreachable => {
                Step::To(S::Stopped, Some(REASON_MEMORY_LIMIT))
            }
            S::Stopped => Step::Explain(REASON_MEMORY_LIMIT),
            S::HandingOff | S::HandedOff => Step::Stay,
            S::Reconfiguring => Step::To(S::Stopped, Some(REASON_MEMORY_LIMIT)),
        },
        E::ReconfigurationDeclared => match from {
            S::Running => Step::To(S::Reconfiguring, None),
            S::Reconfiguring => Step::Stay,
            S::Starting | S::HandingOff | S::HandedOff | S::Stopped | S::Unreachable => Step::Stay,
        },
        E::ReconfigurationRegistered => match from {
            S::Reconfiguring => Step::To(S::Running, None),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable => Step::Stay,
        },
        E::ReconfigurationGone => match from {
            S::Reconfiguring => Step::To(S::Stopped, None),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable => Step::Stay,
        },
        E::Swept { liveness } => match from {
            S::Reconfiguring => Step::Stay,
            // A probe result of `Unknown` never moves a record: a transient probe failure must
            // not move one back and forth into `Unreachable`, which
            // `ShimLost` reaches on a probe made when the connection closed.
            S::Starting | S::Running => match liveness {
                Liveness::Gone => Step::To(S::Stopped, Some(REASON_SWEPT_GONE)),
                Liveness::Alive | Liveness::Unknown(_) => Step::Stay,
            },
            S::HandingOff => match liveness {
                Liveness::Gone => Step::To(S::Stopped, Some(REASON_HANDOFF_ABANDONED)),
                Liveness::Alive => Step::To(S::Running, Some(REASON_SWEPT_ALIVE)),
                Liveness::Unknown(_) => Step::Stay,
            },
            S::HandedOff => Step::Stay,
            S::Stopped => match liveness {
                Liveness::Alive => Step::To(S::Running, Some(REASON_SWEPT_ALIVE)),
                Liveness::Gone | Liveness::Unknown(_) => Step::Stay,
            },
            S::Unreachable => match liveness {
                Liveness::Gone => Step::To(S::Stopped, Some(REASON_SWEPT_GONE)),
                Liveness::Alive => Step::To(S::Running, Some(REASON_SWEPT_ALIVE)),
                Liveness::Unknown(_) => Step::Stay,
            },
        },
    }
}

/// The `subtype` of the control-plane trace record that reports an event in a
/// session's life. The registry queues one per event until the daemon appends
/// the record to the trace.
///
/// Seven variants are queued by a *transition*, and [`mark`] is the total table
/// that selects them. The eighth, `Refused`, is not a transition and `mark`
/// never returns it: a command refused at the wire changes no state, and the
/// process that refused it queues the mark directly. It shares this enum and
/// its queue because everything else is shared: whichever process refused
/// queues it under the registry file lock, only the daemon appends it to the
/// trace, and the phone draws it as one more rule across the conversation. A
/// second queue would let a session's records reach the trace out of order.
///
/// **The words are snake_case, not the state vocabulary.**
/// The method `ResidentState::as_wire` produces kebab-case words for the activity map.
/// These are subtypes of the trace's `{"type":"tunel","subtype":…}` record
/// kind, whose namespace is snake_case and already holds `handed_off`,
/// `picked_up`, `approval_request` and `approval_resolved`. Writing a word from
/// the wrong vocabulary stores a subtype that no reader matches.
///
/// The variants `HandedOff` and `PickedUp` reuse the two subtypes that
/// already existed. A
/// second spelling of one concept would stay in stored traces permanently, and
/// every renderer and every agent reading a trace would have to accept both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    /// A relaunch was ordered for a session a terminal had been holding.
    PickedUp,
    /// A relaunch was ordered for a session that was down.
    Resumed,
    /// A relaunch of a running session was ordered, which interrupts it.
    Interrupted,
    /// A handoff's kill was confirmed: a terminal may now hold the transcript.
    HandedOff,
    /// The launcher positively confirmed the unit down.
    Stopped,
    /// The harness reported its own clean exit.
    Exited,
    /// The shim is gone and the launcher did not confirm the unit dead.
    Unreachable,
    /// A command aimed at this session was refused at the wire and not
    /// executed.
    ///
    /// Both fields are closed sets defined by `proto::link`, and they are all
    /// the record may contain. A parser's error message names the offending
    /// field, and for an unknown field that name is the sender's bytes
    /// verbatim. Storing such a message would put text chosen by a malformed
    /// frame into a durable trace the operator reads.
    ///
    /// It carries no sentence. The phone composes the text a person reads from
    /// these two words, as it does for the lifecycle marks' labels: the
    /// client's table fails to compile when a subtype has no entry, whereas
    /// server prose would be rendered unchecked.
    Refused {
        command: proto::link::RefusedCommand,
        because: proto::link::RefusalReason,
    },
}

impl MarkKind {
    /// The subtype the record carries. It is a method for the same reason as
    /// [`ResidentState::as_wire`]: the words are stored in a durable trace and
    /// read back months later, so a variant rename must not change them.
    ///
    /// It delegates to [`MarkDetail`] rather than matching a second time. The
    /// word and the fields sent with it are one decision (`refused` is the only
    /// subtype with fields), and a second match over the same eight variants
    /// could spell a subtype one way in the registry and another on the wire.
    pub fn as_subtype(&self) -> &'static str {
        self.detail().as_subtype()
    }

    pub fn detail(&self) -> MarkDetail {
        match *self {
            MarkKind::PickedUp => MarkDetail::PickedUp,
            MarkKind::Resumed => MarkDetail::Resumed,
            MarkKind::Interrupted => MarkDetail::Interrupted,
            MarkKind::HandedOff => MarkDetail::HandedOff,
            MarkKind::Stopped => MarkDetail::Stopped,
            MarkKind::Exited => MarkDetail::Exited,
            MarkKind::Unreachable => MarkDetail::Unreachable,
            MarkKind::Refused { command, because } => MarkDetail::Refused { command, because },
        }
    }
}

/// The record kind of the control plane's own trace records.
///
/// It is a type rather than a literal because readers dispatch on it: a record
/// written by the control plane travels in the same `trace` frame as the
/// harness's records, and `body.type == "tunel"` is the only field that tells
/// them apart. The approval card's subtypes use the same namespace. This type
/// declares the word, not the set of subtypes under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Tunel,
}

/// The subtype vocabulary as sent to a phone, with the fields each subtype may
/// carry.
///
/// It is separate from [`MarkKind`] because the two serialize differently.
/// The type `MarkKind` is what the **registry file** holds while a mark is
/// queued, and
/// serde writes its `Refused` variant as `{"refused":{…}}`, externally tagged,
/// because both processes read that file back as a Rust structure. This type
/// is what the **trace** holds: a flat `subtype` beside `type`, read by a
/// client that matches on the word. One type for both would force one shape
/// onto the other, and the phone has never received the registry's shape.
///
/// It is internally tagged on `subtype`, so `command` and `because` can appear
/// on `refused` and **nowhere else**. The two words are closed sets defined by
/// `proto::link`, and a lifecycle mark able to carry them could claim a
/// command was refused when none was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
pub enum MarkDetail {
    PickedUp,
    Resumed,
    Interrupted,
    HandedOff,
    Stopped,
    Exited,
    Unreachable,
    Refused {
        command: proto::link::RefusedCommand,
        because: proto::link::RefusalReason,
    },
}

impl MarkDetail {
    /// Every subtype word a mark can write to a trace, as a list a test can
    /// iterate.
    ///
    /// The phone mirrors these words in its own table, and this list lets a
    /// test compare the two instead of relying on a prose comment on each
    /// side. A ninth variant makes [`MarkDetail::as_subtype`] fail to compile
    /// until it has a word, so the variant cannot be added without visiting
    /// that match.
    pub const SUBTYPES: [&'static str; 8] = [
        "picked_up",
        "resumed",
        "interrupted",
        "handed_off",
        "stopped",
        "exited",
        "unreachable",
        "refused",
    ];

    /// Exhaustive with no catch-all arm, for the same reason as [`next`]: a
    /// subtype without a chosen spelling is a compile error here, rather than
    /// a variant name reaching the wire through a derive.
    pub fn as_subtype(&self) -> &'static str {
        match self {
            MarkDetail::PickedUp => "picked_up",
            MarkDetail::Resumed => "resumed",
            MarkDetail::Interrupted => "interrupted",
            MarkDetail::HandedOff => "handed_off",
            MarkDetail::Stopped => "stopped",
            MarkDetail::Exited => "exited",
            MarkDetail::Unreachable => "unreachable",
            MarkDetail::Refused { .. } => "refused",
        }
    }
}

/// The trace record body appended for one queued mark.
///
/// It is the control plane's entire lifecycle vocabulary as a phone receives
/// it, defined once. Each field exists because a construction site writes it,
/// and the type serializes to exactly those bytes, including which keys are
/// omitted, so moving a construction site onto it cannot change the protocol.
///
/// Two fields need care:
///
/// - **`state_since` is the time of the recorded event**, not the time the
///   record was written. The drain stamps the frame's own `ts` at drain time,
///   so a mark appended a minute, or a daemon restart, after the transition
///   would otherwise carry the wrong time although the queued mark held the
///   right one. It is not `last_trace_ts`, the time the resident last sent a
///   message, which a working resident keeps updating.
/// - **`reason` is a sentence this server wrote**, shown to a person
///   unchanged, and only on marks whose subtype does not state the cause. A
///   refusal never carries one: its content is the two machine words in
///   [`MarkDetail::Refused`], and the phone composes the sentence a person
///   reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkerBody {
    #[serde(rename = "type")]
    pub record: RecordKind,
    #[serde(flatten)]
    pub detail: MarkDetail,
    pub state_since: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl MarkerBody {
    pub fn of(mark: MarkKind, state_since: u64, reason: Option<String>) -> MarkerBody {
        MarkerBody {
            record: RecordKind::Tunel,
            detail: mark.detail(),
            state_since,
            reason,
        }
    }

    /// The body to put in a frame. Serialization cannot fail because every
    /// field is plain JSON data, and this one `expect` replaces one at each
    /// construction site.
    pub fn to_body(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("a marker body is plain JSON data")
    }
}

/// A mark, with a reason where the subtype alone does not state the cause.
/// Only one cell of [`mark`] sets a reason: a refused connection is the only
/// case in which the operator has no other source for what happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub kind: MarkKind,
    pub reason: Option<&'static str>,
}

impl Mark {
    const fn of(kind: MarkKind) -> Option<Mark> {
        Some(Mark { kind, reason: None })
    }

    const fn because(kind: MarkKind, reason: &'static str) -> Option<Mark> {
        Some(Mark {
            kind,
            reason: Some(reason),
        })
    }
}

/// The mark a transition queues for the trace, if any. Total over the whole
/// triple and **exhaustive with no catch-all arm**, so a new state or event
/// cannot be added without this failing to compile. A wildcard would let a new
/// transition queue no mark without anyone deciding so, leaving a gap in the
/// session's trace.
///
/// It is consulted only for a transition [`next`] already decided, so `to` is
/// what `next` returned. Where the destination distinguishes the mark (a lost
/// shim confirmed gone against one whose probe failed), it matches on `to`
/// rather than on the liveness again, so the two functions cannot disagree
/// about what a `Liveness` means. Where the origin distinguishes it (a
/// relaunch of a handed-off session against a stopped one), it matches on
/// `from`, because the destination is the same.
///
/// Four decisions in the table that are not obvious:
///
/// - **`HarnessSpoke` never queues a mark.** `Launched` queues the pick-up and
///   resume marks because it is the only transition that can tell a pick-up
///   from a fresh launch: by the time the harness sends a message the origin
///   state is gone, and `(Starting, HarnessSpoke, Running)` is the same in both
///   cases.
/// - **`Swept { Alive }` never queues a mark.** It corrects the control
///   plane's own record, and nothing happened to the session.
/// - **`HandoffDeclared` queues nothing**, because the mark is queued on
///   `KillConfirmed`. Marking at declaration would need a retraction on
///   `KillFailed`, and a trace has no retractions. A handoff whose CLI dies
///   after its kill is resolved by a sweep instead, and ends with
///   `Swept { Gone }`'s `stopped`, a later record that is still true and in
///   order.
/// - **`interrupted` stays after a failed interrupt.** `KillFailed` from
///   `Starting` is a `Stay`, so the mark remains although the interrupt did
///   not complete. These marks record what was *ordered*, not what was
///   observed, as `Launched`'s two do.
///
/// One case is deliberately left open. `(Stopped, Swept { Alive }, Running)`
/// and `(Stopped, HarnessSpoke, Running)` can follow a `stopped` mark already
/// in the trace, so the trace shows messages after a confirmed stop with no
/// record correcting it. No retraction is written. This is stated here so a
/// change to the table takes the case into account.
///
/// The `HarnessSpoke` case is narrow. The transition stays in the table
/// because `ConnectionRefused` reaches `Stopped` with no kill at all, so a
/// live shim's reconnect must be able to move the record back to `Running`.
/// A message a dead process had already buffered must not. The table does not
/// receive the connection a message arrived on, so `Cp::promote_if_fresh`
/// makes that distinction: inside the registry transaction it compares the
/// connection's registration time against the record's `state_since`. A
/// message reaching this arm from `Stopped` therefore comes from a connection
/// registered after the stop was written.
///
/// It never returns `MarkKind::Refused`. A refused command changes no state
/// and raises no event, so the table has no cell for it, and the refusing
/// process queues that mark itself. An arm returning one would make a
/// transition stand for a refusal.
pub fn mark(from: ResidentState, ev: &Event, to: ResidentState) -> Option<Mark> {
    use Event as E;
    use ResidentState as S;
    match ev {
        E::HarnessSpoke | E::DiskEmergency => None,
        E::Launched => match from {
            S::HandedOff => Mark::of(MarkKind::PickedUp),
            S::Stopped => Mark::of(MarkKind::Resumed),
            S::Starting | S::Running | S::HandingOff | S::Unreachable | S::Reconfiguring => None,
        },
        E::HandoffDeclared => None,
        E::RestartDeclared => match from {
            S::Running => Mark::of(MarkKind::Interrupted),
            S::Starting
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => None,
        },
        E::KillConfirmed | E::DiskEmergencyStopConfirmed => match to {
            S::HandedOff => Mark::of(MarkKind::HandedOff),
            S::Stopped => Mark::of(MarkKind::Stopped),
            S::Starting | S::Running | S::HandingOff | S::Unreachable | S::Reconfiguring => None,
        },
        E::KillFailed => None,
        E::HarnessExited => match to {
            S::Stopped => Mark::of(MarkKind::Exited),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Unreachable
            | S::Reconfiguring => None,
        },
        // The only mark carrying a reason. No other record explains it: no
        // state word says that a launch was stopped because its connection
        // could not be verified, rather than lost.
        E::ConnectionRefused => match to {
            S::Stopped => Mark::because(MarkKind::Stopped, REASON_CONNECTION_REFUSED),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Unreachable
            | S::Reconfiguring => None,
        },
        E::ShimLost { .. } => match to {
            S::Stopped => Mark::of(MarkKind::Stopped),
            S::Unreachable => Mark::of(MarkKind::Unreachable),
            S::Starting | S::Running | S::HandingOff | S::HandedOff | S::Reconfiguring => None,
        },
        E::StartupDeadlinePassed { .. } => match to {
            S::Stopped => Mark::of(MarkKind::Stopped),
            S::Unreachable => Mark::of(MarkKind::Unreachable),
            S::Starting | S::Running | S::HandingOff | S::HandedOff | S::Reconfiguring => None,
        },
        // A sweep result of `Gone` is the only one that reports something
        // about the session. The results `Alive` and `Unknown` correct the control plane's
        // own record and queue nothing.
        E::Swept { .. } => match to {
            S::Stopped => Mark::of(MarkKind::Stopped),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Unreachable
            | S::Reconfiguring => None,
        },
        // The same `stopped` mark as every other confirmed stop. The control
        // plane writes it because the shim cannot: the shim is inside the
        // killed cgroup. The mark has no reason of its own because `next`
        // already wrote one onto the record, and the queue uses the record's
        // reason when a mark has none, so the trace and the activity map show
        // the same sentence.
        E::KilledAtLimit => match to {
            S::Stopped => Mark::of(MarkKind::Stopped),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Unreachable
            | S::Reconfiguring => None,
        },
        E::ReconfigurationDeclared | E::ReconfigurationRegistered => None,
        // The grant store positively established that no generation of the
        // reconfigured resident remains running. That is a confirmed stop and
        // queues the same `stopped` mark as every other.
        E::ReconfigurationGone => match to {
            S::Stopped => Mark::of(MarkKind::Stopped),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Unreachable
            | S::Reconfiguring => None,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PickUp,
    Remove,
    Stop,
}

/// What the durable state permits. With `NeedsFreeSession` the durable state
/// decides only that the caller must check for a live harness process using
/// the session, never the answer itself. A handler cannot return before the
/// check, because the check is the value it received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    NeedsFreeSession,
    /// The word sent to the phone. Each word names exactly one state, so a
    /// refusal cannot contradict the state label beside it.
    Refused(&'static str),
}

pub fn verdict(state: ResidentState, act: Action) -> Verdict {
    use Action as A;
    use ResidentState as S;
    match (act, state) {
        // A stop is idempotent in the launcher, so a stale tap on a row that
        // has since stopped produces a kill that finds nothing, not a refusal.
        (A::Stop, _) => Verdict::Allowed,

        (A::PickUp, S::Starting) => Verdict::Refused("starting"),
        (A::PickUp, S::Running) => Verdict::Refused("already-running"),
        (A::PickUp, S::HandingOff) => Verdict::Refused("handing-off"),
        (A::PickUp, S::Unreachable) => Verdict::Refused("unreachable"),
        (A::PickUp, S::Reconfiguring) => Verdict::Refused("reconfiguring"),
        (A::PickUp, S::HandedOff | S::Stopped) => Verdict::NeedsFreeSession,

        (A::Remove, S::Starting) => Verdict::Refused("starting"),
        (A::Remove, S::Running) => Verdict::Refused("running"),
        (A::Remove, S::HandingOff) => Verdict::Refused("handing-off"),
        (A::Remove, S::Unreachable) => Verdict::Refused("unreachable"),
        (A::Remove, S::Reconfiguring) => Verdict::Refused("reconfiguring"),
        // Removal is irreversible, and an operator can run `claude --resume`
        // on a stopped session's transcript without the control plane being
        // told.
        (A::Remove, S::HandedOff | S::Stopped) => Verdict::NeedsFreeSession,
    }
}

#[cfg(test)]
mod tests;
