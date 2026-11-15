import { parseDeployCard, parseDeployResult, type DeployTarget } from '../frame-body.js';
import type { Transition } from './types.js';

/** A build staged in quarantine, as this slice holds it — the same fields
 *  `parseDeployCard` reads off the wire, kept here rather than re-imported
 *  from `views/deploy.ts`'s `DeployCardView`: the model tree does not import
 *  a view module (`FilesState`'s own doc comment states the same rule), so
 *  the two are free to diverge the moment either side needs to, and today
 *  they are field-for-field identical by construction. `app.ts`'s render
 *  call site is where the compiler checks the two agree. */
export interface DeployCard {
  request_id: string;
  bundle_sha256: string;
  short_hash: string;
  serial: number;
  targets: DeployTarget[];
  staged_at: number;
  expires_at: number;
  provenance: string;
  claimed_commit?: string;
  claimed_summary?: string;
  watchdog?: boolean;
  previous_rollback_failed?: boolean;
}

/** What became of an install this device — or another one — approved. Mirrors
 *  `parseDeployResult`'s own output, for `DeployCard`'s reasons above. */
export interface DeployResult {
  request_id: string;
  serial: number;
  outcome: string;
  message: string;
  candidate_build?: string;
  reason?: string;
  outstanding_rollback_failure?: boolean;
}

/** The deploy overlay's whole state: the build currently staged (if any), the
 *  fingerprint a ceremony most recently showed, what became of the last
 *  install this device approved, and this device's own PIN-attempt state.
 *
 *  `fingerprint` is unrelated to `card`/`result` — it answers a `deploy_enroll`
 *  this device sent, not a staged build — but lives on the same slice because
 *  both are the deploy overlay's business and nothing else's.
 *
 *  `verifying`/`pinError` describe *this device's own, local* PIN attempt —
 *  nothing has necessarily left the device while `verifying` is true, and
 *  `pinError` is set without anything reaching the wire at all when the PIN
 *  fails to unwrap the stored key. They are set directly by `app.ts`'s
 *  `onDeployApprove`, not through a `ConnEvent`, because unwrapping a PIN is
 *  local, asynchronous work with no frame on either side of it — the same
 *  reason `alerts.ts`'s `pushed` is written from the composition point
 *  rather than from an event. */
