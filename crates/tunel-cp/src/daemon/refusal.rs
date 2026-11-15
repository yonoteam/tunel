//! A command that was refused becomes a record in the trace.
//!
//! The trace is the account of a session's life. A command aimed at a session
//! and turned away is something that happened to that session, so it is written
//! there — not shown as a banner that fades, which is invisible to an operator
//! who was not holding the phone and to an agent reading the trace afterwards,
//! and not left in a server log nobody sees.
//!
//! **This is the lifecycle-mark mechanism, not a second one beside it.** The
//! obligation is recorded under the registry file lock by whichever process
//! performed the refusal, and the daemon alone pays it into the trace. Two
//! kinds of process need that separation and neither is hypothetical:
//!
//! - a one-shot control plane opens its own per-process sequence cache and
//!   holds no dial loop, so a record written from one collides on sequence with
//!   the daemon's and is never delivered live;
//! - `tunneld` performs the refusals that matter most — the malformed ones,
//!   stopped at the trust boundary before they travel — and is a system unit in
//!   another trust domain that cannot take this lock at all. It reports what it
//!   refused over the internal link, and the control plane records the
//!   obligation on its behalf. That is why [`Cp::note_refusal`] takes a
//!   refusal that happened rather than performing one.
//!
//! **A refusal with no session to write into goes to the operator anyway.** It
//! is published on `control`, which is the channel every enrolled device is
//! subscribed to and — this is the part that matters — a channel this server
//! named. The refusal to write `trace/<whatever arrived>` stands exactly as it
//! did: a malformed frame may not mint a durable channel file on the operator's
//! disk named by whoever sent it. Publishing somewhere the sender had no say
//! over is what makes telling them safe.

use super::{frame, Cp};
use proto::link::{RefusalReason, RefusedCommand};
use proto::payload::{Refused, ServerPayload as _, REFUSED};

/// What became of a refusal handed to [`Cp::note_refusal`].
///
/// Returned rather than swallowed, and `must_use`, because the answers are not
/// interchangeable: they say **where** the refusal went, and one of them says
/// it went nowhere. A caller that treats the call as fire-and-forget would be
/// unable to tell a refusal the operator can read from one that vanished, which
/// is the state decision 1 exists to end.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefusalOutcome {
    /// The session owes the trace a refusal record. On the daemon it has
    /// already been written; anywhere else it waits on disk for one.
    Recorded,
    /// The refused command named no session, and the refusal was published on
    /// `control` instead.
    ///
    /// A malformed `launch` is the ordinary case, and these are the refusals
    /// most worth seeing — the ones a device sends when it is sending nonsense.
    /// They have no conversation to be part of, so they travel on the one
    /// channel that is not about a single session, and the session list is
    /// where the operator meets them.
    NoSession,
    /// The refused command named a session the registry does not hold, and the
    /// refusal was published on `control` instead.
    ///
    /// The id came from a device, so it is resolved and never trusted: writing
    /// to `trace/<whatever arrived>` would let a malformed frame mint a durable
    /// channel file on the operator's disk, named by whoever sent it. That is
    /// why this is homeless rather than filed under the name it arrived with,
    /// and why what is published names no session at all. A session forgotten
    /// between the refusal and this call lands here too, and that is the right
    /// answer for it — a `forget` outranks a note about the trace it removed.
    NoSuchSession,
    /// Nothing recorded it and nothing will come back for it.
    ///
    /// Two ways to arrive here, and both are about this machine rather than
    /// about the refused command: the registry could not be written, so the
    /// obligation does not exist; or the refusal was homeless on a control
    /// plane that must not write the `control` channel, which is every one-shot
    /// CLI process. Its own answer rather than one of the two above, because a
    /// caller reading them as one would report a session that does not exist
    /// while the disk is full.
    NotRecorded,
}

