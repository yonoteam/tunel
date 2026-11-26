use super::lifecycle_claims::LocalClaim;
use super::{frame, transcript, Cp};
use crate::lifecycle;
use crate::registry::{ImportCursor, Obligation, ResidentRecord, ResidentState};
use proto::frame::now_ms;
use proto::harness::Harness;
use proto::push::PushKind;
use std::path::Path;
#[cfg(feature = "testing")]
use std::sync::{Arc, Mutex};

/// A test hook called after each mark a drain writes.
#[cfg(feature = "testing")]
pub(super) type MarkHook = Arc<dyn Fn(&str, usize) + Send + Sync>;

#[cfg(feature = "testing")]
static MARK_HOOK: Mutex<Option<MarkHook>> = Mutex::new(None);

/// Gives a test access to the interval between the two registry transactions
/// of a drain. The hook is called on the draining thread with the model id and
/// the number of its marks written so far, so a hook that blocks keeps the
/// drain paused at that point.
///
/// The hook exists because that interval must be tested: `drain_marks_locked`
/// writes every pending mark and only then removes the written ones, and a
/// mark a one-shot CLI appends in between must not be lost. Producing the
/// overlap by watching the trace for the drain's first write and racing it
/// does not work: under load the first write becomes visible only after the
/// last one, so nothing interleaves and the test fails its own check that an
/// overlap happened rather than testing the behaviour it names.
///
/// **There is one hook per process, so a hook must check the model id.**
/// `cargo test` runs a test binary's tests as threads in one address space,
/// and more than one of them drains. A hook that acted for every id would
/// pause a drain belonging to another test. `None` removes the hook.
///
/// It is defined here rather than in `crate::testing` because it belongs to
/// this module's drain and is compiled only under the same feature.
#[cfg(feature = "testing")]
pub fn on_mark_written(hook: Option<MarkHook>) {
    *MARK_HOOK.lock().expect("mark hook") = hook;
}

/// Calls the hook after cloning it out of the lock. A hook that blocks, which
/// is what the hook is for, would otherwise block every other drain in the
/// process.
#[cfg(feature = "testing")]
fn mark_written(model_id: &str, written: usize) {
    let hook = MARK_HOOK.lock().expect("mark hook").clone();
    if let Some(hook) = hook {
        hook(model_id, written);
    }
}

/// Builds the trace record for one pending mark (an `Obligation`).
///
/// The record carries `state_since`, the time of the transition, which is why
/// the obligation stores it. `frame` sets `ts` when the record is written, so a
/// marker drained a minute, or a daemon restart, after the transition would
/// otherwise carry the wrong time although the registry recorded the right
/// one.
///
/// The record carries the transition's reason when there is one. The state
/// word alone does not say that a launch ended because its connection claim
/// was refused (`ConnectionRefused`, "Ended before it could be verified")
/// rather than because the harness never connected, or that a declared
/// handoff ended unconfirmed (`REASON_HANDOFF_ABANDONED`), and the trace is
/// meant to be the complete record.
///
/// A refusal carries the refused command and the reason as two closed-set
/// words and no prose. The field is named `because` rather than `reason` on
/// purpose. `reason` on a marker is a sentence the server wrote, which the
/// phone shows unchanged, and a machine word shown that way would look like a
/// fragment of source code in a conversation. The phone chooses the words a
/// person sees for a refusal from a table that fails to build when a word has
/// no entry.
fn marker_body(obligation: &Obligation) -> serde_json::Value {
    lifecycle::MarkerBody::of(
        obligation.mark,
        obligation.state_since,
        obligation.reason.clone(),
    )
    .to_body()
}