export interface DeployState {
  readonly card: DeployCard | null;
  readonly result: DeployResult | null;
  readonly fingerprint: string | null;
  readonly verifying: boolean;
  readonly pinError: boolean;
  /** Whether this device currently holds a wrapped deploy key in storage —
   *  read once at startup (`loadDeployKey`, applied through `deployKeyRestored`
   *  below) and flipped the moment a fresh enrolment persists a new one
   *  (`enrollSent`). Drives the header control's own label: a device with no
   *  key offers to create one, a device that already has one offers to
   *  replace it. */
  readonly hasKey: boolean;
  /** Where the stored key is in its setup, from the marks kept beside it:
   *  `none` (no key), `unsent` (the server has not echoed it yet),
   *  `unconfirmed` (echoed, and the operator has not tapped Done), or `set`
   *  (done, or a key stored by an older build, which carries no marks). */
  readonly keyStage: KeyStage;
  /** The stored key's public half as hex text, when the key carries one. */
  readonly keyPublicHex: string | null;
  /** The fingerprint this device computed from its own public key. The
   *  server's echo is only ever compared with it, never shown in its place. */
  readonly ownFingerprint: string | null;
  /** True from the moment a chosen PIN is submitted — wrapping the freshly
   *  generated key under it, saving it, and sending `deploy_enroll` — until
   *  either a fingerprint answers it or the wait is given up on. Argon2id is
   *  real, measurable latency, the same reason `verifying` exists for the
   *  approve flow; this is that flow's enrolment-side twin, kept as its own
   *  field because the two ceremonies (approve an offered build, enrol a new
   *  key) are otherwise independent and can be mid-flight at once. */
  readonly enrollBusy: boolean;
  /** The busy state is sending a stored key again (K10), not creating one
   *  (K3). Read only while `enrollBusy` holds. */
  readonly enrollResend: boolean;
  /** The Argon2id completion fraction (`0..1`) while wrapping the freshly
   *  generated key, or `null` once wrapping has finished and the ceremony is
   *  only waiting on the server's answer — a distinct message from "still
   *  computing", so the header does not show a percentage frozen at 100
   *  while it is really the network being waited on. */
  readonly enrollProgress: number | null;
  /** Set on a local failure that never reached another device or the server
   *  — wrapping itself throwing, or giving up on a fingerprint that never
   *  arrived — and cleared the moment a fresh attempt starts. A PIN not
   *  matching its own confirmation is caught in the view before this slice
   *  is ever touched (see `views/deploy-enroll.ts`), the same way the digits-
   *  only rule is enforced there rather than here. */
  readonly enrollError: string | null;
  /** The nonce `conn.sendDeployEnroll` minted for the send currently in
   *  flight — or `null` when no attempt has sent anything yet (still
   *  wrapping) or the last one to send has since given up. A
   *  `deploy_fingerprint` naming any other nonce, including a genuine but
   *  *late* answer to a superseded attempt, is ignored rather than applied:
   *  `conn.ts`'s own correlation (`pendingDeployEnrolls`) answers "was this
   *  device waiting on this nonce at all", not "is this the attempt the
   *  operator is looking at right now" — the two can diverge the instant a
   *  second attempt starts before the first one's own answer arrives, or
   *  once a give-up has stopped considering the first one current at all.
   *  This is the same shape `noteApprovalAck` (`conn.ts`) already uses to
   *  keep a decision's own ack from landing on the wrong card. */
  readonly pendingNonce: string | null;
  /** Which enrolment attempt is the current one: counted up by each submit
   *  and each resend that is not refused for an attempt already in flight.
   *  Every outcome the shell reports names the attempt it belongs to, and
   *  only the current attempt's outcomes, while it is still busy, change
   *  anything: a wrap, a save, a send or a deadline left over from an attempt
   *  the operator has moved past cannot reach the ceremony on screen. */
  readonly enrollAttempt: number;
  /** The request this device approved on a card that carries `watchdog`,
   *  from the moment its `deploy_response` went out until any result for
   *  that request arrives. The updater publishes nothing between the
   *  approval and `awaiting_commit`, which comes only after both restarts
   *  return; without this the card would read as unapproved, slide and PIN
   *  armed again, for that whole interval. Local to this device: another
   *  device sees the card until the result reaches it. `null` on a card from
   *  an older updater, which publishes no `awaiting_commit` at all. */
  readonly checking: string | null;
  /** Request ids whose "Update installed" result this device has already
   *  drawn once, oldest first, at most `INSTALLED_SEEN_KEEP`. Persisted by
   *  the shell (`remember-installed`) and handed back at startup, so a reload
   *  or a later connection does not show that result again. */
  readonly installedSeen: readonly string[];
  /** The request whose installed result has arrived and has not yet been
   *  drawn on a visible landing. Nothing is remembered and no clock runs for
   *  it: an operator inside a conversation, or a backgrounded page, has not
   *  seen it. Not persisted. */
  readonly installedPending: string | null;
  /** The request whose installed result is on screen right now, until
   *  `installedExpired`. Not persisted: after a reload nothing is showing. */
  readonly installedShowing: string | null;
  /** The request this device sent an approval for, whether or not its updater
   *  has a watchdog. Only a card nobody acted on leaves by its own clock. */
  readonly approvedRequest: string | null;
  /** The request whose clock ran out while a PIN was still being checked. If
   *  that attempt fails locally, the card leaves then. */
  readonly lapsed: string | null;
}

export type KeyStage = 'none' | 'unsent' | 'unconfirmed' | 'set';

/** What the server echoed did not match the key this device sent. */
export const KEY_MISMATCH = 'The server recorded a different key. Set up the key again.';

/** Generating, wrapping or saving a new key failed on this device. */
export const KEY_NOT_CREATED = 'The key could not be created. Try again.';

/** How long the green "Update installed" result stays up after it is first
 *  drawn. Long enough to read three words and see that the deploy landed,
 *  short enough that it is gone before the operator has put the phone down;
 *  the operator ruled that it must not linger. Red and yellow results are not
 *  timed at all. */
