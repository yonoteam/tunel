import { parseDeployCard, parseDeployResult, type DeployTarget } from '../frame-body.js';
import type { Transition } from './types.js';

/** The model’s card type is independent of `DeployCardView` in
 * `views/deploy.ts`. The model tree must not import view modules. The shell’s
 * render call checks compatibility, allowing either type to evolve separately. */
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

/** Mirror `parseDeployResult` independently of the view type, as for
 * `DeployCard`. Results may follow another device’s approval. */
export interface DeployResult {
  request_id: string;
  serial: number;
  outcome: string;
  message: string;
  candidate_build?: string;
  reason?: string;
  outstanding_rollback_failure?: boolean;
}

/** The state holds the deploy card and this device’s local key setup and PIN
 * verification. Enrolment fingerprints answer `deploy_enroll`,
 * independently of staged cards and results.
 *
 * The `verifying` and `pinError` flags describe local, asynchronous PIN
 * unwrapping. A failed unwrap sends no frame. The shell’s `onDeployApprove`
 * applies these transitions directly rather than through connection events. */
export interface DeployState {
  readonly card: DeployCard | null;
  readonly result: DeployResult | null;
  readonly fingerprint: string | null;
  readonly verifying: boolean;
  readonly pinError: boolean;
  /** Restore key presence at startup with `deployKeyRestored` and set
   * it after persistence with `enrollKeySaved`, even if the send fails.
   * The header offers creation without a key and replacement with one. */
  readonly hasKey: boolean;
  /** Setup marks distinguish no key (`none`), no server echo (`unsent`),
   * echo received before Done (`unconfirmed`) and setup complete (`set`).
   * Older stored keys without marks count as complete. */
  readonly keyStage: KeyStage;
  /** Hex public text is retained only for stored keys that include it. */
  readonly keyPublicHex: string | null;
  /** Display the locally computed fingerprint. Compare server echoes
   * against it without replacing it. */
  readonly ownFingerprint: string | null;
  /** True during key creation or resend until a fingerprint arrives or the
   * attempt ends. Creation includes generation, PIN wrapping and saving before
   * `deploy_enroll`. Separate from `verifying` because enrolment and build
   * approval can run at once. */
  readonly enrollBusy: boolean;
  /** Distinguish a stored-key resend from new-key creation while
   * `enrollBusy` is true. */
  readonly enrollResend: boolean;
  /** Progress is a `0..1` fraction during wrapping and null while waiting for
   * the server. A frozen 100% indicator would misdescribe network latency
   * as ongoing derivation. */
  readonly enrollProgress: number | null;
  /** Local key-creation errors remain visible until a fresh attempt. The view
   * rejects PIN confirmation mismatches and non-digit PINs before this state
   * changes. A send failure or missing echo instead leaves the saved key
   * available for resend. */
  readonly enrollError: string | null;
  /** The field holds the current send’s nonce, or null before sending and after
   * settlement. Reject other fingerprints, including late answers to
   * superseded attempts. The connection tracks whether a nonce was sent,
   * but only this state establishes which attempt is currently displayed. */
  readonly pendingNonce: string | null;
  /** Increment for each accepted submit or resend. Every asynchronous
   * outcome must name the current, still-busy attempt. Old wrap, save, send
   * and deadline callbacks cannot change a later setup attempt. */
  readonly enrollAttempt: number;
  /** This flag keeps watchdog approvals pending until their result. The updater
   * publishes nothing between approval and `awaiting_commit` after both
   * restarts, so without this flag the slide and PIN would re-arm. This
   * state is device-local. Other devices retain the card until a result.
   * Older updaters without a watchdog leave this null. */
  readonly checking: string | null;
  /** A decline waits for withdrawal, or resets on refusal or silence. */
  readonly declining: string | null;
  /** The shown installed-result ids are stored oldest first, capped by
   * `INSTALLED_SEEN_KEEP`. The shell persists them through `remember-installed`
   * so reload or reconnect does not repeat the success line. */
  readonly installedSeen: readonly string[];
  /** The request id of an installed result awaiting display on a visible
   * landing. Persistence and the timer wait for that display because an open
   * conversation or background page does not show the operator the result. */
  readonly installedPending: string | null;
  /** The request id of the installed result on screen until `installedExpired`.
   * It is not persisted, so after a reload nothing is showing. */
  readonly installedShowing: string | null;
  /** The request id this device sent an approval for, with or without a
   * watchdog. Automatic expiry removes only unacted-on cards. */
  readonly approvedRequest: string | null;
  /** The request id whose card expired during PIN checking or after approval.
   * Defer removal until a failed PIN check or a refused approval. */
  readonly lapsed: string | null;
}

