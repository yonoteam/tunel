//! The resident lifecycle: which states a session can be in, what moves it
//! between them, and what each state permits.
//!
//! Pure by construction — no registry, no locks, no launcher. A caller reports
//! what it observed and this says what that means. That separation is what
//! keeps a refusal from being expressed as call ordering: `verdict` may ask for
//! evidence, but it can never stand in for evidence, so a handler cannot return
//! before making the check it was told to make.

use crate::launcher::Liveness;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResidentState {
    /// A launch is in flight and the harness has not spoken.
    Starting,
    /// The harness has spoken.
    Running,
    /// A handoff's kill is in flight and unconfirmed. Separate from
    /// `HandedOff` because only a completed handoff hands the transcript to a
    /// terminal; an abandoned one hands it to nobody and must settle down.
    HandingOff,
    /// A handoff completed. A terminal may hold the transcript, which only a
    /// measured check of the session can establish — the state itself refuses
    /// nothing.
    HandedOff,
    /// Positively confirmed down.
    Stopped,
    /// A grant reconfiguration is in progress. Generic lifecycle evidence
    /// cannot settle either the old or replacement generation.
    Reconfiguring,
    /// The shim is gone and the launcher will not confirm the unit dead.
    /// Distinct from `Stopped` because `Stopped` authorizes resume and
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
    /// The string the phone displays. Kept as its own method so the wire value
    /// cannot drift with an internal rename.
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

/// Something observed or done. Never a target state: a caller says what
/// happened and this module decides what it means, so no call site can write a
/// state the machine forbids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    DiskEmergency,
    DiskEmergencyStopConfirmed,
    /// A launch was issued for this record.
    Launched,
    /// Any message from the harness that is not the shim's own `Hello`.
    HarnessSpoke,
    /// A handoff wrote its intent before its kill.
    HandoffDeclared,
    /// An interrupt wrote its relaunch intent before its kill.
    RestartDeclared,
    /// The launcher positively reported the unit gone after a kill.
    KillConfirmed,
    /// A kill the launcher could not confirm.
    KillFailed,
    /// The harness reported its own clean exit.
    ///
    /// First-hand and probe-free: the caller read a message the harness sent,
    /// not the launcher. That is what distinguishes it from `ShimLost`, which
    /// carries what a probe could establish, and from `KillConfirmed`, which
    /// follows a kill somebody ordered.
    HarnessExited,
    /// A connection claimed a model the control plane could not verify, and
    /// the caller has already established the record's unit is positively
    /// gone. No liveness rides the event because the caller may only raise it
    /// having made that check.
    ConnectionRefused,
    /// A shim connection ended, carrying what the launcher could then
    /// establish about the unit.
    ShimLost {
        liveness: Liveness,
    },
    /// A record sat in `Starting` past the startup deadline.
    StartupDeadlinePassed {
        liveness: Liveness,
    },
    /// A reconciliation pass observed the unit. The caller must have
    /// established that no shim is connected before raising this: a connected
    /// shim is stronger evidence and belongs as `HarnessSpoke`.
    Swept {
        liveness: Liveness,
    },
    /// The machine stopped this resident at one of its ceilings.
    ///
    /// Raised only for a unit the caller has already established is gone, and
    /// only on the manager's own verdict about it — so it is a narrower claim
    /// than `Swept { Gone }`, made in the same breath and standing in for it.
    KilledAtLimit,
    /// A signed/otherwise-authorized write-grant operation was durably
    /// recorded against this running owner.
    ReconfigurationDeclared,
    /// The durable grant store accepted registration evidence for either the
    /// desired policy or a proven rollback policy.
    ReconfigurationRegistered,
    /// The durable grant store positively established that no generation for
    /// this operation remains running.
    ReconfigurationGone,
}

