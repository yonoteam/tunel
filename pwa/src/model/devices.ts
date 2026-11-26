import type { DeviceRow } from '../wire.js';
import type { Transition } from './types.js';

/** The module preserves server-supplied rows unchanged: `this_one`, `revocable` and
 * `note` depend on connection identity, recorded tunnel addresses and server
 * capabilities that this app cannot derive. Render each row as supplied or
 * omit it.
 *
 * Validate bodies here because this state slice is their sole consumer.
 * The listing populates rows and the acknowledgement resolves local revokes. */

export type Parsed<T> = { ok: true; value: T } | { ok: false; reason: string };

const bad = (reason: string): Parsed<never> => ({ ok: false, reason });
const isObj = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isBool = (v: unknown): v is boolean => typeof v === 'boolean';

/** The parser requires display and control fields. A missing name would draw an
 * empty line. Guessing `revocable` could either offer an unusable slider or
 * hide a working one. Skip invalid rows but keep the remaining listing.
 * An invalid body leaves the previous listing intact.
 *
 * The server sends `note`, including null. Also accept absence for older
 * servers without changing its meaning. */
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

/** The parser requires an explicit boolean outcome because this acknowledgement
 * reports whether access was removed. Do not resolve an unreadable result
 * optimistically. Require a nonce to match the request. */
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

/** Translate known server refusal reasons into next steps. Keep root
 * helper reasons as raw words via the fallback, because they describe
 * WireGuard failures separately from server identity failures. The fallback
 * also keeps newer-server reasons visible without inventing explanations. */
const REFUSAL_SENTENCES: Record<string, string> = {
  self: 'A phone cannot revoke itself.',
  'unknown-device': 'Phone not found — it may already be gone.',
  registry: 'Can’t revoke this phone from here. Do it at the desk.',
  'peer-shared': 'This phone shares a tunnel address with another, so revoking it would cut off both. Do it at the desk.',
  'helper-unavailable': 'Revoking isn’t available here. Nothing was taken away.',
  'identity-not-removed': 'Off the tunnel, but still paired. Finish this at the desk.',
};

export function revokeRefusalSentence(reason: string | null): string {
  if (reason === null || reason === '') return 'Revoke refused.';
  return REFUSAL_SENTENCES[reason] ?? `Revoke refused (${reason}).`;
}

export interface DevicesState {
  readonly rows: readonly DeviceRow[];
  /** At most one revoke is pending. Keep its id to display progress
   * on the row whose irreversible slide was committed. */
  readonly pending: string | null;
  /** Check the signed request’s nonce independently of its pending
   * row id so a stale acknowledgement cannot settle another revoke. */
  readonly pendingNonce: string | null;
  readonly lastError: string | null;
  /** Key error dismissal by request nonce so the next revoke’s
   * answer is still visible. */
  readonly lastErrorKey: string | null;

  readonly renameError: string | null;
  /** Distinguish repeated refusals so each can reopen the name field. */
  readonly renameRefusals: number;
  /** Retry a listing deferred while disconnected on the next `live`
   * event if Settings remains open. Clear the flag on close. */
  readonly owed: boolean;
}

export const initialDevices: DevicesState = {
  rows: [], pending: null, pendingNonce: null, lastError: null, lastErrorKey: null,
  renameError: null, renameRefusals: 0, owed: false,
};

export function devicesAskSent(s: DevicesState, sent: boolean): DevicesState {
  return s.owed === !sent ? s : { ...s, owed: !sent };
}

/** Local validation and server refusals use the same rename sentences. */
export const RENAME_SENTENCE = {
  blank: 'Enter a name.',
  too_long: 'Use at most 32 characters.',
} as const;

/** The transition clears the previous name’s refusal when a new rename starts. */
export function renameAsked(s: DevicesState): Transition<DevicesState> {
  return { state: { ...s, renameError: null }, effects: [] };
}

export function renameRefused(s: DevicesState, reason: 'blank' | 'too_long'): Transition<DevicesState> {
  return {
    state: { ...s, renameError: RENAME_SENTENCE[reason], renameRefusals: s.renameRefusals + 1 },
    effects: [],
  };
}

/** Replace the complete device set rather than merge, which could
 * retain a device removed elsewhere. Preserve a pending revoke: its own
 * refresh is requested after its acknowledgement clears the pending row.
 * A listing during the revoke belongs to another request. */
export function devicesListed(s: DevicesState, rows: readonly DeviceRow[]): Transition<DevicesState> {
  return { state: { ...s, rows: [...rows] }, effects: [] };
}

export function revokeAsked(s: DevicesState, deviceId: string, nonce: string): Transition<DevicesState> {
  return { state: { ...s, pending: deviceId, pendingNonce: nonce, lastError: null, lastErrorKey: null }, effects: [] };
}

/** Check the model’s pending nonce as well as the connection’s
 * correlation. The model controls the spinner and the connection controls
 * the deadline. Settling only one could leave inconsistent progress. */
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

/** A missing answer does not mean refusal: the revoke may have run.
 * Report uncertainty and request a fresh listing to establish whether
 * the device remains enrolled. */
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