export type KeyStage = 'none' | 'unsent' | 'unconfirmed' | 'set';

export const KEY_MISMATCH = 'The computer has a different key. Set up the key again.';

export const KEY_NOT_CREATED = 'The key could not be created. Try again.';

/** The display lifetime keeps successful installs visible briefly, as the operator requested.
 * Allow time to read the three-word result, then clear it. Red and yellow
 * results have no automatic timeout. */
export const INSTALLED_VISIBLE_MS = 5000;

/** The fingerprint timeout allows reconnection time before offering to resend a deploy key.
 * Bound the wait so an unreachable server cannot leave setup pending
 * indefinitely. */
export const ENROLL_FINGERPRINT_TIMEOUT_MS = 20_000;

/** The limit caps persisted installed-result ids to prevent unbounded growth.
 * Several recent deploys cover reconnect replays without repeating success
 * feedback. */
export const INSTALLED_SEEN_KEEP = 8;

export const initialDeploy: DeployState = {
  card: null, result: null, fingerprint: null, verifying: false, pinError: false,
  hasKey: false, keyStage: 'none', keyPublicHex: null, ownFingerprint: null, enrollBusy: false, enrollResend: false, enrollProgress: null, enrollError: null, pendingNonce: null,
  enrollAttempt: 0, checking: null, installedSeen: [], installedPending: null, installedShowing: null,
  approvedRequest: null, lapsed: null, declining: null,
};

/** Installed results remain drawable while pending first display
 * or currently showing. Other outcomes have no such visibility limit. */
export function visibleResult(s: DeployState): DeployResult | null {
  const r = s.result;
  if (!r) return null;
  return r.outcome !== 'installed' || s.installedShowing === r.request_id
    || s.installedPending === r.request_id ? r : null;
}

export function installedExpired(s: DeployState, requestId: string): DeployState {
  return s.installedShowing === requestId ? { ...s, installedShowing: null } : s;
}

/** Defer persistence and the display timer to `installedDrawn`, which
 * runs on a visible landing. Do not repeat results already pending, showing
 * or persisted as seen. */
function noteInstalled(next: DeployState, prev: DeployState, r: DeployResult): Transition<DeployState> {
  if (r.outcome !== 'installed' || prev.installedShowing === r.request_id
    || prev.installedPending === r.request_id || prev.installedSeen.includes(r.request_id)) {
    return { state: next, effects: [] };
  }
  return { state: { ...next, installedPending: r.request_id }, effects: [] };
}

/** Start the timer and persist the id only when the shell first draws
 * the installed line on a visible landing. Subsequent calls do nothing. */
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

/** Return validation status and a parse-error effect without requiring
 * the caller to parse again. A new request id or serial replaces earlier
 * PIN-attempt state and results. Redelivery of the same card preserves
 * local progress because replay does not represent a new staging attempt. */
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
      ...(isNewRequest ? { result: null, verifying: false, pinError: false, checking: null, approvedRequest: null, lapsed: null, declining: null } : {}),
    },
    // Expire unanswered cards even if the updater sends no withdrawal.
    // The shell measures the lifetime from receipt rather than using the
    // server’s absolute expiry, avoiding phone/server clock skew.
    effects: isNewRequest
      ? [{ kind: 'expire-deploy-card', request_id: card.request_id, lifetime_ms: card.expires_at - card.staged_at }]
      : [],
    ok: true,
  };
}

/** The operator asked to decline the staged deploy; the answer is pending. */
export function deployDeclining(s: DeployState): DeployState {
  if (!s.card || s.declining || s.verifying || s.checking || s.approvedRequest) return s;
  return { ...s, declining: s.card.request_id };
}