/// What an event means for a record. `Stay` is not an error — most events are
/// simply irrelevant to most states, and saying so explicitly is what makes the
/// table total.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    To(ResidentState, Option<&'static str>),
    /// The record is already in the right state, but nobody ever said why it
    /// got there, and this event knows.
    ///
    /// It writes the reason and nothing else — no state, no fresh
    /// `state_since`, no mark. Each of those absences is load-bearing.
    /// `state_since` is the generation check every probe outside the registry
    /// lock compares against, so moving it would invalidate readings taken
    /// about a record that did not change; and the mark is what puts a line in
    /// the conversation, so emitting one would announce a second ending for a
    /// resident that ended once.
    ///
    /// Distinct from `To(same_state, Some(reason))` for exactly those reasons:
    /// the two look equivalent and are not.
    Explain(&'static str),
    Stay,
}

/// The explanations that ride the activity map beside a state the user did not
/// choose. Held here rather than at the call sites so one state cannot be
/// captioned two different ways depending on which sweep reached it first.
///
/// Each is a caption under a resident's name, so it says what happened in a
/// few words and leaves out how the machine found out. The ones that leave a
/// process possibly alive say so, because that is what the operator acts on.
const REASON_KILL_FAILED: &str = "Handoff failed — may still be running";
const REASON_UNREACHABLE: &str = "Lost contact — may still be running";
const REASON_NEVER_ARRIVED: &str = "Never started";
const REASON_NEVER_ARRIVED_UNKNOWN: &str = "Never started";
const REASON_SWEPT_GONE: &str = "Ended unexpectedly";
const REASON_SWEPT_ALIVE: &str = "Still running";
const REASON_HANDOFF_ABANDONED: &str = "Handoff unconfirmed — stopped";
/// What the operator is told about a resident the machine stopped.
///
/// Short, and in the machine's voice rather than the resident's, because it is
/// a fact about the unit and not about the work: the model did not stop, it was
/// stopped. It cannot come from the resident at all — the shim is *inside* the
/// ceiling and is killed with the rest of the unit — so the control plane
/// writes it, and this is the whole of what the operator gets.
const REASON_MEMORY_LIMIT: &str = "stopped at a memory limit";
pub const REASON_DISK_EMERGENCY: &str =
    "Tunel stopped this resident because a writable filesystem reached its emergency reserve.";
/// The only account the operator gets of a connection that was turned away:
/// the resident ended before it was known which model it was, so nothing it
/// sent was believed.
const REASON_CONNECTION_REFUSED: &str = "Ended before it could be verified";