impl Cp {
    /// Writes every pending trace write of this resident's transitions (the
    /// held period from a keyboard, then the marks) and removes exactly what
    /// was written from the record.
    ///
    /// A record's `import_owed` and `marks_owed` fields hold the trace writes
    /// its transitions recorded and that are not yet written. Each entry is
    /// removed from the record once its write has succeeded.
    ///
    /// **Only the daemon drains, and the `is_bound` check enforces it.** A
    /// transition runs in whichever process performed it: the daemon for a
    /// stop or pick-up from the phone, and a one-shot `tunel-cp handoff`,
    /// `resume` or `stop --interrupt` for the others. A one-shot process must
    /// not write the trace. It opens its own per-process sequence cache and
    /// runs no dial loop, so its records reuse sequence numbers of the
    /// daemon's own records and are never delivered live. Two records at one
    /// sequence in a durable channel file make the record contradict itself,
    /// and a phone that deduplicates by sequence shows one and silently drops
    /// the other. So every transition records its pending writes, and only
    /// this function performs them. A `Cp` with no bound adapter listener was
    /// opened for a one-shot command, and returns here without writing,
    /// leaving both kinds of pending write on disk for the daemon's next pass.
    ///
    /// **The held period is written first.** It is the conversation the
    /// pick-up mark ends, so a drain that wrote the mark first would place the
    /// keyboard's messages after the record stating they were over.
    ///
    /// **Work done under the gate**, which a Stop from the phone waits behind:
    /// reading the record's own pending queue, writing its marks, and, only for
    /// a record with a pending pick-up import, reading a transcript of at most
    /// `transcript::MAX_TRANSCRIPT_BYTES`. A pick-up would perform that same
    /// transcript read under the same gate, so draining adds no new work under
    /// it. No unbounded trace read happens here.
    pub(super) fn drain_owed(&self, model_id: &str) {
        if !self.shims.is_bound() {
            return;
        }
        // The same per-model gate every other lifecycle operation takes, so two
        // daemon threads cannot drain one model at once and write its pending
        // marks twice.
        // Only the local gate is taken. It serialises with this daemon's stops,
        // not with a one-shot command in another process.
        let gate = self.lifecycle.gate(model_id);
        let draining = gate.lock();
        self.discharge_import_locked(&draining);
        if !self.marks_may_follow(model_id) {
            return;
        }
        // No held period is pending for this record, so no buffered items may
        // remain. A period partly delivered by a shim that died before sending
        // `HeldDone` is dropped here, so the next pick-up's items are not
        // appended to it.
        self.held_periods
            .lock()
            .expect("held periods")
            .remove(model_id);
        self.drain_marks_locked(&draining);
    }

    /// Whether this record's marks may be written now, or must wait for a held
    /// period that has not yet arrived.
    ///
    /// **The held period is written first.** For a transcript import the drain
    /// guarantees that by reading the file just before writing the marks. A
    /// period that arrives over the adapter socket cannot be ordered that way:
    /// the pick-up records the pending import and returns, the relaunched shim
    /// connects, and the items arrive only after its resume is answered. Every
    /// drain in between (the pick-up's own, and the one triggered by the shim's
    /// first message) would write the mark announcing a conversation whose
    /// messages are not in the trace yet, and they would then appear after
    /// it.
    ///
    /// So the answer is read from the record: a pending import on a harness
    /// whose history arrives over the socket (Codex), on a resident in
    /// `Starting` or `Running`, means a period is still coming. **The wait is
    /// bounded by the resident's state, not by a timeout.** A period that never
    /// arrives holds the mark back only until the record leaves those states,
    /// and the mark is written then. The mark is then late in a session whose
    /// record is already known to be incomplete, which is preferred to writing
    /// the announcement before the messages it announces.
    fn marks_may_follow(&self, model_id: &str) -> bool {
        let Ok(Some(rec)) = self.registry.with(|r| Ok(r.get(model_id).cloned())) else {
            // The record is forgotten or unreadable. `drain_marks_locked`
            // handles both cases itself, so this check does not hold the marks
            // back.
            return true;
        };
        !(matches!(rec.harness, Harness::Codex)
            && rec.import_owed.is_some()
            && matches!(rec.state, ResidentState::Starting | ResidentState::Running))
    }