/** The decline was refused or unanswered; the card continues. */
export function deployDeclineFailed(s: DeployState): DeployState {
  return s.declining === null ? s : { ...s, declining: null };
}

/** Remove expired, unacted-on cards without replacement text. Defer
 * removal during PIN checking, approval or install checking. A failed local
 * PIN attempt or refused approval can then apply expiry. Ignore expiry
 * for superseded cards. */
export function deployCardExpired(s: DeployState, requestId: string): DeployState {
  if (s.card?.request_id !== requestId) return s;
  if (s.verifying) return { ...s, lapsed: requestId };
  // Record expiry during approval and let a matching refusal remove
  // the card in `resultReceived`.
  if (s.checking === requestId || s.approvedRequest === requestId) {
    return s.lapsed === requestId ? s : { ...s, lapsed: requestId };
  }
  if (s.result?.request_id === requestId && s.result.outcome === 'awaiting_commit') return s;
  return { ...s, card: null, verifying: false, pinError: false, declining: null };
}

/** The transition applies refusals only to the card they name. Other results for a
 * different request supersede the card only at its serial or later. Drop
 * older serials so stale results cannot overwrite the displayed build.
 * Accept newer results from other devices or restaging and clear the stale
 * card, or it could hide a failed-rollback warning.
 *
 * With no card, retain applicable results as status lines. This includes
 * a reload after deploy, when staging is consumed and replay contains
 * only the result. */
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
  // A `withdrawn` result removes its cancelled or expired card without
  // a status line, even when another device has already sent an approval.
  if (result.outcome === 'withdrawn') {
    if (s.card?.request_id !== result.request_id) {
      return { state: s, effects: [], ok: true };
    }
    return { state: { ...s, card: null, result: null, verifying: false, pinError: false,
      checking: null, approvedRequest: null, lapsed: null, declining: null }, effects: [], ok: true };
  }
  // Refusals apply only to the matching displayed card. The ring
  // replays results to all devices, so a refusal without its card would
  // create a line with no dismissal control.
  if (result.outcome === 'refused' && s.card?.request_id !== result.request_id) {
    return { state: s, effects: [], ok: true };
  }
  if (s.card && s.card.request_id !== result.request_id) {
    if (result.serial < s.card.serial) return { state: s, effects: [], ok: true };
    const t = noteInstalled({ ...s, card: null, result, verifying: false, pinError: false, checking: null, declining: null }, s, result);
    return { ...t, ok: true };
  }
  // Remove cards on terminal install outcomes. Keeping the card would
  // re-arm approval for an installed build after its success line expires.
  if (s.card && SETTLES_REQUEST.has(result.outcome)) {
    const t = noteInstalled({
      ...s, card: null, result, verifying: false, pinError: false, checking: null, approvedRequest: null, lapsed: null, declining: null,
    }, s, result);
    return { ...t, ok: true };
  }
  // Allow an unexpired refused approval to be retried. If its card
  // lapsed while awaiting the result, remove both card and refusal. A refusal
  // without its card has no dismissal control and would remain until reload.
  if (result.outcome === 'refused' && s.card) {
    if (s.lapsed === result.request_id) {
      return { state: { ...s, card: null, result: null, verifying: false, pinError: false, checking: null, approvedRequest: null, lapsed: null }, effects: [], ok: true };
    }
    return { state: { ...s, result, verifying: false, checking: null, approvedRequest: null }, effects: [], ok: true };
  }
  const t = noteInstalled({ ...s, result, verifying: false, checking: null }, s, result);
  return { ...t, ok: true };
}

const SETTLES_REQUEST: ReadonlySet<string> = new Set(['installed', 'rolled_back', 'rollback_failed']);

/** The transition matches the current pending nonce before accepting a fingerprint.
 * Connection correlation alone establishes only that this device once
 * sent the request. A superseded or timed-out answer must not change
 * a newer busy attempt or show a key overwritten in storage. */
