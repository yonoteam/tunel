import { parseRootCard, parseRootResult, type RootOutcome } from '../frame-body.js';
import type { Transition } from './types.js';
import { INSTALLED_SEEN_KEEP, INSTALLED_VISIBLE_MS } from './deploy.js';

/** One command a resident asked to run as root, as this slice holds it: the
 *  fields `parseRootCard` reads, kept here rather than imported from the view
 *  for the reason `DeployCard` states. */
export interface RootCard {
  request_id: string;
  model_id?: string;
  argv: string[];
  cwd: string;
  requested_at: number;
  expires_at: number;
}

/** What became of a root request. */
export interface RootResult {
  request_id: string;
  outcome: RootOutcome;
  exit_code?: number;
  message: string;
}

/** The root card's whole state. The updater holds at most one root request at
 *  a time, so this holds at most one card and the result that answered it.
 *
 *  `verifying` and `pinError` are this device's own PIN attempt, written by
 *  the handler beside the unwrap exactly as the deploy card's are. `notSent`
 *  is the nonce of this device's own `root_response` that `tunneld` turned
 *  away before it reached the updater, or null. */
export interface RootState {
  readonly card: RootCard | null;
  readonly result: RootResult | null;
  readonly verifying: boolean;
  readonly pinError: boolean;
  /** An approval found no deploy key on this device. Nothing was sent. */
  readonly noKey: boolean;
  readonly notSent: string | null;
  /** This device's answer (approve or decline) has gone out and nothing has
   *  come back for it yet: Decline and the submit stay disabled, so a second
   *  tap cannot send a second answer. Cleared by a result or a refusal. */
  readonly inFlight: boolean;
  /** This device's approval of the card on screen went out. From then on
   *  only the updater ends the card (it always publishes Ran, Refused or
   *  Expired for a pending request): neither the card's own clock nor the
   *  answer deadline reads as expired or unlocks the controls, because the
   *  command may be running. A refusal by `tunneld`, which means nothing
   *  reached the updater, clears it. */
  readonly approvalSent: boolean;
  /** A green or grey result line that clears itself, on the deploy card's
   *  installed-line clock (`INSTALLED_VISIBLE_MS`) and by the same rule: the
   *  clock starts when the line is first drawn on a visible landing
   *  (`rootResultDrawn`), not when the result arrives. `started` is false
   *  until then. Null for a red line, which stays until its × or a newer
   *  card. */
  readonly timed: { readonly request_id: string; readonly started: boolean } | null;
  /** The command and folder first offered under the newest request id seen.
   *  Kept after the card goes, so a second card under the same id is always
   *  compared with the first. */
  readonly seen: RootCommand | null;
  /** A request id that arrived twice with different contents. The updater
   *  never does that, so every card under it is ignored and none is signed;
   *  only a card under a fresh id is drawn again. */
  readonly distrusted: string | null;
  /** The request this phone was last told is running as root. A card under
   *  it is never armed again: the command was approved and has started, so
   *  a card the ring replays for it (after a reload or a tunnel restart) is
   *  history, not a question. */
  readonly runningSeen: string | null;
  /** Requests whose result this device has already shown to the end: a
   *  self-clearing line whose clock ran out, or a red line put away with its
   *  ×. Oldest first, at most `ROOT_DONE_KEEP`. Persisted by the shell and
   *  handed back at startup, so the result (and the card) the ring replays
   *  on every connection is not drawn again. */
  readonly done: readonly string[];
}

/** How many finished requests are remembered: the deploy card's bound, for
 *  its reason. A reconnect replays only the newest card and result, so a
 *  handful covers every replay; the cap keeps the stored list from growing. */
export const ROOT_DONE_KEEP = INSTALLED_SEEN_KEEP;

function withDone(s: RootState, requestId: string): readonly string[] {
  return s.done.includes(requestId) ? s.done : [...s.done, requestId].slice(-ROOT_DONE_KEEP);
}

/** What an approval signs: the request and the exact command and folder the
 *  card was drawn from. Frozen, so the snapshot a card hands its approve
 *  control cannot be changed under it. */
export interface RootCommand {
  readonly request_id: string;
  readonly argv: readonly string[];
  readonly cwd: string;
}

