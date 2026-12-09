import { parseRootCard, parseRootResult, type RootOutcome } from '../frame-body.js';
import type { Transition } from './types.js';
import { INSTALLED_SEEN_KEEP, INSTALLED_VISIBLE_MS } from './deploy.js';

/** The model holds the fields parsed by `parseRootCard` so root state
 * does not depend on view definitions. */
export interface RootCard {
  request_id: string;
  model_id?: string;
  argv: string[];
  cwd: string;
  requested_at: number;
  expires_at: number;
}

export interface RootResult {
  request_id: string;
  outcome: RootOutcome;
  exit_code?: number;
  message: string;
}

/** The updater permits one root request at a time, represented by one card
 * and its result. The handler updates `verifying` and `pinError` during key
 * unwrapping. The `notSent` nonce identifies this device's `root_response`
 * rejected by `tunneld` before reaching the updater. */
export interface RootState {
  readonly card: RootCard | null;
  readonly result: RootResult | null;
  readonly verifying: boolean;
  readonly pinError: boolean;
  /** Approval could not be signed because this device has no deploy key. */
  readonly noKey: boolean;
  readonly notSent: string | null;
  /** Disable Approve and Decline while this device's answer is pending,
   * preventing duplicate sends. Clear on a result or refusal. */
  readonly inFlight: boolean;
  /** After approval, local card and response deadlines must not expire the
   * card or unlock controls: the command may be running. Only an updater
   * result or a `tunneld` refusal indicating no delivery clears this state. */
  readonly approvalSent: boolean;
  /** Start `INSTALLED_VISIBLE_MS` on the first visible landing render via
   * `rootResultDrawn`, not on receipt. Red results and `running` results have
   * no timer. Red results persist until dismissal or a newer card. */
  readonly timed: { readonly request_id: string; readonly started: boolean } | null;
  /** The model retains the first command and directory for the newest request id after
   * its card is removed, to detect changed contents on replay. */
  readonly seen: RootCommand | null;
  /** The model rejects all cards and signatures for an id received with conflicting
   * contents. Only a different request id can display a new card. */
  readonly distrusted: string | null;
  /** The model never re-enables approval for a request reported `running`, even if its
   * card is replayed after a reload or tunnel restart. */
  readonly runningSeen: string | null;
  /** Completed display ids, oldest first, bounded by `ROOT_DONE_KEEP`. The
   * shell persists ids after timed expiry or dismissal so reconnect and
   * reload replays cannot display those results or cards again. */
  readonly done: readonly string[];
}

/** The limit on persisted completed ids. Reconnect replays only the newest root
 * request, so retaining a bounded recent set suppresses repeated display. */
export const ROOT_DONE_KEEP = INSTALLED_SEEN_KEEP;

function withDone(s: RootState, requestId: string): readonly string[] {
  return s.done.includes(requestId) ? s.done : [...s.done, requestId].slice(-ROOT_DONE_KEEP);
}

/** Sign the request, command, and directory displayed by the card. Freeze
 * the snapshot so the approval control cannot sign mutated contents. */
export interface RootCommand {
  readonly request_id: string;
  readonly argv: readonly string[];
  readonly cwd: string;
}

export function rootCommandOf(card: RootCommand): RootCommand {
  return Object.freeze({ request_id: card.request_id, argv: Object.freeze([...card.argv]), cwd: card.cwd });
}

export function sameRootCommand(a: RootCommand, b: RootCommand): boolean {
  return a.request_id === b.request_id && a.cwd === b.cwd && a.argv.length === b.argv.length
    && a.argv.every((x, i) => x === b.argv[i]);
}

export const initialRoot: RootState = {
  card: null, result: null, verifying: false, pinError: false, noKey: false, notSent: null, inFlight: false, approvalSent: false,
  timed: null, seen: null, distrusted: null, runningSeen: null, done: [],
};

/** Escape controls, bidi overrides, zero-width characters, Unicode line and
 * paragraph separators, non-ordinary spaces, and default-ignorable code
 * points such as Hangul fillers, grapheme joiners, and variation selectors.
 * These can disguise argument contents or change their visual ordering. */