/// The transition table. Total over state and event.
///
/// Every inner match is exhaustive over `ResidentState` with no wildcard arm:
/// a state this table has not considered is a compile error here, not a
/// silent `Stay`. A wildcard would let a new state fall through `KillConfirmed`
/// to `Stopped` or through `HarnessSpoke` to `Running` without anyone having
/// decided that was correct.
pub fn next(from: ResidentState, ev: &Event) -> Step {
    use Event as E;
    use ResidentState as S;
    match ev {
        // A harness message is positive liveness, and outranks every recorded
        // reason a record might have for claiming otherwise — with one
        // exception, and the exception is about what a `Stay` can cost.
        //
        // `HandingOff` is a kill somebody declared and has not heard back
        // from, so a harness speaking inside that window is the process the
        // kill is aimed at. Holding cannot strand the record: every exit from
        // `HandingOff` carries its own evidence — `KillConfirmed`,
        // `KillFailed`, or a sweep that reads the unit. Promoting instead
        // loses the `handed-off` word the operator was told, and the session
        // ends up recorded as stopped when it was handed to a terminal.
        //
        // The other down states keep their promotion, and that is not
        // symmetry: `ConnectionRefused` reaches `Stopped` with no kill at all,
        // raised when the peer of a perfectly healthy shim could not be read,
        // and the shim's 250 ms reconnect is the only thing that rescues such
        // a record. A `Stay` there would freeze a live resident as `stopped`,
        // which authorizes an irreversible `forget`. What stops a *dead*
        // process's buffered message from undoing a stop is not this table —
        // the table cannot see which connection a message arrived on — but the
        // registration-time rule in `Cp::promote_if_fresh`.
        E::HarnessSpoke => match from {
            S::Running | S::HandingOff | S::Reconfiguring => Step::Stay,
            S::Starting | S::HandedOff | S::Stopped | S::Unreachable => Step::To(S::Running, None),
        },
        // Only issued for a record `verdict` permitted, so the down states are
        // the only ones that can legitimately receive it.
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
        // A kill that was not confirmed cannot justify a down state. Only a
        // declared handoff has a state to undo; every other caller left the
        // record alone before the kill and has nothing to put back.
        E::KillFailed => match from {
            S::HandingOff => Step::To(S::Running, Some(REASON_KILL_FAILED)),
            S::Starting
            | S::Running
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => Step::Stay,
        },
        // A harness's own report of a clean exit is first-hand evidence of
        // death, and needs no launcher probe to be believed.
        //
        // The three live-state `Stay`s are guards, not omissions. A `Starting`
        // record may be a replacement whose predecessor is the one exiting, so
        // an exit there would write off the launch that replaced it. The two
        // handoff states record a transfer somebody asked for, whose kill is
        // precisely what makes the harness exit; reading that as the session
        // ending would replace `handed-off` — the only thing that explains on
        // the activity map why the session is down — with `stopped`.
        //
        // `Stopped` stays put so an exit is accounted for once. The record is
        // already where the exit would put it, and restamping it would restart
        // the window reconciliation measures and re-announce an end the
        // operator has already been told about.
        E::HarnessExited => match from {
            S::Running | S::Unreachable => Step::To(S::Stopped, None),
            S::Starting | S::HandingOff | S::HandedOff | S::Stopped | S::Reconfiguring => {
                Step::Stay
            }
        },
        // Only a launch still in flight can be ended by a connection nothing
        // could verify: any other state was reached by evidence about the
        // resident itself, which an unverifiable claim must not overwrite.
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
        // connection is closing, and the middle of a handoff is where a shim is
        // *expected* to end; both settle on evidence elsewhere. A unit that is
        // demonstrably alive with its shim gone may still reconnect, and is not
        // a resident whose death is unproven.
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
                // Alive and silent is not death, and the sweep keeps watching.
                Liveness::Alive => Step::Stay,
            },
            S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Stopped
            | S::Unreachable
            | S::Reconfiguring => Step::Stay,
        },
        // `Unknown` never moves a record: a transient probe failure must not
        // flap one into `Unreachable`, which `ShimLost` reaches with real
        // evidence instead.
        // A ceiling kill is a death with a cause attached, so it says more
        // than `Swept { Gone }` would about the same unit — but only about the
        // states where the resident was still supposed to be running.
        // `HandingOff` and `HandedOff` are a session a terminal is taking
        // over, and are not a session the machine ended.
        //
        // `Stopped` is already where the kill would put it, so it moves no
        // state — but it is reached with no reason at all by the ordinary
        // path, and that is the case this arm exists for. A ceiling kill
        // empties the cgroup the shim is inside, so the connection closes and
        // `ShimLost { Gone }` writes `Stopped` with no explanation, in the
        // same instant, long before any sweep can ask the manager what
        // happened. Answering `Stay` there left the operator's row saying a
        // session stopped and nothing more — measured on 7 September 2026,
        // when a resident was killed at its wall and the row was silent about
        // it. `Explain` writes the sentence onto the record it was owed
        // without re-announcing the ending.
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