export const INSTALLED_VISIBLE_MS = 5000;

/** How long the app waits for the server to echo a sent deploy key before
 *  offering to send it again. Generous relative to an ordinary round trip —
 *  this is a link that may be reconnecting, not a stalled request to retry
 *  aggressively — but not unbounded: a phone with no path to the server at
 *  all must eventually say so rather than leave the wait on screen with
 *  nothing behind it. */
export const ENROLL_FINGERPRINT_TIMEOUT_MS = 20_000;

/** How many request ids are remembered. A device is shown one installed
 *  result per deploy, so a handful covers every replay a reconnect can bring
 *  back; the cap only keeps the stored list from growing for ever. */
export const INSTALLED_SEEN_KEEP = 8;

export const initialDeploy: DeployState = {
  card: null, result: null, fingerprint: null, verifying: false, pinError: false,
  hasKey: false, keyStage: 'none', keyPublicHex: null, ownFingerprint: null, enrollBusy: false, enrollResend: false, enrollProgress: null, enrollError: null, pendingNonce: null,
  enrollAttempt: 0, checking: null, installedSeen: [], installedPending: null, installedShowing: null,
  approvedRequest: null, lapsed: null,
};

/** The result to draw: an installed one only while it is the one showing. */
export function visibleResult(s: DeployState): DeployResult | null {
  const r = s.result;
  if (!r) return null;
  return r.outcome !== 'installed' || s.installedShowing === r.request_id
    || s.installedPending === r.request_id ? r : null;
}

/** The timer asked for by `expire-installed` has run out. */
export function installedExpired(s: DeployState, requestId: string): DeployState {
  return s.installedShowing === requestId ? { ...s, installedShowing: null } : s;
}

/** An installed result has arrived. It is only made drawable here: the id is
 *  remembered and the clock started by `installedDrawn`, once the line is
 *  actually on a visible landing. One already pending, showing (a replay) or
 *  seen (a reload, a later visit) changes nothing. */
function noteInstalled(next: DeployState, prev: DeployState, r: DeployResult): Transition<DeployState> {
  if (r.outcome !== 'installed' || prev.installedShowing === r.request_id
    || prev.installedPending === r.request_id || prev.installedSeen.includes(r.request_id)) {
    return { state: next, effects: [] };
  }
  return { state: { ...next, installedPending: r.request_id }, effects: [] };
}

/** The shell found the installed line on a visible landing. The first time,
 *  that remembers the id and starts the clock; every later call is a no-op. */
export function installedDrawn(s: DeployState): Transition<DeployState> {
  const id = s.installedPending;
  if (id === null || s.result?.request_id !== id || s.result.outcome !== 'installed') {
    return { state: s, effects: [] };
  }
  const ids = [...s.installedSeen, id].slice(-INSTALLED_SEEN_KEEP);
  return {
    state: { ...s, installedSeen: ids, installedPending: null, installedShowing: id },
    effects: [
      { kind: 'remember-installed', ids },
      { kind: 'expire-installed', request_id: id, after_ms: INSTALLED_VISIBLE_MS },
    ],
  };
}

/** Validates and applies a `deploy_card` frame, mirroring `applySnapshot` in
 *  `model/activity.ts`: `ok` reports which happened so the composition point
 *  can fan out without re-parsing, and a failure's `effects` already carries
 *  the ready-made `report-error` message.
 *
 *  A card naming a different `request_id`/`serial` than the one already held
 *  is a fresh staging attempt — a cancel-and-restage, or simply the first
 *  card of the session — and resets this device's own PIN-attempt state and
 *  whatever result was showing for the superseded request; a re-delivery of
 *  the *same* card (a reconnect replaying the ring) leaves them untouched,
 *  since neither describes anything that has changed. */