    /// Imports the held period this record's pick-up recorded as pending, and
    /// clears the pending import only once the whole period is written.
    ///
    /// **It writes, then clears, in that order, and clears by id.** The import
    /// appends to the store and publishes, and neither may happen inside a
    /// registry transaction, so the clear is a second transaction. A crash
    /// between them imports again on the next pass rather than losing the
    /// period. The import is idempotent for that case: its cursor is written
    /// per record, so a second run imports only what the first did not.
    ///
    /// A partial import **stays pending**. A store that refuses a write in the
    /// middle of a period is the one case where clearing would silently lose
    /// messages. The cursor records how far the import got, and the next pass
    /// resumes there.
    fn discharge_import_locked(&self, held: &LocalClaim<'_>) {
        let model_id = held.model_id();
        let rec = match self
            .registry
            .with(|registry| Ok(registry.get(model_id).cloned()))
        {
            // The record was forgotten or never registered. There is nothing to
            // import.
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
            // There is no file to read. This harness's held period arrives over
            // its own protocol, which only a shim speaks, so `on_held_done`
            // clears the pending import when the period arrives, and nothing
            // here does. Looking up a transcript path for it would search the
            // operator's whole Claude history for a file that cannot exist.
            return;
        }
        if !self.import_held_period(&rec, &self.home, owed.held_since) {
            // The failure is already logged, and the operator notified where
            // needed. The import stays pending with an unchanged lower bound,
            // so the next pass resumes from the cursor the partial import
            // left.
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
    /// **It writes, then removes, across two registry transactions.** The
    /// store append and the outbox publish between them must not run inside a
    /// registry transaction. A crash between the two leaves the pending mark
    /// on disk, and the next drain writes the marker again. That is
    /// deliberate: a duplicated correct note about a session is better than a
    /// lost one. Removal is by id for a related reason: another process can
    /// append to this queue while the markers are being written, and clearing
    /// the whole queue would discard a mark that was never written.
    ///
    /// A failed write stops the drain rather than skipping to the next mark.
    /// The remaining marks stay pending, in their original order, and the
    /// operator has already been notified that the store is failing
    /// (`Trace::record_marker` notifies and deliberately never escalates to a
    /// kill, because a missing note about a resident is no reason to stop
    /// it).
    ///
    /// The work is bounded: it reads the record's own pending queue, never the
    /// trace.
    fn drain_marks_locked(&self, held: &LocalClaim<'_>) {
        let model_id = held.model_id();
        let owed = self
            .registry
            .with(|registry| Ok(registry.get(model_id).map(|rec| rec.marks_owed.clone())));
        let owed = match owed {
            Ok(Some(owed)) => owed,
            // The record was forgotten or never registered, so there is no
            // trace to mark.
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
        // The push is sent with the mark that records a confirmed end, so it
        // is sent once, by whichever drain writes and removes that mark. The
        // banner therefore waits for the trace marker to be written: a marker
        // the store refuses stops the loop above before any push is sent. The
        // push is sent only after the removal is saved, so a crash between the
        // two loses a banner rather than repeating it when the mark is written
        // again. The operator has reported repeated banners as a failure, and
        // a missing banner is the smaller one.
        for obligation in owed.iter().filter(|owed| written.contains(&owed.id)) {
            if obligation.push_exit {
                self.notify(Some(model_id), PushKind::ResidentExited);
            }
        }
    }

    /// Buffers one item of a period held at a keyboard.
    ///
    /// **Nothing is written here, which is why the period has its own end
    /// message (`HeldDone`).** The import computes over the whole period before
    /// it publishes anything: where the inline tail begins, which message got
    /// no reply, and the time for the boundary record, which is the first
    /// item's. None of those can be computed one item at a time, and items
    /// published as they arrived would flood the operator's screen with no
    /// boundary record before them.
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

    /// Handles the end of a held period: imports it, then writes the marks
    /// that were waiting for it.
    ///
    /// A period with no items is not a failure and writes no note. A pick-up of
    /// a session nobody used at a keyboard has nothing to report, and a note
    /// there would be noise, matching the behaviour for a missing transcript.
    /// A note is written for a reply that could not be read at all, and the
    /// parser of the reply decides that, not this function.
    ///
    /// The entry is removed from the buffer **before** anything can fail, so a
    /// second `HeldDone` from a retrying shim cannot import the period
    /// twice.
    pub(super) fn on_held_done(&self, model_id: &str) {
        // An absent entry is an empty period, not a missing one. A pick-up of a
        // session nobody used forwards no items, and only this message clears
        // the pending import it recorded.
        let items = self
            .held_periods
            .lock()
            .expect("held periods")
            .remove(model_id)
            .unwrap_or_default();
        // The same check `drain_owed` makes, for the same reason: only a
        // daemon may write the trace. Production never reaches it, because
        // these messages arrive on the adapter socket, which a one-shot
        // process does not bind. The check enforces that rather than relying
        // on it.
        if !self.shims.is_bound() {
            return;
        }
        // Only the local gate is taken. It serialises with this daemon's stops,
        // not with a one-shot command in another process.
        let gate = self.lifecycle.gate(model_id);
        let importing = gate.lock();
        self.import_held_items(model_id, &items);
        if !self.marks_may_follow(model_id) {
            return;
        }
        self.drain_marks_locked(&importing);
    }

    /// Imports a period held at a keyboard into the trace, from the items a
    /// resumed thread returned rather than from a file.
    ///
    /// It is the counterpart of
    /// [`import_held_period`](Self::import_held_period), and everything after
    /// the two lower bounds is shared with it, so a Codex keyboard period is
    /// shown to the operator exactly as a Claude one is.
    ///
    /// **There are two lower bounds.** The cursor stops a second pick-up from
    /// importing the same items again, and always applies. The other bound
    /// stops the *first* pick-up from importing the whole conversation the
    /// tunnel already delivered live, and is the first of these that can be
    /// computed:
    ///
    /// - The last turn observed to its end, when the period contains it. It is
    ///   exact, and it deliberately keeps the turn that was in progress when
    ///   the session went down. The tunnel received only part of that turn,
    ///   and what it received is the only copy of the model's side, so the
    ///   operator's prompt and the fact of the interruption justify a
    ///   duplicate.
    /// - Otherwise (a record stopped before any turn was recorded, or a turn
    ///   id missing from this thread's history), the time the session went
    ///   down, compared with turn times. Having no bound must not mean
    ///   "import everything", which would flood the first pick-up of an
    ///   existing resident with duplicates of a whole observed session.
    ///
    /// The pending import is cleared only once the whole period is written,
    /// and stays pending otherwise. The buffer is gone either way, so the next
    /// pick-up imports what remains from the cursor this one wrote.
    fn import_held_items(&self, model_id: &str, items: &[transcript::HeldItem]) {
        debug_assert!(
            self.shims.is_bound(),
            "import_held_items called on a Cp with no bound adapter listener -- \
             a one-shot process, which cannot deliver these records live and \
             cannot be trusted not to collide with the daemon's own sequence \
             cache for this channel"
        );
        let rec = match self.registry.with(|r| Ok(r.get(model_id).cloned())) {
            // The record was forgotten or never registered, so there is no
            // trace to import into.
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
                // The turn bound applies, and it is exact. Comparing turn
                // times as well would drop the turn that was in progress when
                // the session went down, which started before the stop and is
                // the turn whose prompt the operator most wants to see.
                Some(_) => 0,
                None => rec.import_owed.as_ref().map_or(0, |owed| owed.held_since),
            }),
            skip: cursor.map(|c| c.uuids.clone()).unwrap_or_default(),
        };
        let held = transcript::period_from_items(&items[watched_through.unwrap_or(0)..], &since);
        if !self.publish_held_period(model_id, &held, transcript::item_body) {
            // The failure is already logged, and the operator notified where
            // needed. The import stays pending and the cursor records how far
            // it got, so the next pick-up resumes there.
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

    /// Imports what was said at a keyboard into the trace, so that picking a
    /// session up shows the operator the conversation as it continued, not
    /// only the part the tunnel observed.
    ///
    /// **Some of it is shown, and the rest is only fetchable.** The last
    /// exchange (what the operator typed at the keyboard *and* the model's
    /// reply) is published, so it is visible when the session opens. The rest
    /// of the held period is appended to the store and delivered to no
    /// device, which leaves a range of sequences the phone never received.
    /// When the next live record arrives, the phone's gap detection draws the
    /// load-earlier marker over that range, and the operator fetches it only
    /// on request. Delivering it live floods a screen nobody opened, and not
    /// storing it loses the record, so both are wrong.
    ///
    /// **Every record written here is marked as imported** by its own `type`
    /// field, not by a label in the text of an observed record. The tunnel did
    /// not observe any of it happen. It read it later from another program's
    /// file, and a reader must be able to tell the two apart from a field.
    ///
    /// **It runs before the relaunched harness's first record.** The callers
    /// guarantee this, not this function: the pick-up drains before it returns,
    /// and a shim's first message triggers a drain before that message is
    /// handled. An import that ran concurrently with the new harness's first
    /// record could place the keyboard's conversation after the pick-up that
    /// ended it.
    ///
    /// **Only the daemon runs it.** Every caller is the drain, which returns
    /// early on a `Cp` with no bound adapter listener, which is a one-shot CLI
    /// process whose own sequence cache would reuse the daemon's sequence
    /// numbers on this channel. The assertion below is the same one
    /// `record_marker` carries, for the same reason: a future caller on an
    /// unbound `Cp` fails loudly in a debug build rather than silently writing
    /// two records at one sequence.
    ///
    /// `held_since` is the period's lower bound, and it comes from the pending
    /// import rather than from the record. `Launched` has already set a new
    /// `state_since` by the time this runs, and the value it replaced is the
    /// time the keyboard took over.
    ///
    /// Returns whether the whole period was written, so a caller can leave
    /// the import pending when it was not. A transcript that cannot be *read*
    /// leaves a note saying so in place of the messages, and the import is
    /// complete. A transcript that does *not exist* leaves nothing. A session
    /// has one only if it has run under this harness's configuration, and a
    /// note on every pick-up of a session nobody used at a keyboard would be
    /// noise. Both count as complete, not as failures. Only a store that
    /// refuses the writes leaves the import pending.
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
        // The later of the two lower bounds applies. The cursor stops a second
        // pick-up from importing the same messages again, and `held_since`
        // stops the first one from importing the whole conversation the tunnel
        // already observed, which is in this file too. Records already
        // imported at the cursor's own millisecond are listed by uuid rather
        // than excluded by time (see `ImportCursor::uuids`).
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

    /// Writes a held period to the trace and records how far it got, whichever
    /// route the period arrived by.
    ///
    /// **Both importers share it on purpose.** What the operator sees of a
    /// keyboard period (the boundary record that explains it, which records
    /// are inline and which are behind the gap marker, and the marking of a
    /// message with no reply) is decided here, in one place, so a thread
    /// import and a transcript import produce the same records without two
    /// implementations having to agree. Only `body_of` differs, because a
    /// transcript record is a message and a thread's item is not.
    ///
    /// Returns whether the whole period was written, so a caller can leave the
    /// import pending when it was not.
    fn publish_held_period(
        &self,
        model_id: &str,
        held: &transcript::HeldPeriod,
        body_of: impl Fn(&transcript::HeldRecord, bool) -> serde_json::Value,
    ) -> bool {
        if held.records.is_empty() {
            return true;
        }
        // The reconstructed boundary record is published, not stored silently,
        // because it explains every record after it, and behind the gap marker
        // nobody would read it. No component observed this boundary. It is
        // inferred from the period's first timestamp, which is why it is an
        // imported record and not a lifecycle mark.
        if !self.publish_imported(
            model_id,
            transcript::boundary_body(held.records[0].at, held.unreadable_lines),
        ) {
            return false;
        }
        // How far the store actually got. The cursor is written from this, never
        // from what was intended, so a write that fails part way leaves the
        // rest pending rather than silently dropped. `transcript::advance_cursor`
        // explains why it lists every record at a millisecond rather than only
        // the last.
        let mut written: Option<ImportCursor> = None;
        let mut complete = true;
        for (i, held_rec) in held.records.iter().enumerate() {
            // Images are removed before the branch, so a record behind the gap
            // marker is stored the same way as one sent inline.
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
            // The messages are in the trace but the cursor is not saved, so the
            // next pick-up imports them again. A visible duplicate is better
            // than a silent loss, the same choice the mark drain makes.
            tracing::warn!(
                model_id,
                error = %err,
                "the keyboard's words were carried into the trace and how far could not be \
                 recorded; the next pick-up will carry them again"
            );
            // The import also stays pending, for the same reason: an unsaved
            // cursor cannot be resumed from, so this period is not yet
            // complete.
            return false;
        }
        complete
    }

    /// Stores and delivers one imported record. Returns whether it was
    /// written, because an import stops at its first failure rather than
    /// writing the rest of a conversation with a record missing.
    fn publish_imported(&self, model_id: &str, body: serde_json::Value) -> bool {
        let channel = format!("trace/{model_id}");
        match self.publish(frame(&channel, Some(model_id), "trace", body)) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(model_id, error = %err, "an imported record could not be written to the trace");
                self.trace
                    .notify(&self.outbox, None, PushKind::TraceStoreFailed);
                false
            }
        }
    }

    /// Stores one imported record and delivers it to no device. Through
    /// `Outbox::append_silently`, this places the held period behind the
    /// phone's gap marker rather than on the operator's screen.
    fn append_imported_silently(&self, model_id: &str, body: serde_json::Value) -> bool {
        let channel = format!("trace/{model_id}");
        match self
            .outbox
            .append_silently(&self.store, frame(&channel, Some(model_id), "trace", body))
        {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!(model_id, error = %err, "an imported record could not be written to the trace");
                self.trace
                    .notify(&self.outbox, None, PushKind::TraceStoreFailed);
                false
            }
        }
    }