/// What something that happened to a session owes the trace: the `subtype` of
/// the control-plane record that will say it happened.
///
/// Seven of these are what a *transition* owes, and [`mark`] below is the total
/// table deciding which. The eighth, `Refused`, is not a transition and `mark`
/// never returns it: a command turned away at the wire moves no state, and the
/// process that refused it raises the obligation directly. It shares this enum
/// and the queue this enum rides because it shares everything else — recorded
/// under the registry file lock by whichever process refused, paid into the
/// trace by the daemon alone, and read by the phone as one more rule across the
/// conversation. A second queue beside this one would let the account of a
/// session come out of order with itself.
///
/// **snake_case, and not the state vocabulary.** `ResidentState::as_wire`
/// produces kebab-case words for the activity map; these are subtypes of the
/// trace's `{"type":"tunel","subtype":…}` record kind, whose namespace is
/// snake_case and already holds `handed_off`, `picked_up`, `approval_request`
/// and `approval_resolved`. Two vocabularies on one wire, and confusing them
/// puts a word in a stored trace that no reader is looking for.
///
/// `HandedOff` and `PickedUp` are the two that already exist, reused rather
/// than respelled. A second spelling of one concept would sit in stored traces
/// forever, and every future renderer — and every agent reading a trace as an
/// account — would have to know both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    /// A relaunch was ordered for a session a terminal had been holding.
    PickedUp,
    /// A relaunch was ordered for a session that was down.
    Resumed,
    /// A relaunch of a running session was ordered, so it was interrupted.
    Interrupted,
    /// A handoff's kill was confirmed: a terminal may now hold the transcript.
    HandedOff,
    /// The resident was positively confirmed down.
    Stopped,
    /// The harness reported its own clean exit.
    Exited,
    /// The shim is gone and the launcher would not confirm the unit dead.
    Unreachable,
    /// A command aimed at this session was refused at the wire and never acted
    /// on.
    ///
    /// Both words are closed sets minted by `proto::link`, and that is the
    /// whole of what the record may say. A parser's own error message names the
    /// offending field, which on an unknown field is the sender's bytes
    /// verbatim; a refusal that carried one would put text a malformed frame
    /// chose into a durable trace the operator reads.
    ///
    /// It carries no sentence. The words a person is shown are the phone's,
    /// drawn from these two, for the same reason the lifecycle marks' labels
    /// are: a table on the client fails to compile when a subtype arrives with
    /// nothing saying how to read it, where server prose would simply be
    /// rendered as it stood.
    Refused {
        command: proto::link::RefusedCommand,
        because: proto::link::RefusalReason,
    },
}

impl MarkKind {
    /// The subtype the record carries. Its own method for the reason
    /// [`ResidentState::as_wire`] is: these words go into a durable trace and
    /// are read back months later, so they must not drift with a rename here.
    ///
    /// Delegated to [`MarkDetail`] rather than matched here a second time. The
    /// word and the fields that ride with it are one decision — `refused` is
    /// the only subtype that carries anything — and two matches over the same
    /// eight variants is how a subtype comes to be spelled one way in the
    /// registry and another on the wire.
    pub fn as_subtype(&self) -> &'static str {
        self.detail().as_subtype()
    }

    /// What this mark puts on the wire, with the two words a refusal carries
    /// attached to the one subtype that may carry them.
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

/// The record kind the control plane's own trace records carry, as a type
/// rather than a literal.
///
/// One word, and it is a type because it is the field a reader dispatches on:
/// a `tunel`-authored record rides the same `trace` frame as everything the
/// harness produced, and `body.type == "tunel"` is the whole of what tells
/// them apart. The same namespace carries the approval card's subtypes; this
/// declares the word, not the set of subtypes in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordKind {
    Tunel,
}