export function cardReceived(s: DeployState, body: unknown): Transition<DeployState> & { ok: boolean } {
  const parsed = parseDeployCard(body);
  if (!parsed.ok) {
    return {
      state: s,
      effects: [{ kind: 'report-error', message: `a staged build could not be read: ${parsed.reason}` }],
      ok: false,
    };
  }
  const card = parsed.value;
  const isNewRequest = !s.card || s.card.request_id !== card.request_id || s.card.serial !== card.serial;
  return {
    state: {
      ...s, card,
      ...(isNewRequest ? { result: null, verifying: false, pinError: false, checking: null, approvedRequest: null, lapsed: null } : {}),
    },
    // The expiry effect keeps a card nobody can approve any more off the
    // screen when the updater never says a staged build was cancelled. It
    // carries the card's lifetime, not its `expires_at`: the shell counts that
    // from the moment the card arrives, so a phone clock that disagrees with
    // the server's cannot take a live card away or keep a dead one.
    effects: isNewRequest
      ? [{ kind: 'expire-deploy-card', request_id: card.request_id, lifetime_ms: card.expires_at - card.staged_at }]
      : [],
    ok: true,
  };
}

/** The card's lifetime ran out: it leaves the screen with nothing drawn in
 *  its place. Only a card nobody has acted on leaves: not while a PIN is being
 *  checked (it leaves afterwards if that attempt fails), not once an approval
 *  went out (it leaves afterwards if that approval is refused), and not while
 *  the install is being checked. A card already replaced is left alone. */
export function deployCardExpired(s: DeployState, requestId: string): DeployState {
  if (s.card?.request_id !== requestId) return s;
  if (s.verifying) return { ...s, lapsed: requestId };
  // An approval is out: the clock is noted, and the card leaves when the
  // answer arrives if that answer leaves it (a refusal, `resultReceived`).
  if (s.checking === requestId || s.approvedRequest === requestId) {
    return s.lapsed === requestId ? s : { ...s, lapsed: requestId };
  }
  if (s.result?.request_id === requestId && s.result.outcome === 'awaiting_commit') return s;
  return { ...s, card: null, verifying: false, pinError: false };
}

/** Validates and applies a `deploy_result` frame. A refusal is applied only
 *  to the card it names: it answers an approval sent from that card, so with
 *  no card, or another one, held it is ignored. Any other result that answers
 *  a request other than the card currently on screen is decided by serial.
 *  An older one (`serial < card.serial`) is dropped: a stale answer to a
 *  superseded card must not overwrite what the operator is looking at, the
 *  same correlation `noteApprovalAck` in `conn.ts` holds an ack to. One at
 *  the card's serial or later is news about a deploy this card did not
 *  start — another device approved a newer build, or this card expired or
 *  was cancelled and another was installed — so it supersedes the card: the
 *  card is cleared and the result kept, and the app draws it as a status
 *  line. Dropping it hid every such result, the failed-rollback warning
 *  included, for as long as the stale card stayed in memory.
 *
 *  With no card held the result is kept, and drawn as a status line. That is
 *  the ordinary case after a deploy: the app reloads onto the new build, the
 *  stage has been consumed, and what the replay carries is a result with no
 *  card before it. */
export function resultReceived(s: DeployState, body: unknown): Transition<DeployState> & { ok: boolean } {
  const parsed = parseDeployResult(body);
  if (!parsed.ok) {
    return {
      state: s,
      effects: [{ kind: 'report-error', message: `a deploy result could not be read: ${parsed.reason}` }],
      ok: false,
    };
  }
  const result = parsed.value;
  // The updater says the staged build is gone (cancelled or expired). It ends
  // that card and is never drawn as a line; for any other card, or none, it
  // changes nothing.
  if (result.outcome === 'withdrawn') {
    if (s.card?.request_id !== result.request_id || s.checking === result.request_id) {
      return { state: s, effects: [], ok: true };
    }
    return { state: { ...s, card: null, result: null, verifying: false, pinError: false }, effects: [], ok: true };
  }
  // A refusal answers an approval sent from the card on screen, and only that.
  // `tunneld` keeps every result in its ring and sends it to every device, so
  // without this a refusal replayed after a reload, or one meant for another
  // device, was drawn as a line with no card and no way to put it away.
  if (result.outcome === 'refused' && s.card?.request_id !== result.request_id) {
    return { state: s, effects: [], ok: true };
  }
  if (s.card && s.card.request_id !== result.request_id) {
    if (result.serial < s.card.serial) return { state: s, effects: [], ok: true };
    const t = noteInstalled({ ...s, card: null, result, verifying: false, pinError: false, checking: null }, s, result);
    return { ...t, ok: true };
  }
  // An outcome that settles the card's own request ends the card, and the
  // result is drawn alone, as it is for a device that connects after the
  // deploy. Kept, the card fell back to its approve control once the
  // installed line was hidden, offering an installed build again.
  if (s.card && SETTLES_REQUEST.has(result.outcome)) {
    const t = noteInstalled({
      ...s, card: null, result, verifying: false, pinError: false, checking: null, approvedRequest: null, lapsed: null,
    }, s, result);
    return { ...t, ok: true };
  }
  // A refusal is the answer to this device's approval, so the card's own
  // lifetime may retire it again. If that lifetime ran out while the answer
  // was awaited, the card simply leaves now, with no line in its place: a
  // refusal drawn without its card has no × and would stay until a reload.
  // A refusal that can be retried keeps the card until its clock runs out.
  if (result.outcome === 'refused' && s.card) {
    if (s.lapsed === result.request_id) {
      return { state: { ...s, card: null, result: null, verifying: false, pinError: false, checking: null, approvedRequest: null, lapsed: null }, effects: [], ok: true };
    }
    return { state: { ...s, result, verifying: false, checking: null, approvedRequest: null }, effects: [], ok: true };
  }
  const t = noteInstalled({ ...s, result, verifying: false, checking: null }, s, result);
  return { ...t, ok: true };
}