    /// Runs the import against a home directory the caller supplies rather
    /// than this daemon's own. A test cannot write into the operator's real
    /// `~/.claude/projects` to set up a held period, and one test must not
    /// change the process-wide `HOME` this daemon reads at construction while
    /// another test runs.
    ///
    /// The lower bound is the record's own `state_since`, which a pick-up
    /// copies into the pending import before `Launched` changes it, so a test
    /// that sets a stop time on the record gets the period it wrote. It
    /// requires a bound `Cp`, like every production caller, because only the
    /// daemon performs imports.
    #[cfg(feature = "testing")]
    pub(crate) fn import_held_period_from(&self, model_id: &str, home: &Path) {
        let Ok(Some(rec)) = self.registry.with(|r| Ok(r.get(model_id).cloned())) else {
            return;
        };
        self.import_held_period(&rec, home, rec.state_since);
    }

    /// Drains every record with a pending trace write: a mark, a held period,
    /// or both.
    ///
    /// The reconciliation loop calls it, and its **first pass runs at once**.
    /// Pending writes recorded by a process that then exited (every one-shot
    /// CLI transition, including `tunel-cp resume` and the conversation it
    /// picks up) are written the next time the daemon starts, as are any left
    /// by a daemon that stopped in the middle of a drain. Recording pending
    /// writes, rather than writing the trace where the transition happened,
    /// exists to make that possible.
    ///
    /// The registry read that selects candidates runs outside the per-model
    /// gate, as `reconcile_records` does. Each model is then read again under
    /// its own gate, so a pending write that changed in between is drained in
    /// its current form rather than as this pass read it.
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

#[cfg(test)]
mod tests {
    use super::marker_body;
    use crate::lifecycle::MarkKind;
    use crate::registry::Obligation;
    use proto::link::{RefusalReason, RefusedCommand};

