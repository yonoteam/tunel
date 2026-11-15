import type { DeviceRow } from '../wire.js';
import type { Transition } from './types.js';

/**
 * Every phone enrolled on this server, and what a slide on one of them is
 * currently doing.
 *
 * The rows are the server's own answer, kept verbatim. Nothing here recomputes
 * `this_one`, `revocable` or `note`: each is a statement about what *that*
 * server can do — which device the connection belongs to, whether a tunnel
 * address is on record, what to type at the desk instead — and this side has
 * no way to work any of them out. A row is drawn as it arrived or not at all.
 *
 * The bodies are validated here rather than in `frame-body.ts` because this
 * slice is their only reader: the listing feeds these rows and nothing else,
 * and the ack resolves a revoke this device sent and nothing else.
 */

export type Parsed<T> = { ok: true; value: T } | { ok: false; reason: string };

const bad = (reason: string): Parsed<never> => ({ ok: false, reason });
const isObj = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isBool = (v: unknown): v is boolean => typeof v === 'boolean';

/** A `device_list` body.
 *
 *  Strict about the four fields a row is *drawn* from and about the two that
 *  decide whether it carries a control, because there is no forgiving default
 *  for either kind. A missing `name` renders an empty line, and a missing
 *  `revocable` would have to be guessed — and both possible guesses are wrong
 *  in a way the operator pays for: `true` offers a slide that cannot work,
 *  `false` withholds one that would. A row that does not parse is dropped and
 *  the rest of the listing is still shown; a *body* that does not parse leaves
 *  the previous listing alone.
 *
 *  `note` is the one field allowed to be absent as well as `null`. The server
 *  always sends it, `null` included, so that the shape does not change between
 *  rows; tolerating its absence costs nothing and is what an older server
 *  would look like. */
export function parseDeviceList(body: unknown): Parsed<DeviceRow[]> {
  if (!isObj(body)) return bad('a device list body must be an object');
  if (!Array.isArray(body.devices)) return bad('a device list needs a devices array');
  const rows: DeviceRow[] = [];
  for (const raw of body.devices) {
    if (!isObj(raw)) continue;
    if (!isStr(raw.device_id) || raw.device_id === '') continue;
    if (!isStr(raw.name)) continue;
    if (!isStr(raw.fingerprint)) continue;
    if (!isNum(raw.enrolled_at)) continue;
    if (!isBool(raw.this_one) || !isBool(raw.revocable)) continue;
    if (raw.note !== undefined && raw.note !== null && !isStr(raw.note)) continue;
    if (raw.last_seen_at !== undefined && !isNum(raw.last_seen_at)) continue;
    rows.push({
      device_id: raw.device_id,
      name: raw.name,
      fingerprint: raw.fingerprint,
      enrolled_at: raw.enrolled_at,
      this_one: raw.this_one,
      revocable: raw.revocable,
      note: isStr(raw.note) ? raw.note : null,
      last_seen_at: isNum(raw.last_seen_at) ? raw.last_seen_at : 0,
    });
  }
  return { ok: true, value: rows };
}

/** A `revoke_ack` body.
 *
 *  `ok` is required and is not defaulted in either direction: this is the one
 *  answer that says whether a device still has access, and an ack whose
 *  outcome cannot be read must resolve nothing rather than resolve it
 *  optimistically. `nonce` is the correlation, so an ack without one matches
 *  no request. */
export function parseRevokeAck(
  body: unknown,
): Parsed<{ nonce: string; device_id: string; ok: boolean; reason: string | null }> {
  if (!isObj(body)) return bad('a revoke ack body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a revoke ack needs a nonce');
  if (!isStr(body.device_id) || body.device_id === '') return bad('a revoke ack needs a device_id');
  if (!isBool(body.ok)) return bad('a revoke ack needs an outcome');
  if (body.reason !== undefined && body.reason !== null && !isStr(body.reason)) {
    return bad('reason must be a string');
  }
  return {
    ok: true,
    value: {
      nonce: body.nonce,
      device_id: body.device_id,
      ok: body.ok,
      reason: isStr(body.reason) ? body.reason : null,
    },
  };
}

/** The sentences the server's closed set of refusal words are shown as.
 *
 *  Mirrored by hand from the words `tunneld` reports, and each says what to do
 *  next rather than restating what failed — the two that send the operator to
 *  the desk say so, and the one that means "nothing was taken away, ask again"
 *  says that instead.
 *
 *  The root helper's words are deliberately *not* in here. Its refusals are
 *  about the tunnel and the server's are about itself, so they travel verbatim
 *  and fall through to the default below, which shows the word rather than
 *  inventing a sentence for it. That default is also what a newer server's new
 *  word gets: a refusal this app has no sentence for still reaches the operator
 *  as a refusal, with the only account of it there is. */
const REFUSAL_SENTENCES: Record<string, string> = {
  self: 'A phone cannot revoke itself.',
  'unknown-device': 'Phone not found — it may already be gone.',
  registry: 'Can’t revoke this phone from here. Do it at the desk.',
  'peer-shared': 'This phone shares a tunnel address with another, so revoking it would cut off both. Do it at the desk.',
  'helper-unavailable': 'Revoking isn’t available here. Nothing was taken away.',
  'identity-not-removed': 'Off the tunnel, but still paired. Finish this at the desk.',
};

