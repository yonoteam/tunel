//! Writes a refused command as a record in the trace.
//!
//! The trace is the record of a session's history. A command aimed at a
//! session and refused is an event in that session, so the refusal is written
//! there. A banner that fades is invisible to an operator who was not holding
//! the phone and to an agent reading the trace later, and a server log is
//! read by nobody.
//!
//! **This uses the lifecycle-mark mechanism, not a second one beside it.** The
//! process that refused the command records a pending refusal mark under the
//! registry file lock, and only the daemon appends pending marks to the trace.
//! Two kinds of process need that separation, and both exist:
//!
//! - A one-shot control plane opens its own per-process sequence cache and
//!   runs no dial loop, so a record it wrote would reuse a sequence number the
//!   daemon assigns and would never be delivered live.
//! - `tunneld` performs the refusals that matter most, of malformed frames
//!   stopped at the trust boundary, and is a system unit in another trust
//!   domain that cannot take this lock at all. It reports what it refused
//!   over the internal link, and the control plane records the pending mark
//!   for it. That is why [`Cp::note_refusal`] takes a refusal that already
//!   happened rather than performing one.
//!
//! **A refusal with no session to write into still reaches the operator.** It
//! is published on `control`, the channel every enrolled device subscribes
//! to, and, more importantly, a channel whose name this server chose. The
//! daemon still never writes `trace/<id from the frame>`, because a malformed
//! frame must not create a durable channel file on the operator's disk with a
//! name the sender chose. Publishing on a channel the sender cannot name is
//! what makes reporting the refusal safe.

use super::{frame, Cp};
use proto::link::{RefusalReason, RefusedCommand};
use proto::payload::{Refused, ServerPayload as _, REFUSED};

/// Where a refusal passed to [`Cp::note_refusal`] was recorded.
///
/// The type is returned and `must_use` because the variants are not
/// interchangeable: they state **where** the refusal went, and one states it
/// went nowhere. A caller that ignored the result could not distinguish a
/// refusal the operator can read from one that was lost.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalOutcome {
    /// A pending refusal mark is recorded on the session. In the daemon the
    /// record has already been appended to the trace. In any other process
    /// the mark stays in the registry file until the daemon appends it.
    Recorded,
    /// The refused command named no session, and the refusal was published on
    /// `control` instead.
    ///
    /// A malformed `launch` is the usual case, and these are the refusals
    /// most worth showing, because a device sends them when it sends invalid
    /// frames. They belong to no conversation, so they are published on the
    /// one channel that is not about a single session, and the operator sees
    /// them in the session list.
    NoSession,
    /// The refused command named a session the registry does not hold, and the
    /// refusal was published on `control` instead.
    ///
    /// The id came from a device, so it is looked up in the registry and never
    /// trusted. Writing to `trace/<id from the frame>` would let a malformed
    /// frame create a durable channel file on the operator's disk with a name
    /// the sender chose. So the refusal is not written under the id it
    /// arrived with, and the published refusal names no session at all. A
    /// session forgotten between the refusal and this call also ends here,
    /// which is correct: a `forget` takes precedence over a note about the
    /// trace it removed.
    NoSuchSession,
    /// The refusal was not recorded or published, and no later pass will
    /// record it.
    ///
    /// Two conditions lead here, and both concern this machine rather than the
    /// refused command. Either the registry could not be written, so no
    /// pending mark exists, or the refusal had no session and the process
    /// must not write the `control` channel, which is true of every one-shot
    /// CLI process. It is a separate variant because a caller that merged it
    /// with `NoSuchSession` would report a missing session while the real
    /// cause is, for example, a full disk.
    NotRecorded,
}

impl Cp {
    /// Records that a command was refused, so that the refusal reaches the
    /// trace.
    ///
    /// **It takes a refusal that has already happened**, and performs none of
    /// it. The refusing process may be this one (a strict parse in a command
    /// handler) or `tunneld`, which stops a malformed frame at the boundary and
    /// reports it over the link. Both call this function, so both reach the
    /// operator's record by the same path.
    ///
    /// The command and reason are closed sets defined in `proto::link`, which
    /// keeps a sender's own bytes out of the trace. A parser's error string
    /// names the offending field, and for an unknown field that name *is* the
    /// sender's text. Nothing else about the refused frame reaches this point.
    ///
    /// In the daemon the pending mark is appended to the trace immediately,
    /// rather than at the next reconciliation pass. The operator is looking at
    /// the screen and wondering why nothing happened, and one interval later
    /// is too late to explain it. In a one-shot control plane the append does
    /// not run and the mark stays in the registry, which is why the mark is
    /// recorded before the trace record is written.
    ///
    /// **A refusal with no session is published on `control` instead**, for
    /// the same reason: the malformed commands are the refusals most worth
    /// showing, and they are exactly the ones with no conversation. Two
    /// variants report that outcome, one for a command that named no session
    /// and one for a command that named a session the registry does not hold.
    /// They are separate because they are different facts about the refused
    /// command, not different destinations. `publish_homeless_refusal`
    /// explains the choice of channel.
    pub fn note_refusal(
        &self,
        model_id: Option<&str>,
        command: RefusedCommand,
        because: RefusalReason,
    ) -> RefusalOutcome {
        self.note_refusal_carrying(model_id, command, because, None)
    }