    fn obligation(mark: MarkKind, state_since: u64, reason: Option<&str>) -> Obligation {
        Obligation {
            id: "o1".to_string(),
            mark,
            reason: reason.map(str::to_string),
            state_since,
            push_exit: false,
        }
    }

    /// The expected bytes are written out, so a change to how a marker body is
    /// built fails here instead of changing what a phone reads in a trace.
    #[test]
    fn marker_body_writes_these_bytes() {
        assert_eq!(
            marker_body(&obligation(MarkKind::Stopped, 1, None)),
            serde_json::json!({"type": "tunel", "subtype": "stopped", "state_since": 1u64}),
        );
        assert_eq!(
            marker_body(&obligation(
                MarkKind::Unreachable,
                2,
                Some("Lost contact — may still be running"),
            )),
            serde_json::json!({
                "type": "tunel", "subtype": "unreachable", "state_since": 2u64,
                "reason": "Lost contact — may still be running",
            }),
        );
        assert_eq!(
            marker_body(&obligation(
                MarkKind::Refused {
                    command: RefusedCommand::Stop,
                    because: RefusalReason::MissingField,
                },
                3,
                None,
            )),
            serde_json::json!({
                "type": "tunel", "subtype": "refused", "command": "stop",
                "because": "missing_field", "state_since": 3u64,
            }),
        );
    }
}