/** What the operator reads when a revoke is refused. */
export function revokeRefusalSentence(reason: string | null): string {
  if (reason === null || reason === '') return 'Revoke refused.';
  return REFUSAL_SENTENCES[reason] ?? `Revoke refused (${reason}).`;
}

export interface DevicesState {
  readonly rows: readonly DeviceRow[];
  /** The device a revoke is in flight for, by id — never more than one. A
   *  slide is an unretractable act and the row it was made on is the only
   *  place a spinner belongs. */
  readonly pending: string | null;
  /** The nonce that revoke was signed under. Held apart from `pending` so an
   *  ack can be checked against the request it claims to answer rather than
   *  against whichever row happens to be waiting. */
  readonly pendingNonce: string | null;
  readonly lastError: string | null;
  /** The nonce of the revoke `lastError` is about, so putting the line away
   *  hides that answer and the next revoke's answer shows again. */
  readonly lastErrorKey: string | null;
  /** The sentence the server's refusal of this device's last rename is
   *  drawn as, or `null`. */
  readonly renameError: string | null;
  /** Counts refusals, so the screen can tell a second refusal from the first
   *  still standing and open the name field again for it. */
  readonly renameRefusals: number;
  /** A listing Settings wanted and the link could not carry. Asked on the
   *  next `live` while Settings is still open, and forgotten when it closes. */
  readonly owed: boolean;
}

export const initialDevices: DevicesState = {
  rows: [], pending: null, pendingNonce: null, lastError: null, lastErrorKey: null,
  renameError: null, renameRefusals: 0, owed: false,
};

/** Whether the listing ask went out; one that did not is owed. */
export function devicesAskSent(s: DevicesState, sent: boolean): DevicesState {
  return s.owed === !sent ? s : { ...s, owed: !sent };
}

/** The two things a name can be refused for, said the same way whether the
 *  phone caught it before sending or the server refused it. */
export const RENAME_SENTENCE = {
  blank: 'Enter a name.',
  too_long: 'Use at most 32 characters.',
} as const;

/** A rename went out. Clears the last refusal, which was about another name. */
export function renameAsked(s: DevicesState): Transition<DevicesState> {
  return { state: { ...s, renameError: null }, effects: [] };
}

/** The server refused this device's rename. */
export function renameRefused(s: DevicesState, reason: 'blank' | 'too_long'): Transition<DevicesState> {
  return {
    state: { ...s, renameError: RENAME_SENTENCE[reason], renameRefusals: s.renameRefusals + 1 },
    effects: [],
  };
}

/** A listing landed. It replaces the rows outright — the server sends the
 *  whole set every time and a merge would keep a device the server has just
 *  stopped listing.
 *
 *  A revoke in flight survives it: the refresh that follows a successful
 *  revoke is asked for *after* the ack has already cleared the pending row, so
 *  a listing that arrives while one is outstanding belongs to some other ask
 *  and says nothing about it. */
export function devicesListed(s: DevicesState, rows: readonly DeviceRow[]): Transition<DevicesState> {
  return { state: { ...s, rows: [...rows] }, effects: [] };
}

/** A slide happened and a signed frame has gone out. */
export function revokeAsked(s: DevicesState, deviceId: string, nonce: string): Transition<DevicesState> {
  return { state: { ...s, pending: deviceId, pendingNonce: nonce, lastError: null, lastErrorKey: null }, effects: [] };
}

/** The server answered.
 *
 *  An ack for a nonce this slice is not waiting on changes nothing, which is
 *  the same correlation rule the connection applies one layer down: two checks
 *  of one property, because the state that draws the spinner and the state
 *  that holds the deadline are different objects and either one clearing
 *  alone leaves the screen lying. */
export function revokeAcked(
  s: DevicesState, ack: { nonce: string; ok: boolean; reason: string | null },
): Transition<DevicesState> {
  if (s.pendingNonce !== ack.nonce) return { state: s, effects: [] };
  return {
    state: {
      ...s,
      pending: null,
      pendingNonce: null,
      lastError: ack.ok ? null : revokeRefusalSentence(ack.reason),
      lastErrorKey: ack.ok ? null : ack.nonce,
    },
    effects: [],
  };
}

/** Nothing came back inside this device's own deadline.
 *
 *  Said as silence rather than as a refusal, because they are different facts
 *  and have different next steps: a refusal means the server decided, and this
 *  means nobody knows — the revoke may have run. The listing the operator can
 *  ask for again is what settles it. */
export function revokeUnanswered(s: DevicesState, nonce: string): Transition<DevicesState> {
  if (s.pendingNonce !== nonce) return { state: s, effects: [] };
  return {
    state: {
      ...s,
      pending: null,
      pendingNonce: null,
      lastError: 'No answer. Open Settings again to see whether the phone is gone.',
      lastErrorKey: nonce,
    },
    effects: [],
  };
}