const INVISIBLE = /[\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}]|(?! )\p{Zs}/u;
/** Quote characters that can obscure argument boundaries or contents. */
const NEEDS_QUOTING = /[\s"\\\p{Cc}\p{Cf}\p{Zl}\p{Zp}\p{Zs}\p{Default_Ignorable_Code_Point}]/u;

const u = (unit: number): string => `\\u${unit.toString(16).padStart(4, '0')}`;

/** Display arguments and directories without ambiguous boundaries or hidden
 * characters. Quote empty arguments and text containing whitespace, quotes,
 * backslashes, or invisible characters. Escape invisibles as `\uXXXX`, so
 * a bidi override displays as `\u202e` instead of reversing following text.
 * Escape repeated spaces after the first as `\u0020`, distinguishing
 * `/srv/a  b` from `/srv/a b`. Signing and execution use the raw text. */
export function displaySafe(s: string): string {
  if (s !== '' && !NEEDS_QUOTING.test(s)) return s;
  let out = '"';
  let afterSpace = false;
  for (const ch of s) {
    // Fonts and wrapping can make repeated spaces look like one. Escape
    // each space after the first to preserve the visible distinction.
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

export function commandLine(argv: readonly string[]): string {
  return argv.map(displaySafe).join(' ');
}

export function folderLine(cwd: string): string {
  return `in ${displaySafe(cwd)}`;
}

/** The updater's refusal sentences that have an approved wording on screen,
 * keyed by the sentence the updater sends. Any other reason keeps the
 * updater's own sentence. */
export const UPDATER_REFUSAL_WORDS: Readonly<Record<string, string>> = {
  'Not run: the updater could not start it.': 'Not run. It could not be started.',
  'Not run: the updater was busy.': 'Not run. Busy. Try again.',
  "Not run: this device's deploy key is not trusted.": 'Not run. This device’s deploy key is not trusted.',
  // The operator's wordings of 28 November, each after "Not run." as above.
  'Not run: a deploy is being installed.': 'Not run. A deploy is being installed. Try again after it.',
  'Not run: the request is no longer waiting.': 'Not run. No longer waiting.',
  'Not run: the approval could not be read.': 'Not run. The approval could not be read. Try again.',
  'Not run: no updater is set up on this computer.': 'Not run. No updater is set up on the computer.',
};

/** Normalize older senders' bare refusal reasons to the updater's
 * `Not run:` sentence format, then draw the approved wording where there is one. */
export function rootResultSentence(r: RootResult): string {
  switch (r.outcome) {
    case 'running': return 'Running as root…';
    case 'ran': return r.exit_code !== undefined ? `Ran as root. Exit status ${r.exit_code}.` : 'Ran as root.';
    case 'declined': return 'Declined.';
    case 'expired': return 'No answer. It expired.';
    case 'withdrawn': return 'The resident stopped waiting. Nothing ran.';
    case 'refused': {
      const m = r.message.trim();
      if (m === '') return 'Not run.';
      const body = (m.startsWith('Not run:') ? m : `Not run: ${m}`).replace(/\.+$/, '');
      const sentence = `${body}.`;
      return UPDATER_REFUSAL_WORDS[sentence] ?? sentence;
    }
  }
}

export function rootResultTone(r: RootResult): 'is-ok' | 'is-pending' | 'is-halt' {
  // A missing exit status supplies no evidence of success or failure.
  if (r.outcome === 'ran') return r.exit_code === undefined ? 'is-pending' : r.exit_code === 0 ? 'is-ok' : 'is-halt';
  if (r.outcome === 'refused') return 'is-halt';
  return 'is-pending';
}

/** A `tunneld` refusal means this device's answer never reached the updater. */
export const ROOT_NOT_SENT = 'The root command was not sent.';

/** The transition preserves state on identical card replays, as occur on reconnect. */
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
  // Suppress replay of cards whose results were dismissed or timed out.
  if (s.done.includes(card.request_id)) return { state: s, effects: [], ok: true };
  if (s.seen?.request_id === card.request_id) {
    // Conflicting contents under one id could display one command and sign
    // another. Clear the card and reject every subsequent card with this id.
    if (!sameRootCommand(s.seen, card)) {
      return {
        state: { ...initialRoot, distrusted: card.request_id, seen: s.seen, runningSeen: s.runningSeen, done: s.done },
        effects: [], ok: true,
      };
    }
    if (s.card?.request_id === card.request_id) return { state: s, effects: [], ok: true };
  }
  // Reconnect can deliver the result and card in either order. Preserve
  // a matching result already received.
  const result = s.result?.request_id === card.request_id ? s.result : null;
  // A request reported running, whoever approved it, cannot be approved again.
  if (!result && s.runningSeen === card.request_id) return { state: s, effects: [], ok: true };
  return {
    state: {
      card, result, verifying: false, pinError: false, noKey: false, notSent: null, inFlight: false,
      approvalSent: false,
      timed: result ? s.timed : null, seen: rootCommandOf(card), distrusted: s.distrusted,
      runningSeen: s.runningSeen, done: s.done,
    },
    // Disable expired cards locally even if a disconnect prevents the
    // updater's `expired` result from arriving.
    effects: result ? [] : [{ kind: 'expire-root-card', request_id: card.request_id, expires_at: card.expires_at }],
    ok: true,
  };
}

/** The transition applies local expiry only to the current unanswered, unapproved card.
 * After approval the command may be running, so only the updater ends it. */
export function rootCardExpired(s: RootState, requestId: string): Transition<RootState> {
  if (s.card?.request_id !== requestId || s.result !== null || s.approvalSent) return { state: s, effects: [] };
  return { state: withResult(s, { request_id: requestId, outcome: 'expired', message: '' }), effects: [] };
}

/** The transition retains standalone results but rejects a result for another request while
 * a card is open, preventing stale outcomes from covering that card. */
export function rootResultReceived(s: RootState, body: unknown): Transition<RootState> & { ok: boolean } {
  const parsed = parseRootResult(body);
  if (!parsed.ok) {
    return {
      state: s, ok: false,
      effects: [{ kind: 'report-error', message: `a root result could not be read: ${parsed.reason}` }],
    };
  }
  const result = parsed.value;
  // Reconnect replays the last result. Do not redisplay dismissed or
  // timed-out results.
  if (s.done.includes(result.request_id)) return { state: s, effects: [], ok: true };
  if (s.card && s.card.request_id !== result.request_id) return { state: s, effects: [], ok: true };
  return { state: withResult(s, result), effects: [], ok: true };
}

function withResult(s: RootState, result: RootResult): RootState {
  // Replay must not restart a result's display timer. Red results persist
  // until dismissal, and `running` persists until the updater's final result.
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

/** The handler is unwrapping the deploy key with this device's PIN. */
export function rootApproving(s: RootState): RootState {
  return { ...s, verifying: true, pinError: false, noKey: false, notSent: null };
}

/** After approval, only an updater result or delivery refusal ends the
 * pending card. See `approvalSent`. */
export function rootSent(s: RootState): RootState {
  return { ...s, verifying: false, pinError: false, noKey: false, inFlight: true, approvalSent: true };
}

/** Disable Decline from the first tap to prevent duplicate sends. Call
 * `rootSendFailed` to unlock it if the send fails. */
export function rootDeclining(s: RootState): RootState {
  return { ...s, notSent: null, inFlight: true };
}

/** A replaced card prevented sending. Re-enable the controls. */
export function rootSendFailed(s: RootState): RootState {
  return { ...s, verifying: false, inFlight: false };
}

/** A decline deadline re-enables controls on the current unanswered card.
 * Approved requests stay disabled because the command may be running. Any
 * retry still passes the updater's checks. */
export function rootUnanswered(s: RootState, requestId: string): RootState {
  if (s.card?.request_id !== requestId || s.result !== null || !s.inFlight || s.approvalSent) return s;
  return { ...s, verifying: false, inFlight: false };
}

/** Distinguish a missing deploy key from an incorrect PIN. Nothing was sent. */
export function rootNoKey(s: RootState): RootState {
  return { ...s, verifying: false, pinError: false, noKey: true };
}

/** Key unwrapping failed. Nothing was sent. */
export function rootPinFailed(s: RootState): RootState {
  return { ...s, verifying: false, pinError: true, noKey: false };
}

/** The transition records the nonce of this device's answer rejected by `tunneld`, only for
 * the card still open. */
export function rootNotSent(s: RootState, requestId: string, nonce: string): RootState {
  if (s.card?.request_id !== requestId || s.result !== null) return s;
  return { ...s, verifying: false, notSent: nonce, inFlight: false, approvalSent: false };
}

/** Start the result timer only on its first visible landing render. */
export function rootResultDrawn(s: RootState): Transition<RootState> {
  const t = s.timed;
  if (t === null || t.started || s.result?.request_id !== t.request_id) return { state: s, effects: [] };
  return {
    state: { ...s, timed: { ...t, started: true } },
    effects: [{ kind: 'expire-root-result', request_id: t.request_id, after_ms: INSTALLED_VISIBLE_MS }],
  };
}

/** Expire the matching result and card without removing a newer request. */
export function rootResultExpired(s: RootState, requestId: string): RootState {
  if (s.timed?.request_id !== requestId || s.result?.request_id !== requestId) return s;
  return {
    ...s, result: null, card: s.card?.request_id === requestId ? null : s.card, timed: null,
    done: withDone(s, requestId),
  };
}

/** Persist dismissal so reload replays cannot redisplay the result. */
export function rootResultDismissed(s: RootState, requestId: string): RootState {
  if (s.result?.request_id !== requestId) return s;
  return {
    ...s, result: null, card: s.card?.request_id === requestId ? null : s.card, timed: null,
    done: withDone(s, requestId),
  };
}