export function rootCommandOf(card: RootCommand): RootCommand {
  return Object.freeze({ request_id: card.request_id, argv: Object.freeze([...card.argv]), cwd: card.cwd });
}

/** Whether two snapshots name the same request, command and folder. */
export function sameRootCommand(a: RootCommand, b: RootCommand): boolean {
  return a.request_id === b.request_id && a.cwd === b.cwd && a.argv.length === b.argv.length
    && a.argv.every((x, i) => x === b.argv[i]);
}

export const initialRoot: RootState = {
  card: null, result: null, verifying: false, pinError: false, noKey: false, notSent: null, inFlight: false, approvalSent: false,
  timed: null, seen: null, distrusted: null, runningSeen: null, done: [],
};

/** Characters that change how text reads without being seen: controls,
 *  invisible formatting (bidi overrides, zero-width characters), the two
 *  Unicode line and paragraph separators, every space but the ordinary one
 *  (a no-break or ideographic space passes for it), and the default-ignorable
 *  code points a renderer draws as nothing (a Hangul filler, a combining
 *  grapheme joiner, a variation selector). */
const INVISIBLE = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/u;
/** Anything that hides where one argument ends, or hides characters. */
const NEEDS_QUOTING = /[\s"\\\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Zs}\p{Default_Ignorable_Code_Point}]/u;

const u = (unit: number): string => `\\u${unit.toString(16).padStart(4, '0')}`;

/** One argument, or the folder, written so that what the operator reads is
 *  unambiguously what will run.
 *
 *  A plain word is shown as it is. Anything that could hide where one argument
 *  ends and the next begins, or hide characters altogether, is shown quoted as
 *  a JSON string, with every invisible character written as `\uXXXX`: an
 *  empty argument reads `""`, `a b` reads `"a b"`, and a right-to-left
 *  override that would reverse the text after it reads `\u202e` instead of
 *  doing so. In a run of spaces the first is drawn and each further one
 *  reads `\u0020`, so `/srv/a  b` cannot pass for `/srv/a b`. This is display
 *  only; what is signed and run is the raw text. */
export function displaySafe(s: string): string {
  if (s !== '' && !NEEDS_QUOTING.test(s)) return s;
  let out = '"';
  let afterSpace = false;
  for (const ch of s) {
    // A run of spaces reads as one in most fonts and wraps: the first space
    // of a run is drawn, every further one is written out.
    if (ch === ' ') { out += afterSpace ? u(0x20) : ' '; afterSpace = true; continue; }
    afterSpace = false;
    if (ch === '"') out += '\\"';
    else if (ch === '\\') out += '\\\\';
    else if (INVISIBLE.test(ch)) {
      for (let i = 0; i < ch.length; i += 1) out += u(ch.charCodeAt(i));
    } else out += ch;
  }
  return `${out}"`;
}

/** The command line the card draws. */
export function commandLine(argv: readonly string[]): string {
  return argv.map(displaySafe).join(' ');
}

/** The folder line the card draws. */
export function folderLine(cwd: string): string {
  return `in ${displaySafe(cwd)}`;
}

/** The fixed sentence a result is drawn as. A refusal carries the updater's
 *  own reason, already a sentence beginning `Not run:`; a bare reason from an
 *  older sender is put into that same shape. */
export function rootResultSentence(r: RootResult): string {
  switch (r.outcome) {
    case 'running': return 'Running as root…';
    case 'ran': return r.exit_code !== undefined ? `Ran as root. Exit status ${r.exit_code}.` : 'Ran as root.';
    case 'declined': return 'Declined.';
    case 'expired': return 'No answer came. It expired.';
    case 'withdrawn': return 'The session stopped waiting. Nothing ran.';
    case 'refused': {
      const m = r.message.trim();
      if (m === '') return 'Not run.';
      // Exactly one full stop at the end, whichever sender wrote the reason.
      const body = (m.startsWith('Not run:') ? m : `Not run: ${m}`).replace(/\.+$/, '');
      return `${body}.`;
    }
  }
}

/** Whether a result is good news, nothing happened, or something went wrong:
 *  the banner's tone. */
export function rootResultTone(r: RootResult): 'is-ok' | 'is-pending' | 'is-halt' {
  // A run with no exit status reported is not known to have failed.
  if (r.outcome === 'ran') return r.exit_code === undefined ? 'is-pending' : r.exit_code === 0 ? 'is-ok' : 'is-halt';
  if (r.outcome === 'refused') return 'is-halt';
  return 'is-pending';
}

/** The sentence drawn on the card when `tunneld` refused this device's answer
 *  before it reached the updater. */
export const ROOT_NOT_SENT = 'The root command was not sent.';

/** A `root_card` arrived. A card for a different request starts afresh; the
 *  same card again (a reconnect replaying the ring) changes nothing. */
export function rootCardReceived(s: RootState, body: unknown): Transition<RootState> & { ok: boolean } {
  const parsed = parseRootCard(body);
  if (!parsed.ok) {
    return {
      state: s, ok: false,
      effects: [{ kind: 'report-error', message: `a root request could not be read: ${parsed.reason}` }],
    };
  }
  const card = parsed.value;
  if (s.distrusted === card.request_id) return { state: s, effects: [], ok: true };
  // Already shown to the end on this device: the ring's replay is history.
  if (s.done.includes(card.request_id)) return { state: s, effects: [], ok: true };
  if (s.seen?.request_id === card.request_id) {
    // The same request offered with a different command or folder: the card
    // on screen could be approved while the other one is signed. Clear it,
    // draw nothing new, and refuse every card under this id from now on.
    if (!sameRootCommand(s.seen, card)) {
      return {
        state: { ...initialRoot, distrusted: card.request_id, seen: s.seen, runningSeen: s.runningSeen, done: s.done },
        effects: [], ok: true,
      };
    }
    if (s.card?.request_id === card.request_id) return { state: s, effects: [], ok: true };
  }
  // A result already held for this request (the ring replays the result
  // before a card only if the card is gone, but a reconnect can bring them in
  // either order) stays with it.
  const result = s.result?.request_id === card.request_id ? s.result : null;
  // Approved and started on this phone's word, or another's: never armed
  // again, whatever is left on screen for it.
  if (!result && s.runningSeen === card.request_id) return { state: s, effects: [], ok: true };
  return {
    state: {
      card, result, verifying: false, pinError: false, noKey: false, notSent: null, inFlight: false,
      approvalSent: false,
      timed: result ? s.timed : null, seen: rootCommandOf(card), distrusted: s.distrusted,
      runningSeen: s.runningSeen, done: s.done,
    },
    // The card's own deadline. Past it the updater no longer takes an
    // answer, so the card must not stay answerable on screen if the
    // updater's `expired` never arrives (a link that dropped meanwhile).
    effects: result ? [] : [{ kind: 'expire-root-card', request_id: card.request_id, expires_at: card.expires_at }],
    ok: true,
  };
}

/** The clock reached a card's `expires_at` with no answer for it on screen:
 *  it reads as expired, exactly as if the updater had said so. A card that
 *  has since been answered or replaced is left alone, and so is one this
 *  device has approved: the command may be running, and the updater's
 *  result is what ends it. */
export function rootCardExpired(s: RootState, requestId: string): Transition<RootState> {
  if (s.card?.request_id !== requestId || s.result !== null || s.approvalSent) return { state: s, effects: [] };
  return { state: withResult(s, { request_id: requestId, outcome: 'expired', message: '' }), effects: [] };
}

/** A `root_result` arrived. One for the card on screen replaces it; one for no
 *  card is kept and drawn on its own; one for an older request while a newer
 *  card is waiting is dropped, so a stale answer never covers a live card. */
export function rootResultReceived(s: RootState, body: unknown): Transition<RootState> & { ok: boolean } {
  const parsed = parseRootResult(body);
  if (!parsed.ok) {
    return {
      state: s, ok: false,
      effects: [{ kind: 'report-error', message: `a root result could not be read: ${parsed.reason}` }],
    };
  }
  const result = parsed.value;
  // Already shown to the end on this device: every reconnect replays the
  // last result, and drawing it again is the line that "reappears every
  // time the app is open".
  if (s.done.includes(result.request_id)) return { state: s, effects: [], ok: true };
  if (s.card && s.card.request_id !== result.request_id) return { state: s, effects: [], ok: true };
  return { state: withResult(s, result), effects: [], ok: true };
}

function withResult(s: RootState, result: RootResult): RootState {
  // A replay of the line already on screen (or already timed out) keeps its
  // clock; a new one starts a fresh one if it is not red.
  // A running line has no clock: only the updater's final result ends it.
  const same = s.result?.request_id === result.request_id && s.result.outcome === result.outcome;
  const timed = same ? s.timed
    : rootResultTone(result) === 'is-halt' || result.outcome === 'running' ? null
      : { request_id: result.request_id, started: false };
  return {
    ...s, result, verifying: false, pinError: false, noKey: false, notSent: null, inFlight: false,
    approvalSent: false, timed,
    runningSeen: result.outcome === 'running' ? result.request_id : s.runningSeen,
  };
}

/** This device's PIN is being unwrapped. */
export function rootApproving(s: RootState): RootState {
  return { ...s, verifying: true, pinError: false, noKey: false, notSent: null };
}

/** The approval went out. What became of it arrives as a `root_result`, and
 *  only that ends the card (see `approvalSent`). */
export function rootSent(s: RootState): RootState {
  return { ...s, verifying: false, pinError: false, noKey: false, inFlight: true, approvalSent: true };
}

/** A decline is on its way out. Held in flight from the tap, so a second tap
 *  on Decline sends nothing; `rootSendFailed` lets it go if nothing went. */
export function rootDeclining(s: RootState): RootState {
  return { ...s, notSent: null, inFlight: true };
}

/** Nothing went out after all (the card was no longer the one held). */
export function rootSendFailed(s: RootState): RootState {
  return { ...s, verifying: false, inFlight: false };
}

/** This device's answer went out and nothing came back for it within the
 *  app's command deadline: Approve and Decline work again. The card stays,
 *  and an answer sent again is judged by the updater like any other. */
export function rootUnanswered(s: RootState, requestId: string): RootState {
  if (s.card?.request_id !== requestId || s.result !== null || !s.inFlight || s.approvalSent) return s;
  return { ...s, verifying: false, inFlight: false };
}

/** This device holds no deploy key, so nothing could be signed. Nothing was
 *  sent, and the PIN is not what is wrong. */
export function rootNoKey(s: RootState): RootState {
  return { ...s, verifying: false, pinError: false, noKey: true };
}

/** The PIN did not unwrap this device's deploy key. Nothing was sent. */
export function rootPinFailed(s: RootState): RootState {
  return { ...s, verifying: false, pinError: true, noKey: false };
}

/** `tunneld` refused this device's own answer, named by the nonce it went out
 *  under, for the card still on screen. */
export function rootNotSent(s: RootState, requestId: string, nonce: string): RootState {
  if (s.card?.request_id !== requestId || s.result !== null) return s;
  return { ...s, verifying: false, notSent: nonce, inFlight: false, approvalSent: false };
}

/** The shell found a self-clearing result line on a visible landing. The
 *  first time, the clock starts; every later call is a no-op. */
export function rootResultDrawn(s: RootState): Transition<RootState> {
  const t = s.timed;
  if (t === null || t.started || s.result?.request_id !== t.request_id) return { state: s, effects: [] };
  return {
    state: { ...s, timed: { ...t, started: true } },
    effects: [{ kind: 'expire-root-result', request_id: t.request_id, after_ms: INSTALLED_VISIBLE_MS }],
  };
}

/** The clock `rootResultDrawn` started has run out: the line, and the card it
 *  replaced, go. A newer card or result since then is left alone. */
export function rootResultExpired(s: RootState, requestId: string): RootState {
  if (s.timed?.request_id !== requestId || s.result?.request_id !== requestId) return s;
  return {
    ...s, result: null, card: s.card?.request_id === requestId ? null : s.card, timed: null,
    done: withDone(s, requestId),
  };
}

/** The operator put a result line away with its ×. It is remembered as shown,
 *  so a replay after a reload does not bring it back. */
export function rootResultDismissed(s: RootState, requestId: string): RootState {
  if (s.result?.request_id !== requestId) return s;
  return {
    ...s, result: null, card: s.card?.request_id === requestId ? null : s.card, timed: null,
    done: withDone(s, requestId),
  };
}