    /// Same as [`Cp::note_refusal`], for a refused command whose payload was
    /// read, carrying that command's nonce.
    ///
    /// The nonce is included only in a refusal published on `control`. That
    /// refusal names no session, so the nonce is the only way the requesting
    /// device can tell its own refusal from another device's. The nonce is
    /// kept only in the form [`proto::link::carried_nonce`] allows. A refusal
    /// written into a session's trace carries no nonce.
    pub fn note_refusal_carrying(
        &self,
        model_id: Option<&str>,
        command: RefusedCommand,
        because: RefusalReason,
        nonce: Option<&str>,
    ) -> RefusalOutcome {
        let Some(model_id) = model_id else {
            tracing::warn!(
                command = command.as_wire(),
                because = because.as_wire(),
                "a refused command named no session, so the refusal was published on control"
            );
            return self.publish_homeless_refusal(
                command,
                because,
                nonce,
                RefusalOutcome::NoSession,
            );
        };
        let owed = self
            .registry
            .with(|registry| registry.owe_refusal(model_id, command, because));
        match owed {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    model_id,
                    command = command.as_wire(),
                    because = because.as_wire(),
                    "a refused command named a session the registry does not hold, so the \
                     refusal was published on control"
                );
                return self.publish_homeless_refusal(
                    command,
                    because,
                    nonce,
                    RefusalOutcome::NoSuchSession,
                );
            }
            Err(err) => {
                // The registry is the only place a pending mark can be
                // recorded, so the refusal is logged as a warning and dropped.
                // It is not fatal: a control plane that cannot write its
                // registry has larger problems than one missing record, and
                // the operations that need the registry report those
                // failures themselves.
                tracing::warn!(
                    model_id,
                    command = command.as_wire(),
                    because = because.as_wire(),
                    error = %err,
                    "a refusal could not be recorded against the session it was aimed at"
                );
                return RefusalOutcome::NotRecorded;
            }
        }
        self.drain_owed(model_id);
        RefusalOutcome::Recorded
    }

    /// Publishes a refusal that has no trace channel, and returns `homeless`
    /// once published, or [`RefusalOutcome::NotRecorded`] when this process
    /// could not publish it.
    ///
    /// **It publishes on `control` only.** Every enrolled device subscribes to
    /// that channel, and its name comes from this server rather than from the
    /// refused frame, which is why a refusal may be published there and not on
    /// `trace/<id from the frame>`. The session id the frame supplied is not
    /// published: it is not the channel, not the frame's `model_id`, and the
    /// body has no field for it. The published body carries the same two
    /// closed-set words the trace record carries, so a name a sender invented
    /// cannot reach the phone by being refused. [`proto::payload::Refused`]
    /// enforces that: the body has two words, both built from the closed sets
    /// by `Refused::new`, and at most the refused command's nonce, kept only as
    /// short lowercase hex.
    ///
    /// **Only the daemon publishes.** The rule of one writer per channel, which
    /// keeps a one-shot CLI out of a session's trace, applies with more force
    /// to `control`: the daemon writes it on every heartbeat, and a one-shot's
    /// own per-process sequence cache would assign a sequence number the
    /// daemon has already used. Such a record would reach no device, so it is
    /// not written at all, and the return value says so rather than implying
    /// the operator was told. No production path reaches this function from a
    /// one-shot, because the daemon reads every device frame, and the
    /// `is_bound` check keeps that true without relying on callers.
    ///
    /// **The cost of one malformed frame is stated here, not limited.** A
    /// refusal recorded against a session is held in a capped queue
    /// (`registry::MARKS_OWED_CAP`), and this path has no cap. Each refusal
    /// without a session appends one line to the `control` channel's file,
    /// which nothing trims, and broadcasts one frame to every enrolled device,
    /// at whatever rate a device can send frames that fail to parse. The link
    /// has no rate limit, and none is added here, because a limit on this one
    /// path would appear to solve the whole problem.
    fn publish_homeless_refusal(
        &self,
        command: RefusedCommand,
        because: RefusalReason,
        nonce: Option<&str>,
        homeless: RefusalOutcome,
    ) -> RefusalOutcome {
        if !self.shims.is_bound() {
            tracing::warn!(
                command = command.as_wire(),
                because = because.as_wire(),
                "a refusal with no session to write into was raised by a process that must not \
                 write the control channel, so nothing published it"
            );
            return RefusalOutcome::NotRecorded;
        }
        let published = self.publish(frame(
            "control",
            None,
            REFUSED,
            Refused::new(command, because).carrying(nonce).to_body(),
        ));
        if let Err(err) = published {
            tracing::warn!(
                command = command.as_wire(),
                because = because.as_wire(),
                error = %err,
                "a refusal with no session to write into could not be published"
            );
            return RefusalOutcome::NotRecorded;
        }
        homeless
    }
}