/** Outcomes after which nothing more happens to a request: its card is over. */
const SETTLES_REQUEST: ReadonlySet<string> = new Set(['installed', 'rolled_back', 'rollback_failed']);

/** Records the fingerprint a `deploy_enroll` ceremony was answered with, and
 *  retires the busy/progress state the enrolment ceremony was showing —
 *  this is the answer it was waiting on.
 *
 *  `nonce` is checked against `s.pendingNonce` first, and a mismatch leaves
 *  the state exactly as it was — `Conn`'s own correlation
 *  (`pendingDeployEnrolls`) only proves this device once sent the nonce
 *  being answered, not that it is still the attempt on screen. A superseded
 *  attempt's own late answer, or one arriving after a give-up cleared
 *  `pendingNonce` to `null`, must not resurrect `enrollBusy` out from under
 *  a *different* attempt that is still legitimately waiting, or show the
 *  operator a fingerprint for a key a later attempt has since overwritten in
 *  storage. Everything else about a correlated answer is record-only, like
 *  `pushResult` in `model/alerts.ts`. */
export function fingerprintReceived(s: DeployState, fingerprint: string, nonce: string): DeployState {
  if (s.pendingNonce === null || nonce !== s.pendingNonce) return s;
  // The echo is checked against what this device computed from its own key,
  // and only that is ever drawn. A different echo means the server holds some
  // other key: the fingerprint it names is not shown, because showing it would
  // invite the operator to trust it at the computer.
  if (s.ownFingerprint !== null) {
    if (fingerprint !== s.ownFingerprint) {
      return {
        ...s, fingerprint: null, enrollBusy: false, enrollProgress: null, pendingNonce: null,
        enrollError: KEY_MISMATCH, hasKey: false, keyStage: 'none',
        // The stored key is cleared too (`forget-deploy-key`, raised beside
        // this in `app-model.ts`), so a reload agrees with this screen.
        keyPublicHex: null, ownFingerprint: null,
      };
    }
    return {
      ...s, fingerprint: s.ownFingerprint, keyStage: 'unconfirmed',
      enrollBusy: false, enrollProgress: null, enrollError: null, pendingNonce: null,
    };
  }
  // Belt and suspenders alongside the nonce check above: a matching nonce
  // should mean `enrollError` is already null (`enrolling` clears it at the
  // start of the very attempt whose nonce just matched), but a settled
  // fingerprint must never share a screen with "No answer from the server
  // yet" regardless of how that invariant might erode later.
  return { ...s, fingerprint, enrollBusy: false, enrollProgress: null, enrollError: null };
}

/** What startup read from storage, with the marks a new key carries.
 *
 *  `null` is no key. A key with no public half was stored by an older build
 *  and reads as set up, as it always has. `sent` false is a key the server
 *  has not echoed, which is offered again as it is. `sent` true without
 *  `done` is the fingerprint step the operator has not finished, which is
 *  shown again with the fingerprint this device computes. */