/// The subtype vocabulary as it reaches a phone, with what each subtype is
/// allowed to carry.
///
/// Separate from [`MarkKind`] because the two are not the same statement.
/// `MarkKind` is what the **registry file** holds while an obligation waits to
/// be paid, and serde spells its `Refused` variant `{"refused":{…}}` —
/// externally tagged, because that file is a Rust structure both processes
/// read back. This is what the **trace** holds: `subtype` beside `type`, flat,
/// read by a client that matches on a word. Writing one type for both would
/// force one of those two shapes onto the other, and the registry's shape is
/// not a shape the phone has ever seen.
///
/// Internally tagged on `subtype`, so `command` and `because` are expressible
/// on `refused` and **nowhere else**. That is the property worth the enum: the
/// two words are a closed set minted by `proto::link`, and a lifecycle mark
/// that could carry them would be a record claiming a command was refused when
/// none was.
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
    /// Every subtype word a mark can put in a trace, in one list something can
    /// walk rather than keep in step by hand.
    ///
    /// The phone mirrors these words in its own table, and until this round the
    /// only statement that the two agreed was a prose comment on each side. A
    /// ninth variant cannot be added without [`MarkDetail::as_subtype`] below
    /// failing to compile, which is what keeps this list from being the only
    /// thing anyone remembers to update.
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

    /// The word itself. Exhaustive with no catch-all arm, for the same reason
    /// [`next`] is: a subtype nobody decided a spelling for is a compile error
    /// here, not a variant name leaking onto the wire through a derive.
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

/// The trace record one owed mark becomes.
///
/// This is the whole of the control plane's lifecycle vocabulary as a phone
/// receives it, written once. Every field is here because a site builds it
/// today, and the type serializes to exactly those bytes — including which
/// keys are left out — so porting a construction site onto it cannot rewrite
/// the protocol.
///
/// Two fields are worth reading twice:
///
/// - **`state_since` is when the thing recorded happened**, not when the
///   record was written. A drain stamps the frame's own `ts` at drain time, so
///   a marker paid a minute — or a daemon restart — after the transition would
///   otherwise say the wrong `when` even though the obligation knew the right
///   one. It is not `last_trace_ts`, which is when the resident last spoke and
///   which a working resident refreshes forever.
/// - **`reason` is a sentence this server wrote**, shown to a person as it
///   stands, and it rides only the marks whose subtype does not say why on its
///   own. A refusal never carries one: its account is the two machine words in
///   [`MarkDetail::Refused`], and the sentence a person reads for it is
///   composed on the phone.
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
    /// The record an obligation owes, from the three things an obligation
    /// holds.
    pub fn of(mark: MarkKind, state_since: u64, reason: Option<String>) -> MarkerBody {
        MarkerBody {
            record: RecordKind::Tunel,
            detail: mark.detail(),
            state_since,
            reason,
        }
    }

    /// The body bytes to put in a frame. Infallible in practice — every field
    /// is plain JSON data — and one place saying so rather than an `expect` at
    /// each construction site.
    pub fn to_body(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("a marker body is plain JSON data")
    }
}

/// A mark, with the account that rides it where the subtype alone does not say
/// why. Only one cell of the table below carries one: a refused connection is
/// the single case where the operator has no other source for what happened.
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

