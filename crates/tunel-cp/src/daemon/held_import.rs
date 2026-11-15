use super::{frame, transcript, Cp};
use crate::lifecycle;
use crate::registry::{ImportCursor, Obligation, ResidentRecord, ResidentState};
use proto::frame::now_ms;
use proto::harness::Harness;
use proto::payload::RESIDENT_EXITED;
use std::path::Path;
#[cfg(feature = "testing")]
use std::sync::{Arc, Mutex};

/// What a test asked to be told after each mark a drain writes.
#[cfg(feature = "testing")]
pub(super) type MarkHook = Arc<dyn Fn(&str, usize) + Send + Sync>;

#[cfg(feature = "testing")]
static MARK_HOOK: Mutex<Option<MarkHook>> = Mutex::new(None);

/// Hands a test the window between the two registry transactions a drain runs
/// in — called on the draining thread with the model and how many of its marks
/// have been written so far, so a hook that blocks holds the drain open there.
///
/// It exists because that window is what has to be provable: `drain_marks_locked`
/// writes every owed mark and only then strikes the written ones off, and a
/// one-shot CLI appending in between must not be lost. Arranging the overlap by
/// watching the trace for the drain's first write and racing it is not the same
/// thing — under load the first write becomes observable only after the last has
/// gone in, which leaves nothing interleaved and the test failing on its own
/// vacuity guard rather than on the behaviour it names.
///
/// **One hook for the whole process, so a hook must identify its own model.**
/// `cargo test` runs a test binary's tests as threads sharing one address space,
/// and more than one of them drains. A hook that answered for any id would stop
/// a drain belonging to a test that never asked for one. `None` uninstalls.
///
/// Reachable here rather than through `crate::testing` because it belongs to
/// this module's own drain and is compiled only under the same feature.
#[cfg(feature = "testing")]
pub fn on_mark_written(hook: Option<MarkHook>) {
    *MARK_HOOK.lock().expect("mark hook") = hook;
}

/// Cloned out from under the lock before it is called: a hook that blocks —
/// which is the whole point of one — would otherwise hold every other drain in
/// the process behind it.
#[cfg(feature = "testing")]
fn mark_written(model_id: &str, written: usize) {
    let hook = MARK_HOOK.lock().expect("mark hook").clone();
    if let Some(hook) = hook {
        hook(model_id, written);
    }
}

/// The trace record one owed mark becomes.
///
/// `state_since` is the boundary's own time and is why the obligation carries
/// it: `frame` stamps `ts` when the record is written, so a marker drained a
/// minute — or a daemon restart — after the transition would otherwise say the
/// wrong `when` on the wire even though the registry knew the right one.
///
/// The reason rides where there is one. The state word alone does not say why a
/// launch that never connected was disbelieved rather than merely lost, or why a
/// declared handover was written off, and the trace is meant to be the account.
///
/// A refusal says which command was turned away and why in two closed words,
/// and carries no prose at all. `because` rather than `reason` is deliberate:
/// `reason` on a marker is a sentence the server wrote and a reader is shown as
/// it stands, and a machine word rendered as one would read as a fragment of
/// source code in the middle of a conversation. The words a person sees for a
/// refusal are the phone's, chosen from a table that fails to build when a word
/// arrives with nothing saying how to read it.
fn marker_body(obligation: &Obligation) -> serde_json::Value {
    let mut body = serde_json::json!({
        "type": "tunel",
        "subtype": obligation.mark.as_subtype(),
        "state_since": obligation.state_since,
    });
    if let lifecycle::MarkKind::Refused { command, because } = obligation.mark {
        body["command"] = serde_json::json!(command.as_wire());
        body["because"] = serde_json::json!(because.as_wire());
    }
    if let Some(reason) = &obligation.reason {
        body["reason"] = serde_json::json!(reason);
    }
    body
}