export function deployKeyRestored(
  s: DeployState,
  stored: { public_hex?: string; sent?: boolean; done?: boolean; fingerprint?: string } | null,
): DeployState {
  if (stored === null) return { ...s, hasKey: false, keyStage: 'none', keyPublicHex: null, ownFingerprint: null };
  if (stored.public_hex === undefined || stored.fingerprint === undefined) {
    return { ...s, hasKey: true, keyStage: 'set', keyPublicHex: null, ownFingerprint: null };
  }
  const base = { ...s, hasKey: true, keyPublicHex: stored.public_hex, ownFingerprint: stored.fingerprint };
  if (stored.sent !== true) return { ...base, keyStage: 'unsent', fingerprint: null };
  if (stored.done !== true) return { ...base, keyStage: 'unconfirmed', fingerprint: stored.fingerprint };
  return { ...base, keyStage: 'set', fingerprint: null };
}

/** The operator tapped Done after typing the fingerprint at the computer. */
export function deployKeyDone(s: DeployState): DeployState {
  return { ...s, keyStage: 'set', fingerprint: null, enrollError: null };
}

/** The key is saved and was not, or could not be, sent, or nothing echoed it
 *  in time. It stays on this device and is offered for sending again. */
export function enrollUnsent(s: DeployState): DeployState {
  return {
    ...s, enrollBusy: false, enrollProgress: null, enrollError: null, pendingNonce: null,
    keyStage: s.keyPublicHex !== null ? 'unsent' : s.keyStage,
  };
}

/** Nothing will echo the enrolment sent under `nonce`: the server refused it.
 *  Gives exactly what the fingerprint deadline gives, and only while that
 *  enrolment is still the one being waited on, so a refusal of an attempt the
 *  operator has already left changes nothing. */
export function enrollUnanswered(s: DeployState, nonce: string): DeployState {
  if (!s.enrollBusy || s.pendingNonce !== nonce) return s;
  return enrollUnsent(s);
}

/** Sending the stored key again: busy until the echo, with nothing created. */
export function resending(s: DeployState): DeployState {
  return {
    ...s, enrollBusy: true, enrollResend: true, enrollProgress: null, enrollError: null, fingerprint: null, pendingNonce: null,
  };
}

/** A chosen PIN has been submitted and the ceremony now has real work in
 *  flight: generating the key, wrapping it under the PIN, saving it, and
 *  sending it. Clears whatever the *previous* ceremony left behind — an
 *  error from a failed attempt, or a fingerprint from a completed one — so
 *  a device reopening the panel for a fresh attempt is not shown a stale
 *  result from the last one while this one is still running. */
export function enrolling(s: DeployState): DeployState {
  return {
    ...s, enrollBusy: true, enrollResend: false, enrollProgress: 0, enrollError: null, fingerprint: null, pendingNonce: null,
  };
}

/** A chosen PIN was submitted: a new attempt, unless one is already in
 *  flight, in which case nothing changes and the shell starts no second key. */
export function enrollSubmitted(s: DeployState): DeployState {
  if (s.enrollBusy) return s;
  return { ...enrolling(s), enrollAttempt: s.enrollAttempt + 1 };
}

/** The stored key is to be sent again: a new attempt, unless one is already
 *  in flight or there is no stored public half to send. */
export function resendSubmitted(s: DeployState): DeployState {
  if (s.enrollBusy || s.keyPublicHex === null) return s;
  return { ...resending(s), enrollAttempt: s.enrollAttempt + 1 };
}

/** Whether an outcome reported for `attempt` may change the ceremony: it is
 *  the current attempt, and that attempt has not already ended. */
export function enrollCurrent(s: DeployState, attempt: number): boolean {
  return s.enrollBusy && attempt === s.enrollAttempt;
}

/** The current attempt's deadline for the server's echo ran out. The same
 *  outcome a refusal of that send gives (`enrollUnanswered`): the key stays
 *  and is offered for sending again. */
export function enrollExpired(s: DeployState, attempt: number): DeployState {
  if (!enrollCurrent(s, attempt) || s.pendingNonce === null) return s;
  return enrollUnanswered(s, s.pendingNonce);
}