export function fingerprintReceived(s: DeployState, fingerprint: string, nonce: string): DeployState {
  if (s.pendingNonce === null || nonce !== s.pendingNonce) return s;
  // Show only the locally computed fingerprint. A mismatched server
  // echo identifies another key and must not invite the operator to trust it.
  if (s.ownFingerprint !== null) {
    if (fingerprint !== s.ownFingerprint) {
      return {
        ...s, fingerprint: null, enrollBusy: false, enrollProgress: null, pendingNonce: null,
        enrollError: KEY_MISMATCH, hasKey: false, keyStage: 'none',
        // The paired `forget-deploy-key` effect in `app-model.ts` clears
        // storage so reload agrees with this state.
        keyPublicHex: null, ownFingerprint: null,
      };
    }
    return {
      ...s, fingerprint: s.ownFingerprint, keyStage: 'unconfirmed',
      enrollBusy: false, enrollProgress: null, enrollError: null, pendingNonce: null,
    };
  }
  // Clear errors on accepted fingerprints even in the legacy path
  // without a local fingerprint. A successful echo must not appear beside
  // "No answer from the server yet".
  return { ...s, fingerprint, enrollBusy: false, enrollProgress: null, enrollError: null };
}

/** Restore older keys without public metadata as complete. A key
 * without an echo remains available for resend. An echoed key without
 * Done resumes the fingerprint step using the locally computed value. */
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

/** Done records the operator’s desk step, without server confirmation. */
export function deployKeyDone(s: DeployState): DeployState {
  return { ...s, keyStage: 'set', fingerprint: null, enrollError: null };
}

/** The transition retains the saved key for resend if sending fails or no echo arrives. */
export function enrollUnsent(s: DeployState): DeployState {
  return {
    ...s, enrollBusy: false, enrollProgress: null, enrollError: null, pendingNonce: null,
    keyStage: s.keyPublicHex !== null ? 'unsent' : s.keyStage,
  };
}

/** A refused enrolment ends like its fingerprint deadline: retain
 * the key for resend, but only if the nonce still identifies the busy
 * attempt. Ignore refusals for attempts already left. */
export function enrollUnanswered(s: DeployState, nonce: string): DeployState {
  if (!s.enrollBusy || s.pendingNonce !== nonce) return s;
  return enrollUnsent(s);
}

/** A resend stays busy until its echo without generating another key. */
export function resending(s: DeployState): DeployState {
  return {
    ...s, enrollBusy: true, enrollResend: true, enrollProgress: null, enrollError: null, fingerprint: null, pendingNonce: null,
  };
}

/** The transition clears the previous setup’s error or fingerprint while generating,
 * wrapping, saving and sending a new key. A reopened panel must not show
 * a stale result during the new attempt. */
export function enrolling(s: DeployState): DeployState {
  return {
    ...s, enrollBusy: true, enrollResend: false, enrollProgress: 0, enrollError: null, fingerprint: null, pendingNonce: null,
  };
}

export function enrollSubmitted(s: DeployState): DeployState {
  if (s.enrollBusy) return s;
  return { ...enrolling(s), enrollAttempt: s.enrollAttempt + 1 };
}

export function resendSubmitted(s: DeployState): DeployState {
  if (s.enrollBusy || s.keyPublicHex === null) return s;
  return { ...resending(s), enrollAttempt: s.enrollAttempt + 1 };
}

export function enrollCurrent(s: DeployState, attempt: number): boolean {
  return s.enrollBusy && attempt === s.enrollAttempt;
}

/** A fingerprint deadline and refusal have the same outcome: keep
 * the saved key and offer to resend it. */
export function enrollExpired(s: DeployState, attempt: number): DeployState {
  if (!enrollCurrent(s, attempt) || s.pendingNonce === null) return s;
  return enrollUnanswered(s, s.pendingNonce);
}

/** The shell coalesces redraws through
 * `coalesceRerender` instead of rendering each derivation callback. */
export function enrollProgressed(s: DeployState, fraction: number): DeployState {
  return { ...s, enrollProgress: fraction };
}

/** Set `hasKey` at persistence, even if the subsequent send fails.
 * Local storage and network success are independent. Delaying this update
 * until `enrollSent` would falsely report that a saved key was never created. */
export function enrollKeySaved(
  s: DeployState, key?: { publicHex: string; fingerprint: string },
): DeployState {
  if (!key) return { ...s, hasKey: true };
  return {
    ...s, hasKey: true, keyStage: 'unsent', keyPublicHex: key.publicHex, ownFingerprint: key.fingerprint,
  };
}