impl Cp {
    /// Writes everything this resident's transitions owe the trace — the period
    /// a keyboard held, then the marks — and strikes off exactly what was
    /// written.
    ///
    /// **Only the daemon drains, and this guard is the whole of why.** A
    /// transition is performed by whichever process ran it — the daemon for a
    /// stop or a pick-up from the phone, a one-shot `tunel-cp handoff`,
    /// `resume` or `stop --interrupt` for the others — and a one-shot process
    /// must not write the trace: it opens its own per-process sequence cache
    /// and holds no dial loop, so what it writes collides on sequence with the
    /// daemon's own records and is never delivered live. Two records at one
    /// sequence in a durable channel file is not a lost footnote; it is the
    /// account contradicting itself, and a phone that dedups by sequence shows
    /// one of them and silently drops the other. That is why every transition
    /// records what it owes and this is the only thing that pays it: a `Cp`
    /// with no bound adapter listener was opened for a one-shot command and
    /// returns here without writing anything, leaving both debts on disk for
    /// the daemon's next pass.
    ///
    /// **The held period goes first.** It is the conversation the pick-up mark
    /// closes, so a drain that wrote the mark first would file the keyboard's
    /// words after the record announcing they were over.
    ///
    /// **What is done under the gate**, which a Stop from the phone queues
    /// behind: reading the record's own queue, writing its marks, and — only for
    /// a record with a pick-up outstanding — reading a transcript bounded by
    /// `transcript::MAX_TRANSCRIPT_BYTES`. That read is the same one the pick-up
    /// itself used to do under this same gate; it has moved a few microseconds
    /// later, not into a new place. No unbounded trace read happens here at all.
    pub(super) fn drain_owed(&self, model_id: &str) {
        if !self.shims.is_bound() {
            return;
        }
        // The same per-model gate every other lifecycle operation takes, so two
        // daemon threads cannot drain one model at once and write what it owes
        // twice.
        let gate = self.stop_gate(model_id);
        let _draining = gate.lock().expect("owed gate");
        self.discharge_import_locked(model_id);
        if !self.marks_may_follow(model_id) {
            return;
        }
        // Nothing is waiting on a held period for this record, so nothing may
        // be left buffered for one: a period half-delivered by a shim that died
        // before it could say it was whole is dropped here rather than left to
        // be appended to by the next pick-up's items.
        self.held_periods
            .lock()
            .expect("held periods")
            .remove(model_id);
        self.drain_marks_locked(model_id);
    }

    /// Whether this record's marks may be written now, or must wait for a held
    /// period that is still on its way.
    ///
    /// **The held period goes first**, which for a transcript import is settled
    /// by the drain reading the file a few lines above the marks. A period that
    /// arrives over the adapter socket cannot be settled that way: the pick-up
    /// records the debt and returns, the relaunched shim connects, and only
    /// after its resume is answered do the items arrive. Every drain in between
    /// — the pick-up's own, and the one the shim's first message triggers —
    /// would write the mark announcing a conversation whose words are not in
    /// the trace yet, and file them underneath it.
    ///
    /// So the answer is read from the record: a debt outstanding on a harness
    /// whose history arrives that way, on a resident that can still speak, is a
    /// period still coming. **Bounded by the resident's life, not by a timeout**
    /// — a period that never arrives holds the mark only until the record stops
    /// being one anything can speak from, and the mark is written then. That
    /// leaves the mark late in a session where the account is already known to
    /// be incomplete, which is the trade this makes rather than writing an
    /// announcement above the silence it announces.
    fn marks_may_follow(&self, model_id: &str) -> bool {
        let Ok(Some(rec)) = self.registry.with(|r| Ok(r.get(model_id).cloned())) else {
            // Forgotten, or unreadable. `drain_marks_locked` says the same of
            // both, and this is not the place to decide otherwise.
            return true;
        };
        !(matches!(rec.harness, Harness::Codex)
            && rec.import_owed.is_some()
            && matches!(rec.state, ResidentState::Starting | ResidentState::Running))
    }