/// What a transition owes the trace. Total over the whole triple, and
/// **exhaustive with no catch-all arm**, so a seventh state or a new event
/// cannot be added without this failing to compile. A wildcard here would let
/// a new transition slip in silently owing nothing, which is a hole in an
/// account rather than a missing feature.
///
/// Read against `next`, not instead of it: this is only ever consulted for a
/// transition `next` already decided, so `to` is what `next` returned. Where
/// the destination is what distinguishes the mark — a lost shim confirmed gone
/// against one that could not be read — this matches on `to` rather than
/// re-reading the liveness, so the two functions cannot come to disagree about
/// what a `Liveness` means. Where the *origin* is what distinguishes it — a
/// relaunch of a handed-off session against a stopped one — it matches on
/// `from`, because by the destination they are identical.
///
/// Four things the table decides that are not obvious:
///
/// - **`HarnessSpoke` never owes a mark.** `Launched` owns the pick-up and
///   resume marks because it is the only transition that can tell a pick-up
///   from a fresh launch's first words: by the time the harness speaks the
///   from-state is gone, and `(Starting, HarnessSpoke, Running)` looks the same
///   either way.
/// - **`Swept { Alive }` never owes a mark.** It corrects this control plane's
///   own bookkeeping; nothing happened to the session for a reader to be told
///   about.
/// - **`HandoffDeclared` owes nothing**, because the mark rides `KillConfirmed`.
///   Marking at declaration would need a retraction on `KillFailed`, and a
///   trace has no retractions. A handoff whose CLI dies after its kill is swept
///   instead, and ends as `Swept { Gone }`'s `stopped` — a later sentence, still
///   true, in order.
/// - **`interrupted` survives a failed interrupt.** `KillFailed` from `Starting`
///   is a `Stay`, so the mark stands even though the interrupt did not complete.
///   These marks say what was *ordered*, not what was witnessed, exactly as
///   `Launched`'s two do.
///
/// One case is knowingly left open. `(Stopped, Swept { Alive }, Running)` and
/// `(Stopped, HarnessSpoke, Running)` can follow a `stopped` mark already in the
/// trace, leaving an account that shows speech after a confirmed death with
/// nothing correcting it. Writing no retraction is the decision for now; anyone
/// widening this table should see the case rather than rediscover it.
///
/// The `HarnessSpoke` half of that is now narrow rather than open. It stays in
/// the table because `ConnectionRefused` reaches `Stopped` with no kill at all,
/// so a live shim's reconnect has to be able to lift the record back; what it
/// must not lift is a message a *dead* process had already buffered. The table
/// cannot tell those apart — it never sees which connection a message arrived
/// on — so the distinction is drawn in `Cp::promote_if_fresh`, which compares
/// the connection's registration time against the record's `state_since`
/// inside the registry transaction. What reaches this arm from `Stopped` is
/// therefore a connection that registered after the stop was written.
///
/// It never answers `MarkKind::Refused`. A refused command moves no state and
/// raises no event, so there is no cell here for it to sit in; the process that
/// refused records that obligation itself. Adding an arm that returns one would
/// mean a transition had started standing for a refusal.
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
        // The only mark carrying a reason. The refusal's account exists nowhere
        // else: no state word says why a launch that never connected was
        // disbelieved rather than merely lost.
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
        // `Swept { Gone }` is the one sweep that records something about the
        // session; `Alive` and `Unknown` move a record for this control plane's
        // own sake and owe nothing.
        E::Swept { .. } => match to {
            S::Stopped => Mark::of(MarkKind::Stopped),
            S::Starting
            | S::Running
            | S::HandingOff
            | S::HandedOff
            | S::Unreachable
            | S::Reconfiguring => None,
        },
        // The same `stopped` record every other confirmed death owes, and it
        // is written by the control plane because the shim cannot: the shim is
        // inside the cgroup that was killed. It carries no reason of its own
        // because `next` already wrote one onto the record, and the queue
        // takes that where a mark names none — so the trace and the activity
        // map say the same sentence rather than two.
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
        // reconfigured resident remains running: a confirmed death, owed the
        // same `stopped` record as every other.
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

/// What a device is asking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    PickUp,
    Remove,
    Stop,
}

/// What the durable state permits. `NeedsFreeSession` is the load-bearing
/// variant: durable state decides whether the caller must look for a live
/// harness, and never decides the answer by itself. A handler cannot return
/// before the check, because the check is what it was handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    NeedsFreeSession,
    /// The word the phone is answered with. One per state: no word here stands
    /// for two states, so a refusal can never contradict the label beside it.
    Refused(&'static str),
}

pub fn verdict(state: ResidentState, act: Action) -> Verdict {
    use Action as A;
    use ResidentState as S;
    match (act, state) {
        // Idempotent against the launcher, so a stale tap on a row that has
        // since stopped produces a kill that finds nothing, not a refusal.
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
        // Removal is irreversible, and an operator can open `claude --resume`
        // on a stopped session's transcript without the control plane knowing.
        (A::Remove, S::HandedOff | S::Stopped) => Verdict::NeedsFreeSession,
    }
}

#[cfg(test)]
mod tests;