impl Cp {
    /// Records that a command was refused, so that the refusal reaches the
    /// trace.
    ///
    /// **Takes a refusal that has already happened**, and performs none of it.
    /// The refusing process may be this one — a strict parse in a command
    /// handler — or `tunneld`, which stops a malformed frame at the boundary
    /// and reports it over the link. Both arrive here, so both reach the
    /// operator's account by the same path.
    ///
    /// The two words are closed sets minted in `proto::link`, which is what
    /// keeps a sender's own bytes out of the trace: a parser's error string
    /// names the offending field, and on an unknown field that name *is* the
    /// sender's text. Nothing else about the refused frame travels this far.
    ///
    /// The record is drained immediately on the daemon, rather than at the next
    /// reconciliation pass. A refusal is news about the screen the operator is
    /// looking at while they wonder why nothing happened; an interval later is
    /// too late to answer that question. On a one-shot control plane the drain
    /// declines to run and the obligation waits, which is the whole reason it
    /// is recorded before it is written.
    ///
    /// **A refusal with no session goes to `control` instead**, by the same
    /// argument and not a weaker one: the malformed commands are the refusals
    /// most worth seeing, and they are exactly the ones with no conversation to
    /// be part of. Two answers say that happened — one for a command that named
    /// no session at all, one for a command that named a session the registry
    /// does not hold — and they are kept apart because they are different facts
    /// about the refused command, not different destinations. See
    /// `publish_homeless_refusal` below for why the channel is that one.
    pub fn note_refusal(
        &self,
        model_id: Option<&str>,
        command: RefusedCommand,
        because: RefusalReason,
    ) -> RefusalOutcome {
        self.note_refusal_carrying(model_id, command, because, None)
    }

    /// [`Cp::note_refusal`], for a refusal of a command whose payload was read,
    /// carrying that command's nonce.
    ///
    /// The nonce reaches only a refusal published on `control`: that one names
    /// no session, so the nonce is the only way the device that asked can tell
    /// its own refusal from another device's. It is kept only in the shape
    /// [`proto::link::carried_nonce`] allows. A refusal filed into a session's
    /// trace is unchanged.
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
                // The registry is the only place an obligation can be recorded,
                // so there is nowhere else to put this. Loud, and not fatal: a
                // control plane that cannot write its registry has larger
                // trouble than a missing footnote, and the paths that carry it
                // say so on their own.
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

    /// Tells the operator about a refusal that has no trace channel to ride,
    /// and answers `homeless` once it has — or [`RefusalOutcome::NotRecorded`]
    /// when this process could not.
    ///
    /// **`control`, and nothing else.** It is the channel every enrolled device
    /// is subscribed to, and it is named by this server rather than by the
    /// frame that was refused, which is the whole reason a refusal may be told
    /// here and not in `trace/<whatever arrived>`. The session id such a frame
    /// supplied does not travel: it is not the channel, it is not the frame's
    /// `model_id`, and the body has no field it could sit in. What is published
    /// is the same two closed words the trace record carries — a name a sender
    /// invented would otherwise reach the phone on the strength of having been
    /// refused. [`proto::payload::Refused`] is what says so: the body has two
    /// words, both minted from the closed sets by `Refused::new`, and at most
    /// the refused command's nonce, kept only as short lowercase hex.
    ///
    /// **Only the daemon publishes.** The same one-writer-per-channel rule that
    /// keeps a one-shot CLI out of a session's trace applies with more force to
    /// `control`: the daemon writes it on every heartbeat, and a one-shot's own
    /// per-process sequence cache would hand out a sequence the daemon has
    /// already used. That is a record delivered to nobody, so it is not written
    /// at all, and the answer says so rather than implying an operator was
    /// told. No production path reaches this from a one-shot — a device's
    /// frames are read by the daemon — and the guard is what keeps that true
    /// rather than a thing to be remembered.
    ///
    /// **What one malformed frame costs here, stated rather than throttled.**
    /// A refusal filed against a session rides a queue that is capped
    /// (`registry::MARKS_OWED_CAP`); this one does not. Each homeless refusal is
    /// one line appended to the `control` channel's file, which nothing trims,
    /// and one frame broadcast to every enrolled device — at whatever rate a
    /// device can send frames that fail to parse. Rate limiting the link is an
    /// open item and is deliberately not invented here, where it would apply to
    /// one path and read as solved.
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