    /// Carries across the held period this record's pick-up recorded as owed,
    /// and clears the obligation only once it is wholly across.
    ///
    /// **Write-then-clear, in that order and by identity.** The import appends
    /// to the store and publishes, neither of which may happen inside a registry
    /// transaction, so the clear is a second transaction — and a crash between
    /// them re-imports on the next pass rather than losing the period. Import is
    /// idempotent against that: its own cursor is written per record, so a
    /// second run carries only what the first did not.
    ///
    /// A partial import is **left owed**. The store refusing a write mid-period
    /// is the one case where clearing would be a silent loss — the cursor
    /// records how far it got, and the next pass resumes there.
    fn discharge_import_locked(&self, model_id: &str) {
        let rec = match self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))
        {
            // Forgotten, or never registered. Nothing to carry across.
            Ok(None) => return,
            Ok(Some(rec)) => rec,
            Err(err) => {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "the registry could not be read for the held period this resident owes the trace"
                );
                return;
            }
        };
        let Some(owed) = rec.import_owed.clone() else {
            return;
        };
        if matches!(rec.harness, Harness::Codex) {
            // Nothing on disk to read. This harness's held period is answered
            // over its own protocol, which only a shim speaks, so the debt is
            // discharged by `on_held_done` when the period arrives and by
            // nothing here. Reading a transcript path for it would search the
            // operator's whole Claude history for a file that cannot exist.
            return;
        }
        if !self.import_held_period(&rec, &self.home, owed.held_since) {
            // Already logged and already notified where it mattered. The
            // obligation stands, and its bound is unchanged, so the next pass
            // resumes from the cursor the partial import left.
            return;
        }
        if let Err(err) = self
            .registry
            .with(|registry| registry.discharge_import(model_id, &owed.id).map(|_| ()))
        {
            tracing::warn!(
                model_id,
                error = %err,
                "a keyboard's words were carried into the trace and the debt could not be \
                 struck off the record; the next pass will carry across whatever the import \
                 cursor says is still outstanding"
            );
        }
    }

    /// The marks half of [`drain_owed`], with the model's gate already held.
    ///
    /// **Write-then-remove, across two registry transactions.** The store append
    /// and the outbox publish in between must not run inside a registry
    /// transaction, so they cannot be. A crash between the two leaves the
    /// obligation on disk and the next drain writes the marker again: the trade
    /// is deliberate, because a duplicated true note about a session beats a
    /// lost one. Removal is by identity for the same reason — another process
    /// can append to this queue while the markers are being written, and
    /// clearing it would discard a mark nothing had written.
    ///
    /// A write that fails stops the drain rather than skipping to the next mark.
    /// The remaining marks stay owed, in the order they were owed in, and the
    /// operator has already been told the store is in trouble
    /// (`Trace::record_marker` notifies and, deliberately, never escalates to a
    /// kill: losing a footnote about a resident is not grounds to end it).
    ///
    /// Bounded work only: what is read here is the record's own queue, never the
    /// trace.
    fn drain_marks_locked(&self, model_id: &str) {
        let owed = self
            .registry
            .with(|registry| Ok(registry.get(model_id).map(|rec| rec.marks_owed.clone())));
        let owed = match owed {
            Ok(Some(owed)) => owed,
            // Forgotten, or never registered. Nothing to say it about.
            Ok(None) => return,
            Err(err) => {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "the registry could not be read for the marks this resident owes the trace"
                );
                return;
            }
        };
        if owed.is_empty() {
            return;
        }
        let mut written: Vec<String> = Vec::with_capacity(owed.len());
        for obligation in &owed {
            if let Err(err) = self.record_marker(model_id, marker_body(obligation)) {
                tracing::warn!(
                    model_id,
                    mark = obligation.mark.as_subtype(),
                    error = %err,
                    "a mark this resident's transition owed could not be recorded in the trace; \
                     it stays owed and the next pass will try again"
                );
                break;
            }
            written.push(obligation.id.clone());
            #[cfg(feature = "testing")]
            mark_written(model_id, written.len());
        }
        if written.is_empty() {
            return;
        }
        if let Err(err) = self
            .registry
            .with(|registry| registry.discharge_marks(model_id, &written))
        {
            tracing::warn!(
                model_id,
                error = %err,
                "marks were written to the trace and could not be struck off the record; \
                 they will be written again"
            );
            return;
        }
        // The push rides the mark that records a confirmed end, so it is raised
        // once for it, by whichever drain writes and strikes off that mark. The
        // banner therefore waits on the trace marker being written: a marker the
        // store refuses stops the loop above before anything is pushed. And it
        // goes only after the strike-off has landed, so a crash between the two
        // loses a banner rather than repeating one when the mark is rewritten —
        // a repeated banner is the failure the operator complained of.
        for obligation in owed.iter().filter(|owed| written.contains(&owed.id)) {
            if obligation.push_exit {
                self.notify(Some(model_id), RESIDENT_EXITED);
            }
        }
    }

    /// Takes one item of a period a keyboard held, and holds it.
    ///
    /// **Nothing is written here, and that is the whole reason the period has
    /// an end of its own.** The import computes over the whole period before it
    /// publishes anything: where the inline tail begins, which message nobody
    /// answered, and the time to stamp the boundary with — which is the first
    /// item's. Fed one item at a time none of those is knowable, and an item
    /// published as it arrived would be a flood in front of the operator behind
    /// no boundary at all.
    ///
    /// It also writes no registry state, so it can run on the adapter thread
    /// between a shim's other messages without taking the model's gate.
    pub(super) fn on_held_item(
        &self,
        model_id: String,
        turn_id: String,
        item: serde_json::Value,
        at: u64,
    ) {
        self.held_periods
            .lock()
            .expect("held periods")
            .entry(model_id)
            .or_default()
            .push(transcript::HeldItem { turn_id, item, at });
    }

    /// The period is whole: carry it across, then write the marks it was
    /// holding back.
    ///
    /// A period with no items is not a failure and leaves no note. A pick-up of
    /// a session nobody touched at a keyboard has nothing to say, and a note
    /// there would be noise standing where an absence of news belongs — the
    /// same silence a transcript that is simply not there produces. What does
    /// leave a note is a reply that could not be read at all, and that is
    /// decided where the reply is parsed, not here.
    ///
    /// The entry is taken out of the buffer **before** anything can fail, so a
    /// period cannot be imported twice by a second `HeldDone` on a retrying
    /// shim.
    pub(super) fn on_held_done(&self, model_id: &str) {
        // An absent entry is an empty period, not a missing one: a pick-up of a
        // session nobody touched forwards no items at all, and the debt it
        // recorded is discharged by this message and by nothing else.
        let items = self
            .held_periods
            .lock()
            .expect("held periods")
            .remove(model_id)
            .unwrap_or_default();
        // The same refusal `drain_owed` makes, for the same reason: only a
        // daemon may write the trace. Unreachable in production — these arrive
        // on the adapter socket, which a one-shot process does not bind — and
        // kept as the structural answer rather than as a comment saying so.
        if !self.shims.is_bound() {
            return;
        }
        let gate = self.stop_gate(model_id);
        let _importing = gate.lock().expect("held period gate");
        self.import_held_items(model_id, &items);
        if !self.marks_may_follow(model_id) {
            return;
        }
        self.drain_marks_locked(model_id);
    }

    /// Carries a period a keyboard held into the trace, out of the items a
    /// resumed thread gave back rather than out of a file.
    ///
    /// The sibling of [`import_held_period`](Self::import_held_period), and
    /// everything after the two bounds is shared with it — so what the operator
    /// sees of a Codex keyboard period is what they see of a Claude one, by
    /// construction.
    ///
    /// **Two bounds, and which one applies is decided by whether it can
    /// answer.** The cursor keeps a second pick-up from carrying the same items
    /// again, and is always in force. Beside it stands the bound that keeps the
    /// *first* pick-up from carrying the whole conversation the tunnel already
    /// delivered live:
    ///
    /// - the last turn watched to its end, when the period contains it. Exact,
    ///   and it deliberately keeps the turn that was in flight when the session
    ///   went down — the tunnel saw only part of that one, and what it saw is
    ///   the only copy of the model's side, so the operator's prompt and the
    ///   fact of the interruption are worth a duplicate.
    /// - failing that — a record stopped before anything recorded a turn, or a
    ///   turn id this thread's history does not carry — the time the session
    ///   went down, compared against turn times. Absent must not mean "carry
    ///   everything": that would flood the first pick-up of an existing
    ///   resident with duplicates of a whole watched session.
    ///
    /// The debt is discharged only once the period is wholly across, and left
    /// standing otherwise: the buffer is gone either way, so what is left owed
    /// is carried by the next pick-up from the cursor this one wrote.
    fn import_held_items(&self, model_id: &str, items: &[transcript::HeldItem]) {
        debug_assert!(
            self.shims.is_bound(),
            "import_held_items called on a Cp with no bound adapter listener -- \
             a one-shot process, which cannot deliver these records live and \
             cannot be trusted not to collide with the daemon's own sequence \
             cache for this channel"
        );
        let rec = match self.registry.with(|r| Ok(r.get(model_id).cloned())) {
            // Forgotten, or never registered. There is no trace to carry
            // anything into.
            Ok(None) => return,
            Ok(Some(rec)) => rec,
            Err(err) => {
                tracing::warn!(
                    model_id,
                    error = %err,
                    "the registry could not be read for the period a keyboard held"
                );
                return;
            }
        };
        let watched_through =
            transcript::after_last_seen_turn(items, rec.last_seen_turn_id.as_deref());
        let cursor = rec.imported_through.as_ref();
        let since = transcript::Since {
            after_ms: cursor.map_or(0, |c| c.at).max(match watched_through {
                // The turn bound answered, and it is the exact one: comparing
                // turn times as well would drop the turn that was in flight
                // when the session went down, which started before the stop and
                // is the one the operator most wants the prompt of.
                Some(_) => 0,
                None => rec.import_owed.as_ref().map_or(0, |owed| owed.held_since),
            }),
            skip: cursor.map(|c| c.uuids.clone()).unwrap_or_default(),
        };
        let held = transcript::period_from_items(&items[watched_through.unwrap_or(0)..], &since);
        if !self.publish_held_period(model_id, &held, transcript::item_body) {
            // Already logged and already notified where it mattered. The debt
            // stands and the cursor says how far this got, so the next pick-up
            // resumes there.
            return;
        }
        let Some(owed) = rec.import_owed.as_ref() else {
            return;
        };
        if let Err(err) = self
            .registry
            .with(|registry| registry.discharge_import(model_id, &owed.id).map(|_| ()))
        {
            tracing::warn!(
                model_id,
                error = %err,
                "a keyboard's words were carried into the trace and the debt could not be \
                 struck off the record; the next pick-up will carry across whatever the import \
                 cursor says is still outstanding"
            );
        }
    }

    /// Carries what was said at a keyboard into the trace, so that picking a
    /// session up returns the operator to a conversation they recognise rather
    /// than to a stranger.
    ///
    /// **What the phone is shown, and what it is only offered.** The last
    /// exchange — what the operator typed at the keyboard *and* the model's
    /// reply — is published, so it is simply there when the session opens. The
    /// rest of the held period is appended to the store and delivered to
    /// nobody, which leaves a run of sequences the phone never received: its
    /// own gap detection draws the load-earlier marker over them the moment the
    /// next live record arrives, and the operator fetches that span only if
    /// they want it. Delivering it live and not storing it at all are both
    /// wrong — the first floods a screen nobody opened, the second loses the
    /// account.
    ///
    /// **Everything written here says it was imported**, by its own `type` on
    /// the wire rather than by a label inside the text of a witnessed record.
    /// The tunnel did not see any of this happen; it read it afterwards out of
    /// another program's file, and a reader must be able to tell the two apart
    /// by looking at a field.
    ///
    /// **It runs before the relaunched harness's first record**, which is a
    /// property of where it is called from rather than of this function: the
    /// pick-up drains on its way out, and a shim's first message is drained
    /// before that message is handled. An import racing the new harness's first
    /// words would file the keyboard's conversation after the pick-up that
    /// ended it.
    ///
    /// **Only the daemon runs it.** Every caller is the drain, which refuses on
    /// a `Cp` with no bound adapter listener — a one-shot CLI process, whose own
    /// sequence cache would collide with the daemon's on this very channel. The
    /// assertion below is the same one `record_marker` carries, for the same
    /// reason: a future caller added off an unbound `Cp` fails loudly in a debug
    /// build rather than silently writing two records at one sequence.
    ///
    /// `held_since` is the floor of the period, and it comes from the
    /// obligation rather than from the record: `Launched` has already restamped
    /// `state_since` by the time this runs, and the stamp it replaced is the one
    /// that says when the keyboard took over.
    ///
    /// Answers whether the period is wholly across, so a caller can leave the
    /// debt standing when it is not. A transcript that cannot be *read* leaves a
    /// note saying so where the words would have been, and is finished with. A
    /// transcript that is simply not *there* leaves nothing: every session has
    /// one only if it has ever run under this harness's configuration, and a
    /// note on every pick-up of a session nobody touched at a keyboard would be
    /// noise standing where an absence of news belongs. Both are answers, not
    /// failures — only a store that would not take the words leaves anything
    /// outstanding.
    fn import_held_period(&self, rec: &ResidentRecord, home: &Path, held_since: u64) -> bool {
        debug_assert!(
            self.shims.is_bound(),
            "import_held_period called on a Cp with no bound adapter listener -- \
             a one-shot process, which cannot deliver these records live and \
             cannot be trusted not to collide with the daemon's own sequence \
             cache for this channel"
        );
        let Some(session_id) = rec.session_id.as_deref() else {
            return true;
        };
        let model_id = rec.model_id.as_str();
        let path = match transcript::locate(home, &rec.dir, session_id) {
            Ok(path) => path,
            Err(why) => {
                tracing::debug!(model_id, session_id, %why, "no transcript to carry across");
                return true;
            }
        };
        // The later of the two bounds. The cursor keeps a second pick-up from
        // carrying the same words again; `held_since` keeps the first one from
        // carrying the whole conversation the tunnel already witnessed, which
        // is in this file too. What has come out of the cursor's own
        // millisecond is named record by record rather than closed over — see
        // `ImportCursor::uuids`.
        let cursor = rec.imported_through.as_ref();
        let since = transcript::Since {
            after_ms: cursor.map_or(0, |c| c.at).max(held_since),
            skip: cursor.map(|c| c.uuids.clone()).unwrap_or_default(),
        };
        let held = match transcript::read_after(&path, &since) {
            Ok(held) => held,
            Err(why) => {
                tracing::warn!(model_id, path = %path.display(), %why, "the harness's transcript could not be read");
                let body = transcript::unreadable_body(now_ms(), &why.0);
                return self.publish_imported(model_id, body);
            }
        };
        let carried = self.publish_held_period(model_id, &held, transcript::record_body);
        if rec.harness == proto::harness::Harness::ClaudeCode {
            self.backfill_claude_children(model_id, session_id, &path);
        }
        carried
    }

    /// Puts a held period in the trace and records how far it got, whichever
    /// route the period arrived by.
    ///
    /// **Shared by both importers on purpose.** What the operator sees of a
    /// keyboard period — the boundary that explains it, what is inline and what
    /// sits behind the gap marker, the dangling message marked — is decided
    /// here and in one place, so "a thread import produces the same records as
    /// a transcript import" is true by construction rather than by two
    /// implementations agreeing. `body_of` is the only thing that differs, and
    /// it differs because a transcript record is a message and a thread's item
    /// is not.
    ///
    /// Answers whether the period is wholly across, so a caller can leave the
    /// debt standing when it is not.
    fn publish_held_period(
        &self,
        model_id: &str,
        held: &transcript::HeldPeriod,
        body_of: impl Fn(&transcript::HeldRecord, bool) -> serde_json::Value,
    ) -> bool {
        if held.records.is_empty() {
            return true;
        }
        // The reconstructed boundary, published rather than held back: it is
        // the sentence that explains everything under it, and behind the gap
        // marker nobody would read it. Nothing witnessed this — it is inferred
        // from the period's own first timestamp — which is exactly why it
        // is an imported record and not a lifecycle mark.
        if !self.publish_imported(
            model_id,
            transcript::boundary_body(held.records[0].at, held.unreadable_lines),
        ) {
            return false;
        }
        // How far the store actually got. The cursor is written from this and
        // never from what was intended, so a write that fails part way leaves
        // the rest owed rather than silently dropped. See
        // `transcript::advance_cursor` for why it names every record at a
        // millisecond rather than only the last.
        let mut written: Option<ImportCursor> = None;
        let mut complete = true;
        for (i, held_rec) in held.records.iter().enumerate() {
            // Before the branch, so a record behind the gap marker is stored
            // as cleanly as one sent inline.
            let body =
                crate::trace_images::without_images(body_of(held_rec, held.unanswered == Some(i)));
            let ok = if i < held.tail_from {
                self.append_imported_silently(model_id, body)
            } else {
                self.publish_imported(model_id, body)
            };
            if !ok {
                complete = false;
                break;
            }
            transcript::advance_cursor(&mut written, held_rec.at, &held_rec.uuid);
        }
        let Some(cursor) = written else {
            return false;
        };
        if let Err(err) = self
            .registry
            .with(|registry| registry.set_import_cursor(model_id, cursor))
        {
            // The words are in the trace and the note of how far we got is not,
            // so the next pick-up carries them again. A visible duplicate beats
            // a silent loss, which is the same trade the mark drain takes.
            tracing::warn!(
                model_id,
                error = %err,
                "the keyboard's words were carried into the trace and how far could not be \
                 recorded; the next pick-up will carry them again"
            );
            // And the debt stands, for the same reason: a cursor that was not
            // written cannot be resumed from, so the only honest answer is that
            // this period is not accounted for yet.
            return false;
        }
        complete
    }

    /// One imported record, delivered as well as stored. Answers whether it
    /// landed, because an import stops at its first failure rather than writing
    /// the rest of a conversation around a hole.
    fn publish_imported(&self, model_id: &str, body: serde_json::Value) -> bool {
        let channel = format!("trace/{model_id}");
        match self.publish(frame(&channel, Some(model_id), "trace", body)) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(model_id, error = %err, "an imported record could not be written to the trace");
                self.trace.notify(&self.outbox, None, "trace_store_failed");
                false
            }
        }
    }

    /// One imported record, stored and delivered to nobody. See
    /// `Outbox::append_silently`: this is what puts the held period behind the
    /// phone's own gap marker rather than in front of the operator.
    fn append_imported_silently(&self, model_id: &str, body: serde_json::Value) -> bool {
        let channel = format!("trace/{model_id}");
        match self
            .outbox
            .append_silently(&self.store, frame(&channel, Some(model_id), "trace", body))
        {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!(model_id, error = %err, "an imported record could not be written to the trace");
                self.trace.notify(&self.outbox, None, "trace_store_failed");
                false
            }
        }
    }

    /// The import, driven against a caller-supplied home rather than this
    /// daemon's own. A test cannot write into the operator's real
    /// `~/.claude/projects` to arrange a held period, and the process-wide
    /// `HOME` this daemon reads at construction is not a thing one test may
    /// change out from under another.
    ///
    /// The bound is the record's own `state_since`, which is what a pick-up
    /// captures into the obligation before `Launched` moves it — so a test
    /// naming a stopped-at stamp on the record gets the period it wrote.
    /// Requires a bound `Cp`, like every production caller: the import is the
    /// daemon's to perform.
    #[cfg(feature = "testing")]
    pub(crate) fn import_held_period_from(&self, model_id: &str, home: &Path) {
        let Ok(Some(rec)) = self.registry.with(|r| Ok(r.get(model_id).cloned())) else {
            return;
        };
        self.import_held_period(&rec, home, rec.state_since);
    }

    /// Drains every record that owes the trace anything — a mark, a held
    /// period, or both.
    ///
    /// Run from the reconciliation loop, whose **first pass is immediate**: a
    /// process that wrote an obligation and then exited — every one-shot CLI
    /// transition, `tunel-cp resume` and the conversation it picks up included —
    /// is discharged the next time the daemon starts, and so is anything left
    /// owing by a daemon that went down mid-drain. That is what the obligation
    /// buys over writing the trace where the transition happened.
    ///
    /// The registry read that picks candidates is outside the per-model gate,
    /// matching `reconcile_records` just above; each model is then re-read under
    /// its own gate, so a debt that changed in between is drained as it stands
    /// rather than as this pass remembers it.
    pub(super) fn drain_all_owed(&self) {
        let owing = self.registry.with(|registry| {
            Ok(registry
                .list()
                .into_iter()
                .filter(|rec| !rec.marks_owed.is_empty() || rec.import_owed.is_some())
                .map(|rec| rec.model_id.clone())
                .collect::<Vec<_>>())
        });
        let owing = match owing {
            Ok(owing) => owing,
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "the registry could not be read for what its residents owe the trace"
                );
                return;
            }
        };
        for model_id in owing {
            self.drain_owed(&model_id);
        }
    }
}