/** The Argon2id wrap this ceremony is running has advanced. Applied through
 *  `coalesceRerender` at the call site (`app.ts`), not on every tick — see
 *  that call site's own comment — so this itself does nothing but record the
 *  fraction. */
export function enrollProgressed(s: DeployState, fraction: number): DeployState {
  return { ...s, enrollProgress: fraction };
}

/** The freshly wrapped key is saved to storage — this device now genuinely
 *  holds a key regardless of what happens next, which is why `hasKey` flips
 *  here rather than waiting for `deploy_enroll` to be sent, let alone
 *  answered: a save can succeed while the send that follows it fails (no
 *  transport), and `hasKey` describes local storage, not the network. Kept
 *  separate from `enrollSent` below for exactly that reason — the two used
 *  to be one reducer, which meant a send failure left `hasKey` wrongly
 *  `false` beside a message that, read together, claimed the key had never
 *  been created at all. */
export function enrollKeySaved(
  s: DeployState, key?: { publicHex: string; fingerprint: string },
): DeployState {
  if (!key) return { ...s, hasKey: true };
  return {
    ...s, hasKey: true, keyStage: 'unsent', keyPublicHex: key.publicHex, ownFingerprint: key.fingerprint,
  };
}

/** `deploy_enroll` is genuinely on the wire under `nonce` — the ceremony is
 *  now waiting on the server's answer rather than on Argon2id, a distinct
 *  phase the header reads off `enrollProgress` being `null` while
 *  `enrollBusy` still holds. */
export function enrollSent(s: DeployState, nonce: string): DeployState {
  return { ...s, enrollProgress: null, pendingNonce: nonce };
}

/** A local failure that never reached the server: wrapping itself threw, or
 *  nothing answered `deploy_enroll` before the wait was given up on. Not a
 *  server refusal — there is no such answer for this action — so this only
 *  ever comes from this device's own side.
 *
 *  Clears `pendingNonce`: once this device has given up on an attempt, an
 *  answer that still names its nonce — a genuine one, merely late — must no
 *  longer be treated as current. Without this, `fingerprintReceived`'s own
 *  nonce check would keep matching a nonce this state no longer considers
 *  live, and a stale success could resurrect `enrollBusy: false` with a
 *  fingerprint for a key a later attempt has since overwritten. */
export function enrollFailed(s: DeployState, message: string): DeployState {
  return { ...s, enrollBusy: false, enrollProgress: null, enrollError: message, pendingNonce: null };
}

/** This device has just submitted a PIN and is unwrapping its deploy key —
 *  real, measurable Argon2id latency, not something to leave the approve
 *  control looking merely unresponsive. Clears any earlier PIN error: a
 *  fresh attempt gets a fresh verdict, not the last one's banner sitting
 *  underneath it. */
export function approving(s: DeployState): DeployState {
  return { ...s, verifying: true, pinError: false };
}

/** The submitted PIN unwrapped the deploy key and a `deploy_response` went
 *  out. Whether the *server* accepts it arrives later, as a `deploy_result`
 *  (`resultReceived`); this retires the local verifying/error state, and on
 *  a card whose updater has a watchdog it holds `checking` for the request
 *  until that result comes. A card from an older updater keeps the old
 *  behaviour: nothing is held. */
export function approved(s: DeployState): DeployState {
  const checking = s.card?.watchdog ? s.card.request_id : null;
  return { ...s, verifying: false, pinError: false, checking, approvedRequest: s.card?.request_id ?? null };
}

/** The submitted PIN failed to unwrap this device's stored deploy key.
 *  Nothing reached the wire — `Conn.sendDeployResponse` returns `null` before
 *  ever building a frame — so this is purely local state, not a server
 *  refusal. */
export function pinFailed(s: DeployState): DeployState {
  if (s.card && s.lapsed === s.card.request_id) {
    return { ...s, card: null, verifying: false, pinError: false, lapsed: null };
  }
  return { ...s, verifying: false, pinError: true };
}

// ------------------------------------------------- confirming a new build