/** After sending, null progress distinguishes waiting for the server
 * from ongoing Argon2id derivation while `enrollBusy` remains true. */
export function enrollSent(s: DeployState, nonce: string): DeployState {
  return { ...s, enrollProgress: null, pendingNonce: nonce };
}

/** The transition applies local key-generation, wrapping or storage failure. Server
 * refusal and missing echoes instead use `enrollUnanswered`. Clear the
 * pending nonce so late answers cannot change a later attempt or display
 * a fingerprint for a key since overwritten. */
export function enrollFailed(s: DeployState, message: string): DeployState {
  return { ...s, enrollBusy: false, enrollProgress: null, enrollError: message, pendingNonce: null };
}

/** The transition shows local Argon2id PIN verification as progress rather than an
 * unresponsive approve control. */
export function approving(s: DeployState): DeployState {
  return { ...s, verifying: true, pinError: false };
}

/** A sent approval establishes local PIN success, not server
 * acceptance. Watchdog cards
 * remain in `checking` until a result, while older updater cards do not. */
export function approved(s: DeployState): DeployState {
  if (!s.card) return s;
  const checking = s.card?.watchdog ? s.card.request_id : null;
  return { ...s, verifying: false, pinError: false, checking, approvedRequest: s.card?.request_id ?? null };
}

/** A failed unwrap returns null from `Conn.sendDeployResponse`
 * before frame construction. Report a local PIN error, not server refusal. */
export function pinFailed(s: DeployState): DeployState {
  if (!s.card) return s;
  if (s.card && s.lapsed === s.card.request_id) {
    return { ...s, card: null, verifying: false, pinError: false, lapsed: null };
  }
  return { ...s, verifying: false, pinError: true };
}

/** The watch tracks deploy confirmation per connection without persistence.
 * Reload starts from `initialCommitWatch` and reconstructs state from replay.
 *
 * Confirm only after `awaiting_commit`, a `models` frame on this connection
 * and a matching candidate build. A connection receiving `awaiting_commit`
 * reaches the new `tunneld` because the updater publishes it after both
 * restarts. A `models` frame on that connection shows the new control plane
 * answering. A build id equal to `candidate_build` shows the candidate app
 * is loaded. */
export interface CommitWatch {
  /** The pending request is cleared when a subsequent result settles it. */
  readonly awaiting: { readonly request_id: string; readonly candidate_build: string } | null;
  readonly models: boolean;
  /** Send at most one commit for the pending request on this connection. */
  readonly committed: boolean;
  /** Request candidate loading at most once on this connection. */
  readonly moved: boolean;
}

export const initialCommitWatch: CommitWatch = { awaiting: null, models: false, committed: false, moved: false };

/** Loading a candidate cannot confirm it. Only the candidate app
 * can establish its own successful load. */
export type CommitStep =
  | { kind: 'send-deploy-commit'; request_id: string }
  | { kind: 'load-candidate'; build: string };

/** Reset confirmation on reconnect. Each qualifying connection must
 * send its own commit, and a request may have settled during disconnection. */
export function commitConnected(_w: CommitWatch): CommitWatch {
  return initialCommitWatch;
}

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

/** Inject page operations to test candidate loading without a browser. */
export interface CandidateEnv {
  hasController(): boolean;
  /** With a controller, `registration.update()` installs a worker that
   * claims the page. The app’s `controllerchange` listener reloads it. */
  update(): Promise<void>;
  reload(): void;
  /** The environment tracks reloads per candidate in this tab to prevent loops. */
  reloadedFor(): string | null;
  markReloaded(build: string): void;
}

/** Ask a controlling service worker to update and let `controllerchange`
 * reload the page. Without a controller, as in an uncontrolled Safari tab,
 * reload directly. Attempt a direct reload at most once per candidate so a
 * page still on the old build does not loop until the watchdog rolls the
 * candidate back. */
export async function moveToCandidate(build: string, env: CandidateEnv): Promise<void> {
  if (env.hasController()) {
    try {
      await env.update();
      return;
    } catch {
      // If requesting an update fails, try the guarded direct reload.
    }
  }
  if (env.reloadedFor() === build) return;
  env.markReloaded(build);
  env.reload();
}