/** What this connection has seen that decides whether this app confirms a
 *  deploy. Held per connection and never stored: a reload starts from
 *  `initialCommitWatch` and re-derives all of it from the replay.
 *
 *  The three conditions are the ones that make a confirmation mean "the new
 *  daemons and the new app work": the updater publishes `awaiting_commit`
 *  only after both restarts, so the connection that sees it is to the new
 *  `tunneld`; a `models` frame on it shows the new control plane answering;
 *  and the build id equal to `candidate_build` shows the new app loaded. */
export interface CommitWatch {
  /** The request the updater is waiting on, as last seen on this connection,
   *  or null once a later result settled it. */
  readonly awaiting: { readonly request_id: string; readonly candidate_build: string } | null;
  readonly models: boolean;
  /** A commit for `awaiting` has gone out on this connection. */
  readonly committed: boolean;
  /** This connection has already asked to move to `awaiting`'s build. */
  readonly moved: boolean;
}

export const initialCommitWatch: CommitWatch = { awaiting: null, models: false, committed: false, moved: false };

/** What the shell is asked to do. `load-candidate` is never a commit: an app
 *  on another build cannot speak for the new one. */
export type CommitStep =
  | { kind: 'send-deploy-commit'; request_id: string }
  | { kind: 'load-candidate'; build: string };

/** A new connection is live. Nothing seen on the last one counts here: a
 *  commit is owed once per qualifying connection, and the request may have
 *  settled while the link was down. */
export function commitConnected(_w: CommitWatch): CommitWatch {
  return initialCommitWatch;
}

/** Folds one frame from the current connection into the watch, and says
 *  what, if anything, the shell should do because of it. */
export function commitSaw(
  w: CommitWatch, f: { channel: string; type: string; body?: unknown }, buildId: string,
): { watch: CommitWatch; steps: CommitStep[] } {
  let next = w;
  if (f.channel === 'control' && f.type === 'models') next = { ...next, models: true };
  if (f.channel === 'update' && f.type === 'deploy_result') {
    const parsed = parseDeployResult(f.body);
    if (parsed.ok) {
      const r = parsed.value;
      if (r.outcome === 'awaiting_commit' && r.candidate_build) {
        const same = next.awaiting?.request_id === r.request_id
          && next.awaiting.candidate_build === r.candidate_build;
        if (!same) {
          next = {
            ...next, awaiting: { request_id: r.request_id, candidate_build: r.candidate_build },
            committed: false, moved: false,
          };
        }
      } else {
        // Any other word is the latest state, and it is not "waiting".
        next = { ...next, awaiting: null, committed: false, moved: false };
      }
    }
  }
  const steps: CommitStep[] = [];
  const a = next.awaiting;
  if (a && a.candidate_build === buildId) {
    if (next.models && !next.committed) {
      steps.push({ kind: 'send-deploy-commit', request_id: a.request_id });
      next = { ...next, committed: true };
    }
  } else if (a && !next.moved) {
    steps.push({ kind: 'load-candidate', build: a.candidate_build });
    next = { ...next, moved: true };
  }
  return { watch: next, steps };
}

/** What `moveToCandidate` needs from the page, injected so it can be tested
 *  without a browser. */
export interface CandidateEnv {
  hasController(): boolean;
  /** `registration.update()`: with a controller, the new worker installs,
   *  claims the page, and the app's `controllerchange` listener reloads it. */
  update(): Promise<void>;
  reload(): void;
  /** The candidate build a reload was last made for in this tab, if any. */
  reloadedFor(): string | null;
  markReloaded(build: string): void;
}

/** Moves an app on another build onto the candidate. With a worker, asks it
 *  to update, and the existing `controllerchange` listener reloads the page;
 *  with none (a Safari tab), reloads directly. A reload happens at most once
 *  per candidate build: a page that reloaded and is still on the old build
 *  would otherwise reload until the deadline, and nothing about that would
 *  help — the build is rolled back when nobody confirms, which is correct. */
export async function moveToCandidate(build: string, env: CandidateEnv): Promise<void> {
  if (env.hasController()) {
    try {
      await env.update();
      return;
    } catch {
      // Fall through to the reload: an update that could not even be asked
      // for leaves the page where it is.
    }
  }
  if (env.reloadedFor() === build) return;
  env.markReloaded(build);
  env.reload();
}
