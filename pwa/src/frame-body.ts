import type { Harness, HarnessModelEntry } from './views/types.js';
import type {
  ActivityCapabilities, ActivityRow, DiskWarning, FoundTranscript, NativeCapabilities,
} from './model/types.js';
// Device-body parsers stay with their only state consumer.
// The `devices.ts` imports are type-only, so this import creates no cycle.
import { parseDeviceList, parseRevokeAck } from './model/devices.js';
import { APP_REFUSALS } from './model/refusals.js';
import type { AppRefusal } from './model/refusals.js';
import type {
  HarnessLimits, LaunchModelEntry, LaunchModelsAnswer, UsageLimits, UsageWindow,
} from './wire.js';

/** Validate bodies before passing fields to views. Defaults such as
 * `?? []` do not reject a string where an array is required. Invalid frames
 * are ignored rather than partially rendered across server/app version skew.
 *
 * Noise and enrolment authenticate frames. These checks do not replace the
 * security boundary in `tunneld/src/session.rs`. Optional fields preserve
 * older-server defaults when absent and reject incorrect types when present.
 * Required identity, range and outcome fields are checked by each parser.
 *
 * Unknown fields are tolerated so additive protocol changes need no version
 * bump. A bump makes installed copies unusable until force-closed. Signed
 * payloads sent by the app have separate, strict authority checks. */
export type Parsed<T> = { ok: true; value: T } | { ok: false; reason: string };

const bad = (reason: string): Parsed<never> => ({ ok: false, reason });
const isObj = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isPositiveSafe = (v: unknown): v is number =>
  typeof v === 'number' && Number.isSafeInteger(v) && v > 0;
const isNonnegativeSafe = (v: unknown): v is number =>
  typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;

export type DictationFailureStage = 'admission' | 'upload' | 'partial' | 'final';
export type DictationFailureReason =
  | 'busy' | 'unavailable' | 'expired' | 'refused' | 'too_large'
  | 'timeout' | 'no_speech' | 'interrupted';
const DICTATION_STAGES = new Set<unknown>(['admission', 'upload', 'partial', 'final']);
const DICTATION_REASONS = new Set<unknown>([
  'busy', 'unavailable', 'expired', 'refused', 'too_large', 'timeout', 'no_speech', 'interrupted',
]);

function dictationIdentity(body: unknown): Parsed<{
  raw: Record<string, unknown>; model_id: string; request_id: string;
}> {
  if (!isObj(body)) return bad('a dictation result body must be an object');
  if (!isStr(body.model_id) || body.model_id === '') return bad('a dictation result needs a model_id');
  if (!isStr(body.request_id) || body.request_id === '') return bad('a dictation result needs a request_id');
  return { ok: true, value: { raw: body, model_id: body.model_id, request_id: body.request_id } };
}

export function parseDictationReady(body: unknown): Parsed<{
  model_id: string; request_id: string; token: string;
}> {
  const base = dictationIdentity(body);
  if (!base.ok) return base;
  const { raw, model_id, request_id } = base.value;
  if (!isStr(raw.token) || raw.token === '') return bad('a dictation-ready result needs a token');
  return { ok: true, value: { model_id, request_id, token: raw.token } };
}

export function parseDictationPartial(body: unknown): Parsed<{
  model_id: string; request_id: string; revision: number; text: string; audio_through_ms: number;
}> {
  const base = dictationIdentity(body);
  if (!base.ok) return base;
  const { raw, model_id, request_id } = base.value;
  if (!isPositiveSafe(raw.revision)) return bad('a dictation partial needs a positive safe revision');
  if (!isStr(raw.text)) return bad('a dictation partial needs text');
  if (!isNonnegativeSafe(raw.audio_through_ms)) return bad('a dictation partial needs a safe audio watermark');
  return { ok: true, value: {
    model_id, request_id, revision: raw.revision, text: raw.text, audio_through_ms: raw.audio_through_ms,
  } };
}

export function parseDictationFinal(body: unknown): Parsed<{
  model_id: string; request_id: string; revision: number; text: string;
}> {
  const base = dictationIdentity(body);
  if (!base.ok) return base;
  const { raw, model_id, request_id } = base.value;
  if (!isPositiveSafe(raw.revision)) return bad('a dictation final needs a positive safe revision');
  if (!isStr(raw.text)) return bad('a dictation final needs text');
  return { ok: true, value: { model_id, request_id, revision: raw.revision, text: raw.text } };
}

export function parseDictationFailed(body: unknown): Parsed<{
  model_id: string; request_id: string; stage: DictationFailureStage; reason: DictationFailureReason;
}> {
  const base = dictationIdentity(body);
  if (!base.ok) return base;
  const { raw, model_id, request_id } = base.value;
  if (!DICTATION_STAGES.has(raw.stage)) return bad('a dictation failure needs a known stage');
  if (!DICTATION_REASONS.has(raw.reason)) return bad('a dictation failure needs a known reason');
  return { ok: true, value: {
    model_id, request_id,
    stage: raw.stage as DictationFailureStage,
    reason: raw.reason as DictationFailureReason,
  } };
}

/** Command acknowledgements require a non-empty nonce for correlation.
 * This parser serves `stop_ack`, `launch_ack`, `resume_ack`, `forget_ack`
 * and `chat_ack`. Chat acknowledgements are applied in `model/chat.ts`
 * rather than a connection `note*Ack` method. */
export function parseAck(body: unknown): Parsed<{ nonce: string; result?: string; model_id?: string }> {
  if (!isObj(body)) return bad('an ack body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('an ack needs a nonce to be matched against');
  if (body.result !== undefined && !isStr(body.result)) return bad('result must be a string');
  if (body.model_id !== undefined && !isStr(body.model_id)) return bad('model_id must be a string');
  return {
    ok: true,
    value: {
      nonce: body.nonce,
      ...(body.result !== undefined ? { result: body.result } : {}),
      ...(body.model_id !== undefined ? { model_id: body.model_id } : {}),
    },
  };
}

/** Native cancellation must name the exact generation so an outcome
 * cannot be applied to another activation. Accept new result words from
 * newer servers without leaving the nonce pending. */
export function parseCancelNativeAck(body: unknown): Parsed<{
  nonce: string; model_id: string; native_generation: number; result: string;
}> {
  if (!isObj(body)) return bad('a cancel_native_ack body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a cancellation ack needs a nonce');
  if (!isStr(body.model_id)) return bad('a cancellation ack needs a model_id');
  // Rust serializes `u64` generations as JSON integers. Reject rounded
  // JavaScript values that could identify a different activation.
  if (typeof body.native_generation !== 'number'
    || !Number.isSafeInteger(body.native_generation) || body.native_generation < 0) {
    return bad('native_generation must be a non-negative safe integer');
  }
  if (!isStr(body.result)) return bad('result must be a string');
  return {
    ok: true,
    value: {
      nonce: body.nonce, model_id: body.model_id,
      native_generation: body.native_generation, result: body.result,
    },
  };
}

/** The parser preserves wire order and unknown result words. Dropping a new result
 * would make a partial bulk-removal response appear to contain no outcome. */
export function parseForgetManyAck(body: unknown): Parsed<{
  nonce: string; results: Array<{ model_id: string; result: string }>;
}> {
  if (!isObj(body)) return bad('a forget_many_ack body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a bulk-removal ack needs a nonce');
  if (!Array.isArray(body.results)) return bad('results must be an array');
  const results: Array<{ model_id: string; result: string }> = [];
  for (const entry of body.results) {
    if (!isObj(entry)) return bad('each bulk-removal result must be an object');
    if (!isStr(entry.model_id)) return bad('each bulk-removal result needs a model_id');
    if (!isStr(entry.result)) return bad('each bulk-removal result needs a result');
    results.push({ model_id: entry.model_id, result: entry.result });
  }
  return { ok: true, value: { nonce: body.nonce, results } };
}

/** The parser keeps the harness’s failure sentence in `detail` for display. Require
 * `result`: each compaction outcome has a different meaning, and an absent
 * one would leave the sheet unable to explain the outcome. */
export function parseCompactAck(
  body: unknown,
): Parsed<{ nonce: string; model_id: string; result: string; detail?: string }> {
  if (!isObj(body)) return bad('a compact ack body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a compact ack needs a nonce');
  if (!isStr(body.model_id) || body.model_id === '') return bad('a compact ack needs a model_id');
  if (!isStr(body.result) || body.result === '') return bad('a compact ack needs a result');
  if (body.detail !== undefined && !isStr(body.detail)) return bad('detail must be a string');
  return {
    ok: true,
    value: {
      nonce: body.nonce,
      model_id: body.model_id,
      result: body.result,
      ...(body.detail !== undefined ? { detail: body.detail } : {}),
    },
  };
}

/** The parser requires `result` so the sheet can distinguish model-switch outcomes.
 * Preserve `detail`, supplied by the harness on failure or the control plane
 * on refusal. Keep a separate parser from `parseCompactAck` so version-skew
 * errors name the acknowledgement that failed validation. */
export function parseHarnessModelAck(
  body: unknown,
): Parsed<{ nonce: string; model_id: string; result: string; detail?: string }> {
  if (!isObj(body)) return bad('a harness model ack body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a harness model ack needs a nonce');
  if (!isStr(body.model_id) || body.model_id === '') return bad('a harness model ack needs a model_id');
  if (!isStr(body.result) || body.result === '') return bad('a harness model ack needs a result');
  if (body.detail !== undefined && !isStr(body.detail)) return bad('detail must be a string');
  return {
    ok: true,
    value: {
      nonce: body.nonce,
      model_id: body.model_id,
      result: body.result,
      ...(body.detail !== undefined ? { detail: body.detail } : {}),
    },
  };
}

/** The parser matches `proto::payload::LaunchModelsAnswer`. The wheel has tags only
 * for `local` and `cloud`, so reject other supplied places. Require
 * `unreachable` to distinguish an empty offer from a harness that did not
 * answer. */
export function parseLaunchModelsAnswer(body: unknown): Parsed<LaunchModelsAnswer> {
  if (!isObj(body)) return bad('a launch models answer body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a launch models answer needs a nonce');
  if (!Array.isArray(body.models)) return bad('models must be a list');
  const models: LaunchModelEntry[] = [];
  for (const m of body.models) {
    if (!isObj(m) || !isStr(m.id) || !isStr(m.label)) return bad('every model needs an id and a label');
    if (m.place !== undefined && m.place !== 'local' && m.place !== 'cloud') {
      return bad('a model\'s place must be local or cloud');
    }
    models.push({ id: m.id, label: m.label, ...(m.place !== undefined ? { place: m.place } : {}) });
  }
  if (!Array.isArray(body.recent) || !body.recent.every(isStr)) return bad('recent must be a list of ids');
  if (body.default !== undefined && !isStr(body.default)) return bad('default must be a string');
  if (typeof body.unreachable !== 'boolean') return bad('unreachable must be a boolean');
  return {
    ok: true,
    value: {
      nonce: body.nonce,
      models,
      recent: body.recent as string[],
      ...(body.default !== undefined ? { default: body.default } : {}),
      unreachable: body.unreachable,
    },
  };
}

/** Mirror `proto::payload::WriteRefusal`: why one part of a save wrote
 * nothing. */
export const WRITE_REFUSALS = [
  'too_large', 'not_a_file', 'outside', 'unreadable', 'incomplete', 'busy', 'read_only',
] as const;
export type WriteRefusal = (typeof WRITE_REFUSALS)[number];

/** The answer to one part of a save, matching `proto::payload::FileWrite`.
 * `sha256` is present exactly on `saved` (the new file) and `changed` (the
 * file on disk), and `reason` exactly on `refused`. */
export type FileWrite = {
  model_id: string; path: string; upload_id: string; part: number; nonce: string;
} & (
  | { outcome: 'received' }
  | { outcome: 'saved' | 'changed'; sha256: string }
  | { outcome: 'refused'; reason: WriteRefusal }
);

const isSha256Hex = (v: unknown): v is string =>
  isStr(v) && v.length === 64 && /^[0-9a-f]+$/.test(v);

/** The parser matches `proto::payload::FileWrite`. A save's outcome decides
 * whether a resident's work is kept, so an answer whose outcome, hash or
 * reason does not fit is refused rather than read as some outcome. */
export function parseFileWrite(body: unknown): Parsed<FileWrite> {
  if (!isObj(body)) return bad('a file_write body must be an object');
  const { model_id, path, upload_id, part, outcome, sha256, reason, nonce } = body;
  if (!isStr(model_id)) return bad('model_id must be a string');
  if (!isStr(path)) return bad('path must be a string');
  if (!isStr(upload_id)) return bad('upload_id must be a string');
  if (!isNum(part) || !Number.isInteger(part) || part < 0) return bad('part must be a count');
  if (!isStr(nonce) || nonce === '') return bad('a file_write answer needs a nonce');
  if (sha256 !== undefined && !isSha256Hex(sha256)) return bad('sha256 must be 64 lower-case hex characters');
  if (reason !== undefined && !(WRITE_REFUSALS as readonly unknown[]).includes(reason)) {
    return bad('a save was refused for a reason this app has no word for');
  }
  const base = { model_id, path, upload_id, part, nonce };
  switch (outcome) {
    case 'received':
      if (sha256 !== undefined || reason !== undefined) return bad('a received part carries no hash or reason');
      return { ok: true, value: { ...base, outcome } };
    case 'saved':
    case 'changed':
      if (sha256 === undefined || reason !== undefined) return bad(`a ${outcome} answer carries a hash and no reason`);
      return { ok: true, value: { ...base, outcome, sha256 } };
    case 'refused':
      if (reason === undefined || sha256 !== undefined) return bad('a refused part carries a reason and no hash');
      return { ok: true, value: { ...base, outcome, reason: reason as WriteRefusal } };
    default:
      return bad('outcome must be received, saved, changed or refused');
  }
}

/** The answer type matches `proto::payload::ResolvePathsAnswer`: `busy` provides no file
 * results. Otherwise each candidate has a root-relative path or `null`
 * at its original position. */
export type ResolvePathsAnswer =
  | { nonce: string; busy: true }
  | { nonce: string; results: ({ path: string } | null)[] };

const isRootRelative = (path: string): boolean =>
  path !== '' && !path.startsWith('/') && !path.split('/').includes('..');

/** The parser preserves `busy` instead of converting it to an empty file result: no disk lookup occurred.
 * Reject the whole answer if any result is invalid. Removing one would
 * shift positional matches onto the wrong candidates. */
export function parseResolvePathsAnswer(body: unknown): Parsed<ResolvePathsAnswer> {
  if (!isObj(body)) return bad('a resolve paths answer body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a resolve paths answer needs a nonce');
  if (body.busy !== undefined && typeof body.busy !== 'boolean') return bad('busy must be a boolean');
  const busy = body.busy === true;
  if (body.results === undefined) {
    return busy
      ? { ok: true, value: { nonce: body.nonce, busy: true } }
      : bad('a resolve paths answer is busy or carries results');
  }
  if (busy) return bad('a busy resolve paths answer carries no results');
  if (!Array.isArray(body.results)) return bad('results must be a list');
  const results: ({ path: string } | null)[] = [];
  for (const r of body.results) {
    if (r === null) {
      results.push(null);
      continue;
    }
    if (!isObj(r) || !isStr(r.path)) return bad('every result is a path or null');
    if (!isRootRelative(r.path)) return bad('a resolved path must be relative to the root');
    results.push({ path: r.path });
  }
  return { ok: true, value: { nonce: body.nonce, results } };
}

export type FinishedChildRow = ActivityRow & { readonly slim?: true };
export type FinishedChildEntry =
  | { readonly id: string; readonly row: FinishedChildRow }
  | { readonly id: string; readonly absent: true }
  | { readonly id: string; readonly retry: true };
export type FinishedChildrenAnswer =
  | {
    readonly nonce: string;
    /** Empty string is the deterministic sentinel for an empty hidden set. */
    readonly finished_generation: string;
    readonly rows: readonly FinishedChildRow[];
    readonly total: number;
    readonly next?: string;
  }
  | {
    readonly nonce: string;
    readonly finished_generation: string;
    readonly entries: readonly FinishedChildEntry[];
  };

const FINISHED_CHILD_NONCE_BYTES = 128;
const FINISHED_CHILD_CURSOR_BYTES = 256;
const U64_MAX = 18446744073709551615n;
const utf8 = new TextEncoder();

function validFinishedCursor(value: unknown): value is string {
  if (!isStr(value) || value === '' || utf8.encode(value).length > FINISHED_CHILD_CURSOR_BYTES) {
    return false;
  }
  const colon = value.indexOf(':');
  if (colon < 1 || colon === value.length - 1) return false;
  const createdAt = value.slice(0, colon);
  return /^\+?[0-9]+$/.test(createdAt) && BigInt(createdAt) <= U64_MAX;
}

function parseFinishedChildRow(raw: unknown): FinishedChildRow | null {
  if (!isObj(raw) || (raw.slim !== undefined && typeof raw.slim !== 'boolean')) return null;
  const row = parseModelRow(raw);
  if (!row) return null;
  return raw.slim === true ? { ...row, slim: true } : row;
}

/** The parser uses the activity-map row parser for both finished-children answer
 * forms so a slim row cannot bypass reader-field checks or gain defaults
 * from a second parser. */
export function parseFinishedChildrenAnswer(body: unknown): Parsed<FinishedChildrenAnswer> {
  if (!isObj(body)) return bad('a finished children answer body must be an object');
  if (!isStr(body.nonce) || body.nonce === ''
    || utf8.encode(body.nonce).length > FINISHED_CHILD_NONCE_BYTES) {
    return bad('a finished children answer needs a bounded nonce');
  }
  if (!isStr(body.finished_generation)) return bad('finished_generation must be a string');
  const list = body.rows !== undefined || body.total !== undefined || body.next !== undefined;
  const ids = body.entries !== undefined;
  if (list === ids) return bad('a finished children answer is one form');
  if (list) {
    if (!Array.isArray(body.rows)) return bad('rows must be a list');
    if (!isNum(body.total) || !Number.isSafeInteger(body.total) || body.total < 0) {
      return bad('total must be a non-negative integer');
    }
    if (body.next !== undefined && !validFinishedCursor(body.next)) {
      return bad('next must be a bounded u64 cursor');
    }
    const rows: FinishedChildRow[] = [];
    for (const raw of body.rows) {
      const row = parseFinishedChildRow(raw);
      if (!row) return bad('a finished child row is malformed');
      rows.push(row);
    }
    return { ok: true, value: {
      nonce: body.nonce,
      finished_generation: body.finished_generation,
      rows,
      total: body.total,
      ...(body.next !== undefined ? { next: body.next } : {}),
    } };
  }
  if (!Array.isArray(body.entries)) return bad('entries must be a list');
  const entries: FinishedChildEntry[] = [];
  for (const raw of body.entries) {
    if (!isObj(raw) || !isStr(raw.id) || raw.id === '') return bad('an entry needs an id');
    const variants = Number(raw.row !== undefined) + Number(raw.absent === true) + Number(raw.retry === true);
    if (variants !== 1 || (raw.absent !== undefined && typeof raw.absent !== 'boolean')
      || (raw.retry !== undefined && typeof raw.retry !== 'boolean')) {
      return bad('an entry has one result');
    }
    if (raw.row !== undefined) {
      const row = parseFinishedChildRow(raw.row);
      if (!row || row.id !== raw.id) return bad('an entry row must match its id');
      entries.push({ id: raw.id, row });
    } else if (raw.absent === true) {
      entries.push({ id: raw.id, absent: true });
    } else {
      entries.push({ id: raw.id, retry: true });
    }
  }
  return { ok: true, value: {
    nonce: body.nonce,
    finished_generation: body.finished_generation,
    entries,
  } };
}

/** Several approval cards can be pending for one session. Require
 * `request_id` as well as the nonce to identify the card. The generic
 * `parseAck` drops fields it does not name, so extend its result here. */
export function parseApprovalAck(
  body: unknown,
): Parsed<{ nonce: string; request_id: string; result?: string; model_id?: string }> {
  const ack = parseAck(body);
  if (!ack.ok) return ack;
  const requestId = (body as Record<string, unknown>).request_id;
  if (!isStr(requestId) || requestId === '') {
    return bad('an approval ack needs the request id it answers');
  }
  return { ok: true, value: { ...ack.value, request_id: requestId } };
}

interface Entry { name: string; sessions: number; modified: number }

function parseEntry(v: unknown): Entry | null {
  if (!isObj(v)) return null;
  if (!isStr(v.name) || !isNum(v.sessions) || !isNum(v.modified)) return null;
  return { name: v.name, sessions: v.sessions, modified: v.modified };
}

export function parseListing(body: unknown): Parsed<{
  path: string; parent: string | null; root?: string; here_sessions?: number;
  entries: Entry[]; error?: string; reason?: string;
}> {
  if (!isObj(body)) return bad('a listing body must be an object');
  const { path, parent, root, here_sessions, entries, error, reason, nonce } = body;
  if (path !== undefined && !isStr(path)) return bad('path must be a string');
  // Older servers may omit the browse nonce. Validate its type here but
  // leave it out of the result: `ConnFiles.noteListing` correlates before parsing
  // so even an invalid listing is attributed to its request. Returning a
  // second copy would allow callers to reverse that ordering.
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  if (parent !== undefined && parent !== null && !isStr(parent)) return bad('parent must be a string or null');
  if (root !== undefined && !isStr(root)) return bad('root must be a string');
  if (here_sessions !== undefined && !isNum(here_sessions)) return bad('here_sessions must be a number');
  if (error !== undefined && !isStr(error)) return bad('error must be a string');
  if (reason !== undefined && !isStr(reason)) return bad('reason must be a string');
  // An array default cannot reject strings. Validate before iteration.
  if (entries !== undefined && !Array.isArray(entries)) return bad('entries must be an array');
  const parsedEntries: Entry[] = [];
  for (const raw of (entries as unknown[] | undefined) ?? []) {
    const e = parseEntry(raw);
    // Reject the whole listing instead of rendering an incomplete row
    // such as "undefined sessions running".
    if (!e) return bad('an entry is missing its name, session count or modified time');
    parsedEntries.push(e);
  }
  return {
    ok: true,
    value: {
      path: isStr(path) ? path : '',
      parent: isStr(parent) ? parent : null,
      entries: parsedEntries,
      ...(root !== undefined ? { root } : {}),
      ...(here_sessions !== undefined ? { here_sessions } : {}),
      ...(error !== undefined ? { error } : {}),
      ...(reason !== undefined ? { reason } : {}),
    },
  };
}

/** The server omits `harness` for its Claude default. Absence means Claude,
 * with no separate missing-harness state in the app. An unknown word
 * also defaults to Claude so version skew cannot hide a running resident
 * or its stop control. A wrong badge is preferable to losing that control.
 * Signed launches use a stricter rule: an unknown harness there would
 * select a process with write authority over a directory. */
function parseHarness(v: unknown): Harness {
  return v === 'codex' ? 'codex' : 'claude-code';
}

/** Omit unknown providers so a newer server’s resident remains visible
 * and stoppable even when this app cannot label its provider. */
function parseProvider(v: unknown): 'ollama' | undefined {
  return v === 'ollama' ? 'ollama' : undefined;
}

const NO_NATIVE_CAPABILITIES: NativeCapabilities = {
  direct_input: false, cooperative_cancel: false, context_usage: false,
  model_selection: false, compaction: false, file_root: false,
};

function parseCapabilities(v: unknown): ActivityCapabilities | null {
  if (v === undefined) return { coordinator: false };
  if (!isObj(v)) return null;
  if (typeof v.coordinator !== 'boolean') return null;
  // Validate `can_spawn` for compatibility with older wire rows.
  // It is excluded from the projection and cannot authorize a control.
  if (typeof v.can_spawn !== 'boolean') return null;
  return { coordinator: v.coordinator };
}

function parseNativeCapabilities(v: unknown): NativeCapabilities | null {
  if (v === undefined) return NO_NATIVE_CAPABILITIES;
  if (!isObj(v)) return null;
  const names = Object.keys(NO_NATIVE_CAPABILITIES) as (keyof NativeCapabilities)[];
  for (const name of names) {
    if (v[name] !== undefined && typeof v[name] !== 'boolean') return null;
  }
  return Object.fromEntries(names.map((name) => [name, v[name] === true])) as unknown as NativeCapabilities;
}

/** Each becomes a button that signs a
 * switch, so every field present is checked as text. */
function isHarnessModelEntry(v: unknown): v is HarnessModelEntry {
  return isObj(v) && isStr(v.id) && isStr(v.label)
    && (v.resolved === undefined || isStr(v.resolved));
}

function parseModelRow(v: unknown): ActivityRow | null {
  if (!isObj(v)) return null;
  if (!isStr(v.id) || !isStr(v.state) || !isNum(v.last_activity)) return null;
  if (v.name !== undefined && !isStr(v.name)) return null;
  if (v.reason !== undefined && !isStr(v.reason)) return null;
  if (v.dir !== undefined && !isStr(v.dir)) return null;
  if (v.created_at !== undefined && !isNum(v.created_at)) return null;
  if (v.pending_approvals !== undefined && !isNum(v.pending_approvals)) return null;
  for (const field of ['finished_children', 'failed_children'] as const) {
    if (v[field] !== undefined && (typeof v[field] !== 'number'
      || !Number.isInteger(v[field]) || v[field] < 0 || v[field] > 0xffff_ffff)) return null;
  }
  if (v.finished_generation !== undefined && !isStr(v.finished_generation)) return null;
  // Unknown non-empty harness/provider words use compatibility defaults.
  if (v.harness !== undefined && (!isStr(v.harness) || v.harness === '')) return null;
  if (v.provider !== undefined && (!isStr(v.provider) || v.provider === '')) return null;
  // Validate context fields independently. A reported `context_used`
  // without a window means usage was reported without its capacity.
  // No context field implies that another is present.
  if (v.context_pct !== undefined && !isNum(v.context_pct)) return null;
  if (v.context_used !== undefined && !isNum(v.context_used)) return null;
  if (v.context_window !== undefined && !isNum(v.context_window)) return null;
  if (v.context_threshold_pct !== undefined && !isNum(v.context_threshold_pct)) return null;
  // A resident may report its current model without offering a list,
  // such as when an older shim remains running after deploy. The sheet
  // explains each absence separately. Validate every offered name as text
  // because each becomes a button that signs a switch.
  if (v.harness_model !== undefined && !isStr(v.harness_model)) return null;
  if (v.harness_models !== undefined
    && !(Array.isArray(v.harness_models) && v.harness_models.every(isStr))) return null;
  if (v.harness_model_entries !== undefined
    && !(Array.isArray(v.harness_model_entries)
      && v.harness_model_entries.every(isHarnessModelEntry))) return null;
  // A stop may be in progress without a note. Check each field
  // independently and reject incorrect types: coercing a truthy string
  // could display `Stopping…` against the server’s actual state.
  if (v.stopping !== undefined && typeof v.stopping !== 'boolean') return null;
  if (v.stopping_note !== undefined && !isStr(v.stopping_note)) return null;
  // Allow older servers to omit workspace and execution metadata.
  // Reject invalid supplied values rather than guess grouping or capabilities.
  for (const field of [
    'workspace_id', 'workspace_label', 'parent_id', 'origin', 'execution_kind',
    'execution_owner_id', 'authority_owner_id', 'execution_scope', 'native_state',
  ] as const) {
    if (v[field] !== undefined && !isStr(v[field])) return null;
  }
  // Keep unknown non-empty Rust enum words for newer-server fallback.
  // Empty strings are invalid in the wire enums and conformance vectors.
  for (const field of ['origin', 'execution_kind', 'execution_scope', 'native_state'] as const) {
    if (v[field] === '') return null;
  }
  if (v.native_generation !== undefined
    && (typeof v.native_generation !== 'number'
      || !Number.isSafeInteger(v.native_generation) || v.native_generation < 0)) return null;
  const capabilities = parseCapabilities(v.capabilities);
  // Match `proto::payload::valid_native_task_label` so paths or prose
  // cannot be treated as task labels.
  if (v.native_task_label !== undefined && (typeof v.native_task_label !== 'string'
    || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(v.native_task_label))) return null;
  if (!capabilities) return null;
  const nativeCapabilities = parseNativeCapabilities(v.native_capabilities);
  if (!nativeCapabilities) return null;
  const executionKind = isStr(v.execution_kind) ? v.execution_kind : 'independent';
  const name = isStr(v.name) ? v.name : v.id;
  const origin = v.origin === 'spawned' ? 'tunel-spawned'
    : isStr(v.origin) ? v.origin : 'operator';
  return {
    id: v.id, state: v.state, last_activity: v.last_activity,
    finished_children: v.finished_children === undefined ? 0 : v.finished_children as number,
    failed_children: v.failed_children === undefined ? 0 : v.failed_children as number,
    ...(v.finished_generation !== undefined ? { finishedGeneration: v.finished_generation as string } : {}),
    harness: parseHarness(v.harness),
    ...(parseProvider(v.provider) ? { provider: 'ollama' as const } : {}),
    name,
    // Use `dir` only for display. Deriving a workspace key from it would
    // group legacy rows together. Give each legacy row its own workspace.
    workspace_id: isStr(v.workspace_id) ? v.workspace_id : `legacy-model:${v.id}`,
    workspace_label: isStr(v.workspace_label) ? v.workspace_label : name,
    ...(v.parent_id !== undefined ? { parent_id: v.parent_id as string } : {}),
    origin,
    capabilities,
    execution_kind: executionKind,
    ...(v.execution_owner_id !== undefined ? { execution_owner_id: v.execution_owner_id as string }
      : executionKind === 'independent' ? { execution_owner_id: v.id } : {}),
    ...(v.authority_owner_id !== undefined ? { authority_owner_id: v.authority_owner_id as string }
      : executionKind === 'independent' ? { authority_owner_id: v.id } : {}),
    execution_scope: isStr(v.execution_scope) ? v.execution_scope : 'unknown',
    ...(v.native_state !== undefined ? { native_state: v.native_state as string } : {}),
    ...(executionKind === 'native' && v.native_task_label !== undefined
      ? { native_task_label: v.native_task_label as string } : {}),
    ...(v.native_generation !== undefined ? { native_generation: v.native_generation as number } : {}),
    native_capabilities: nativeCapabilities,
    ...(v.reason !== undefined ? { reason: v.reason as string } : {}),
    ...(v.dir !== undefined ? { dir: v.dir as string } : {}),
    ...(v.created_at !== undefined ? { created_at: v.created_at as number } : {}),
    ...(v.pending_approvals !== undefined ? { pending_approvals: v.pending_approvals as number } : {}),
    ...(v.context_pct !== undefined ? { context_pct: v.context_pct as number } : {}),
    ...(v.context_used !== undefined ? { context_used: v.context_used as number } : {}),
    ...(v.context_window !== undefined ? { context_window: v.context_window as number } : {}),
    ...(v.context_threshold_pct !== undefined
      ? { context_threshold_pct: v.context_threshold_pct as number } : {}),
    ...(v.harness_model !== undefined ? { harness_model: v.harness_model as string } : {}),
    ...(v.harness_models !== undefined
      ? { harness_models: v.harness_models as string[] } : {}),
    ...(v.harness_model_entries !== undefined
      ? { harness_model_entries: (v.harness_model_entries as HarnessModelEntry[]).map((e) => ({
        id: e.id, label: e.label, ...(e.resolved !== undefined ? { resolved: e.resolved } : {}),
      })) } : {}),
    ...(v.stopping !== undefined ? { stopping: v.stopping as boolean } : {}),
    ...(v.stopping_note !== undefined ? { stopping_note: v.stopping_note as string } : {}),
  };
}

/** The parser requires a complete activity-map array. Missing or invalid `models`
 * would otherwise reach the session-list view as a non-array and break
 * the main screen. */
export function parseActivity(body: unknown): Parsed<{ models: ActivityRow[]; warnings?: DiskWarning[] }> {
  if (!isObj(body)) return bad('an activity map body must be an object');
  if (!Array.isArray(body.models)) return bad('models must be an array');
  const models: ActivityRow[] = [];
  for (const raw of body.models) {
    const row = parseModelRow(raw);
    if (!row) return bad('a session row is missing its id, state or last_activity');
    models.push(row);
  }
  const warnings: DiskWarning[] = [];
  if (body.warnings !== undefined) {
    if (!Array.isArray(body.warnings)) return bad('warnings must be an array');
    for (const w of body.warnings) {
      if (!isObj(w) || w.kind !== 'disk' || !isStr(w.path)
        || !isNum(w.available_bytes) || w.available_bytes < 0
        || !isNum(w.total_bytes) || w.total_bytes <= 0 || w.available_bytes > w.total_bytes
        || (w.level !== 'warning' && w.level !== 'emergency')) return bad('invalid disk warning');
      warnings.push({ kind: 'disk', path: w.path, available_bytes: w.available_bytes, total_bytes: w.total_bytes, level: w.level });
    }
  }
  return { ok: true, value: { models, ...(body.warnings !== undefined ? { warnings } : {}) } };
}

/** A missing notification list means no opt-ins, including on older
 * servers. Reject incorrect types because a default cannot turn a string
 * into a list of session ids. */
export function parseNotifyState(body: unknown): Parsed<{ models: string[] }> {
  if (!isObj(body)) return bad('a notify_state body must be an object');
  if (body.models === undefined) return { ok: true, value: { models: [] } };
  if (!Array.isArray(body.models) || !body.models.every(isStr)) {
    return bad('models must be a list of session ids');
  }
  return { ok: true, value: { models: body.models } };
}

/** The parser always accepts a heartbeat. The warning that the kill switch may be down
 * depends only on heartbeat arrival, not body fields. Rejecting an unreadable
 * body would discard evidence that the control plane is reachable.
 *
 * Include `t` only when readable. The app measures heartbeat age with its
 * own clock, so a fabricated timestamp would be worse than no timestamp. */
export function parseHeartbeat(body: unknown): Parsed<{ t?: number }> {
  const t = isObj(body) ? body.t : undefined;
  return { ok: true, value: isNum(t) ? { t } : {} };
}

/** The parser preserves a null harness exit code when the connection closed without
 * an exit status. Null differs from a clean zero. Both body fields are
 * optional for compatibility. The envelope identifies the session, so the
 * body’s `model_id` is only a convenience, but still must be text if present.
 * This parser is available before any body consumer is added to prevent
 * a future handler from relying on an unchecked cast. */
export function parseResidentExited(
  body: unknown,
): Parsed<{ model_id?: string; code?: number | null }> {
  if (!isObj(body)) return bad('a resident_exited body must be an object');
  if (body.model_id !== undefined && !isStr(body.model_id)) return bad('model_id must be a string');
  if (body.code !== undefined && body.code !== null && !isNum(body.code)) {
    return bad('code must be a number or null');
  }
  return {
    ok: true,
    value: {
      ...(isStr(body.model_id) ? { model_id: body.model_id } : {}),
      ...(body.code !== undefined ? { code: body.code as number | null } : {}),
    },
  };
}

/** Control-channel refusals describe commands with no session trace.
 * Require the command and reason so the caller can display the refusal.
 * `model/refusals.ts` decides vocabulary and display text separately.
 * Allow additional fields: the link record includes the sending device,
 * which the published record omits, and the body may grow additively. */
export function parseRefused(
  body: unknown,
): Parsed<{ command: string; because: string; nonce?: string }> {
  if (!isObj(body)) return bad('the body is not an object');
  if (!isStr(body.command)) return bad('it does not say which command');
  if (!isStr(body.because)) return bad('it does not say why');
  // A nonce is available only when the server parsed the refused payload.
  // Older records and most refusals omit it.
  if (body.nonce !== undefined && !isStr(body.nonce)) return bad('nonce must be a string');
  return {
    ok: true,
    value: {
      command: body.command,
      because: body.because,
      ...(body.nonce !== undefined ? { nonce: body.nonce } : {}),
    },
  };
}

/** Every file-entry field is required so the view cannot display an undefined
 * byte count. Reject the complete listing if an entry is invalid.
 * Keep `kind` open, including empty text: version skew must not hide a
 * file name just because this app cannot choose its icon. */
export interface FileEntry { name: string; kind: string; size: number; modified: number }

function parseFileEntry(v: unknown): FileEntry | null {
  if (!isObj(v)) return null;
  if (!isStr(v.name) || !isStr(v.kind) || !isNum(v.size) || !isNum(v.modified)) return null;
  return { name: v.name, kind: v.kind, size: v.size, modified: v.modified };
}

/** File listings enumerate names within the session root. The launch
 * picker’s `parseListing` lists only directories and counts residents.
 * Here `path` is root-relative and an empty string names the root. A failed
 * read carries `error` without entries, so absent entries default to an
 * empty array. */
export function parseFileListing(body: unknown): Parsed<{
  model_id: string; path: string; entries: FileEntry[];
  truncated?: number; error?: string; nonce?: string;
}> {
  if (!isObj(body)) return bad('a file listing body must be an object');
  const { model_id, path, entries, truncated, error, nonce } = body;
  if (model_id !== undefined && !isStr(model_id)) return bad('model_id must be a string');
  if (path !== undefined && !isStr(path)) return bad('path must be a string');
  if (error !== undefined && !isStr(error)) return bad('error must be a string');
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  // Preserve absence of the truncation count. The server omits it
  // for an uncapped listing instead of sending zero.
  if (truncated !== undefined && !isNum(truncated)) return bad('truncated must be a number');
  if (entries !== undefined && !Array.isArray(entries)) return bad('entries must be an array');
  const parsedEntries: FileEntry[] = [];
  for (const raw of (entries as unknown[] | undefined) ?? []) {
    const e = parseFileEntry(raw);
    if (!e) return bad('an entry is missing its name, kind, size or modified time');
    parsedEntries.push(e);
  }
  return {
    ok: true,
    value: {
      model_id: isStr(model_id) ? model_id : '',
      path: isStr(path) ? path : '',
      entries: parsedEntries,
      ...(truncated !== undefined ? { truncated: truncated as number } : {}),
      ...(error !== undefined ? { error } : {}),
      ...(nonce !== undefined ? { nonce } : {}),
    },
  };
}

/** The parser requires `total`, `offset` and `length`, which have existed since file
 * windows were introduced. Zero is a valid value, so defaults could silently
 * place a middle window at the top, prevent advancing to the next window,
 * or size the rail against a false total.
 *
 * An absent `first_line` means the file exceeds the server’s line-count
 * ceiling and the reader shows a percentage. Zero cannot mean unknown for
 * a 1-based line number. The server sets `refused` (`not_text`, `unreadable`,
 * `too_large`) instead of `text`. Keep refusal words open for the display
 * layer’s vocabulary handling. */
export function parseFileWindow(body: unknown): Parsed<{
  model_id: string; path: string; total: number; offset: number; length: number;
  text: string; first_line?: number; refused?: string; nonce?: string;
}> {
  if (!isObj(body)) return bad('a file window body must be an object');
  const { model_id, path, total, offset, length, first_line, text, refused, nonce } = body;
  if (model_id !== undefined && !isStr(model_id)) return bad('model_id must be a string');
  if (path !== undefined && !isStr(path)) return bad('path must be a string');
  if (!isNum(total)) return bad('a window must say how large the whole file is');
  if (!isNum(offset)) return bad('a window must say where in the file it starts');
  if (!isNum(length)) return bad('a window must say how many bytes of the file it covers');
  if (first_line !== undefined && !isNum(first_line)) return bad('first_line must be a number');
  if (text !== undefined && !isStr(text)) return bad('text must be a string');
  if (refused !== undefined && !isStr(refused)) return bad('refused must be a string');
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  return {
    ok: true,
    value: {
      model_id: isStr(model_id) ? model_id : '',
      path: isStr(path) ? path : '',
      total, offset, length,
      text: isStr(text) ? text : '',
      ...(first_line !== undefined ? { first_line: first_line as number } : {}),
      ...(refused !== undefined ? { refused } : {}),
      ...(nonce !== undefined ? { nonce } : {}),
    },
  };
}

/** The parser matches `proto::payload::FoundTranscript`. Require page positions
 * `from`, `end`, `size`: zero is a valid position and defaults could place a
 * page incorrectly. Require `model_id` to match the open screen. Leave record
 * validation to the trace renderer, which displays unknown shapes as raw text. */
export function parseFoundTranscript(body: unknown): Parsed<FoundTranscript> {
  if (!isObj(body)) return bad('a found transcript body must be an object');
  const { model_id, records, from, end, size, too_large, refused, nonce } = body;
  if (!isStr(model_id)) return bad('a found transcript must name the row it answers');
  if (!Array.isArray(records)) return bad('records must be a list');
  if (!isNonnegativeSafe(from)) return bad('a page must say where it starts');
  if (!isNonnegativeSafe(end)) return bad('a page must say where it ends');
  if (!isNonnegativeSafe(size)) return bad('a page must say how large the transcript is');
  if (too_large !== undefined && !isNonnegativeSafe(too_large)) return bad('too_large must be a count');
  if (refused !== undefined && !isStr(refused)) return bad('refused must be a string');
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  return {
    ok: true,
    value: {
      model_id, records, from, end, size,
      ...(too_large !== undefined ? { too_large } : {}),
      ...(refused !== undefined ? { refused } : {}),
      ...(nonce !== undefined ? { nonce } : {}),
    },
  };
}

/** A preview token permits repeated requests during its lifetime. Reloads
 * and PDF byte-range reads need more than one GET. Reject absent or empty
 * tokens rather than construct an unusable URL.
 *
 * Accept only `pdf`, the sole kind the server serves and the engine’s viewer
 * opens. Reject older page-kind responses. Ignore surplus fields such as
 * `scripts` under the usual additive compatibility rule. */
export function parsePreviewReady(body: unknown): Parsed<{
  model_id: string; token: string; kind: 'pdf'; nonce?: string;
}> {
  if (!isObj(body)) return bad('a preview_ready body must be an object');
  const { model_id, token, kind, nonce } = body;
  if (model_id !== undefined && !isStr(model_id)) return bad('model_id must be a string');
  if (!isStr(token) || token === '') return bad('a preview that names no token redeems nothing');
  if (kind !== 'pdf') return bad('a preview is served only as a pdf');
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  return {
    ok: true,
    value: {
      model_id: isStr(model_id) ? model_id : '',
      token, kind,
      ...(nonce !== undefined ? { nonce } : {}),
    },
  };
}

/** A nonce is required to identify the pending file. Reason words stay open
 * so a newer server can use the existing generic fallback sentence. */
export function parsePreviewRefused(body: unknown): Parsed<{nonce: string; reason: string}> {
  if (!isObj(body)) return bad('a preview_refused body must be an object');
  const {nonce, reason} = body;
  if (!isStr(nonce) || nonce === '') return bad('a preview refusal must name its request');
  if (!isStr(reason)) return bad('a preview refusal reason must be a string');
  return {ok: true, value: {nonce, reason}};
}

/** The ready-app type matches `proto::payload::AppReady`. Require a non-empty origin for the
 * frame’s `src` and `started` to decide whether to reload the frame. */
export interface AppReady {
  model_id: string; path: string; name: string; origin: string; started: boolean; nonce?: string; manifest?: boolean;
}

export function parseAppReady(body: unknown): Parsed<AppReady> {
  if (!isObj(body)) return bad('an app_ready body must be an object');
  const { model_id, path, name, origin, started, nonce, manifest } = body;
  if (!isStr(model_id)) return bad('an open app must name its session');
  if (!isStr(path)) return bad('an open app must name its folder');
  if (!isStr(name)) return bad('an open app must have a name');
  if (!isStr(origin) || origin === '') return bad('an app with no origin cannot be framed');
  if (typeof started !== 'boolean') return bad('started must be a boolean');
  if (manifest !== undefined && typeof manifest !== 'boolean') return bad('manifest must be a boolean');
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  return {
    ok: true,
    value: { model_id, path, name, origin, started, ...(nonce !== undefined ? { nonce } : {}), ...(manifest !== undefined ? { manifest } : {}) },
  };
}

/** The refusal type matches `proto::payload::AppRefused`. Require a recognized reason
 * because it selects the refusal sentence. */
export interface AppRefused {
  model_id: string; path: string; reason: AppRefusal; detail?: string; nonce?: string;
}

export function parseAppRefused(body: unknown): Parsed<AppRefused> {
  if (!isObj(body)) return bad('an app_refused body must be an object');
  const { model_id, path, reason, detail, nonce } = body;
  if (!isStr(model_id)) return bad('a refused app must name its session');
  if (!isStr(path)) return bad('a refused app must name its folder');
  if (!isStr(reason) || !(APP_REFUSALS as readonly string[]).includes(reason)) {
    return bad('an app was refused for a reason this app has no word for');
  }
  if (detail !== undefined && !isStr(detail)) return bad('detail must be a string');
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  return {
    ok: true,
    value: {
      model_id, path, reason: reason as AppRefusal,
      ...(detail !== undefined ? { detail } : {}),
      ...(nonce !== undefined ? { nonce } : {}),
    },
  };
}

/** The target type matches `proto::update::DeployTarget`. Require name and byte count
 * so the operator receives a complete list of replacements to approve. */
export interface DeployTarget { name: string; bytes: number }

function parseDeployTarget(v: unknown): DeployTarget | null {
  if (!isObj(v)) return null;
  if (!isStr(v.name) || !isNum(v.bytes)) return null;
  return { name: v.name, bytes: v.bytes };
}

/** The phone’s predicate matches `proto::update::is_lowercase_sha256_hex`.
 * The bundle hash identifies both what the card offers for approval and
 * what `deploy_inner_string` signs. Reject an invalid hash before display. */
function isLowercaseSha256Hex(s: string): boolean {
  return s.length === 64 && /^[0-9a-f]+$/.test(s);
}

/** The parser matches `proto::update::DeployCard`. Require the original card fields
 * except its optional claims: none predates the card type. Zero is valid for
 * `serial`, timestamps and target byte counts. Defaults could falsely
 * describe staging at the epoch, expiry or an empty replacement. Optional
 * watchdog fields support older updaters.
 *
 * Preserve `claimed_commit` and `claimed_summary` verbatim without comparing
 * them to each other or to provenance. They are the staging process’s
 * unverified claims. Quarantine measures `bundle_sha256`, `serial` and
 * `targets`, so their shapes are checked here. */
export function parseDeployCard(body: unknown): Parsed<{
  request_id: string; bundle_sha256: string; short_hash: string; serial: number;
  targets: DeployTarget[]; staged_at: number; expires_at: number; provenance: string;
  claimed_commit?: string; claimed_summary?: string;
  watchdog?: boolean; previous_rollback_failed?: boolean;
}> {
  if (!isObj(body)) return bad('a deploy_card body must be an object');
  const {
    request_id, bundle_sha256, short_hash, serial, targets, staged_at, expires_at,
    provenance, claimed_commit, claimed_summary, watchdog, previous_rollback_failed,
  } = body;
  if (!isStr(request_id) || request_id === '') {
    return bad('a card that correlates with nothing a tap or a commit can match against it');
  }
  if (!isStr(bundle_sha256) || bundle_sha256 === '') {
    return bad('a card with no hash authorizes nothing nameable');
  }
  if (!isLowercaseSha256Hex(bundle_sha256)) {
    return bad('bundle_sha256 is not the shape a SHA-256 digest\'s hex encoding is');
  }
  if (!isStr(short_hash)) return bad('short_hash must be a string');
  if (!isNum(serial)) return bad('a card must say which staging attempt this is');
  if (!isNum(staged_at)) return bad('a card must say when it was staged');
  if (!isNum(expires_at)) return bad('a card must say when it stops being answerable');
  if (!isStr(provenance)) return bad('provenance must be a string');
  if (!Array.isArray(targets)) return bad('targets must be an array');
  const parsedTargets: DeployTarget[] = [];
  for (const raw of targets) {
    const t = parseDeployTarget(raw);
    if (!t) return bad('a target is missing its name or its byte count');
    parsedTargets.push(t);
  }
  if (claimed_commit !== undefined && !isStr(claimed_commit)) return bad('claimed_commit must be a string');
  if (claimed_summary !== undefined && !isStr(claimed_summary)) return bad('claimed_summary must be a string');
  if (watchdog !== undefined && typeof watchdog !== 'boolean') return bad('watchdog must be a boolean');
  if (previous_rollback_failed !== undefined && typeof previous_rollback_failed !== 'boolean') {
    return bad('previous_rollback_failed must be a boolean');
  }
  return {
    ok: true,
    value: {
      request_id, bundle_sha256, short_hash, serial,
      targets: parsedTargets, staged_at, expires_at, provenance,
      ...(claimed_commit !== undefined ? { claimed_commit } : {}),
      ...(claimed_summary !== undefined ? { claimed_summary } : {}),
      ...(watchdog !== undefined ? { watchdog } : {}),
      ...(previous_rollback_failed !== undefined ? { previous_rollback_failed } : {}),
    },
  };
}

/** The parser matches `proto::update::DeployResult`. Require request id and serial
 * for correlation. Default an absent `message` to empty text, matching Rust’s
 * `#[serde(default)]`.
 *
 * Keep outcome words open even though Rust’s `DeployOutcome` enum is closed:
 * a newer server’s unknown outcome must not discard its request id, serial
 * and message, especially when the message explains a failed deploy. Views
 * choose how to display unknown outcomes. */
export function parseDeployResult(body: unknown): Parsed<{
  request_id: string; serial: number; outcome: string; message: string;
  candidate_build?: string; reason?: string; outstanding_rollback_failure?: boolean;
}> {
  if (!isObj(body)) return bad('a deploy_result body must be an object');
  const { request_id, serial, outcome, message, candidate_build, reason, outstanding_rollback_failure } = body;
  if (!isStr(request_id) || request_id === '') {
    return bad('a result that correlates with nothing the phone asked about');
  }
  if (!isNum(serial)) return bad('a result must say which staging attempt this answers');
  if (!isStr(outcome)) return bad('a result must say what became of the install');
  if (message !== undefined && !isStr(message)) return bad('message must be a string');
  if (candidate_build !== undefined && !isStr(candidate_build)) return bad('candidate_build must be a string');
  if (reason !== undefined && !isStr(reason)) return bad('reason must be a string');
  if (outstanding_rollback_failure !== undefined && typeof outstanding_rollback_failure !== 'boolean') {
    return bad('outstanding_rollback_failure must be a boolean');
  }
  return {
    ok: true,
    value: {
      request_id, serial, outcome,
      message: isStr(message) ? message : '',
      ...(candidate_build !== undefined ? { candidate_build } : {}),
      ...(reason !== undefined ? { reason } : {}),
      ...(outstanding_rollback_failure !== undefined ? { outstanding_rollback_failure } : {}),
    },
  };
}

/** The enrolment fingerprint body sent by `fingerprint_frame` in
 * `crates/tunneld/src/cardlink.rs` omits the card-socket variant’s device id:
 * the direct frame already targets one device connection.
 *
 * Require a non-empty nonce to match the enrolment and a non-empty fingerprint
 * to identify the key the operator will trust at the desk. */
export function parseDeployFingerprint(body: unknown): Parsed<{ fingerprint: string; nonce: string }> {
  if (!isObj(body)) return bad('a deploy_fingerprint body must be an object');
  const { fingerprint, nonce } = body;
  if (!isStr(fingerprint) || fingerprint === '') return bad('a fingerprint that names no identity at all');
  if (!isStr(nonce) || nonce === '') return bad('a fingerprint that answers no enroll a phone can match it against');
  return { ok: true, value: { fingerprint, nonce } };
}

/** The parser matches `proto::update::RootCard`. Require the entire string argv list
 * because it is the command the operator approves. An absent list must not
 * become an empty command. An absent `model_id` uses the generic card title. */
export function parseRootCard(body: unknown): Parsed<{
  request_id: string; model_id?: string; argv: string[]; cwd: string; requested_at: number; expires_at: number;
}> {
  if (!isObj(body)) return bad('a root_card body must be an object');
  const { request_id, model_id, argv, cwd, requested_at, expires_at } = body;
  if (!isStr(request_id) || request_id === '') return bad('a root card must name its request');
  if (model_id !== undefined && !isStr(model_id)) return bad('model_id must be a string');
  if (!Array.isArray(argv) || !argv.every(isStr)) return bad('a root card must carry its command as a list of strings');
  if (!isStr(cwd)) return bad('a root card must say which folder the command runs in');
  if (!isNonnegativeSafe(requested_at)) return bad('requested_at must be a timestamp');
  if (!isNonnegativeSafe(expires_at)) return bad('expires_at must be a timestamp');
  return {
    ok: true,
    value: {
      request_id, argv: [...argv], cwd, requested_at, expires_at,
      ...(isStr(model_id) ? { model_id } : {}),
    },
  };
}

/** Root outcomes are restricted to `proto::update::RootOutcome`: each has
 * a specific card sentence. The `running` outcome reports a command start,
 * and a terminal outcome follows. */
export const ROOT_OUTCOMES = ['running', 'ran', 'declined', 'expired', 'withdrawn', 'refused'] as const;
export type RootOutcome = typeof ROOT_OUTCOMES[number];

export function parseRootResult(body: unknown): Parsed<{
  request_id: string; outcome: RootOutcome; exit_code?: number; message: string;
}> {
  if (!isObj(body)) return bad('a root_result body must be an object');
  const { request_id, outcome, exit_code, message } = body;
  if (!isStr(request_id) || request_id === '') return bad('a root result must name its request');
  if (!(ROOT_OUTCOMES as readonly unknown[]).includes(outcome)) return bad('a root result outcome this app does not know');
  if (exit_code !== undefined && !(typeof exit_code === 'number' && Number.isSafeInteger(exit_code))) {
    return bad('exit_code must be a whole number');
  }
  if (message !== undefined && !isStr(message)) return bad('message must be a string');
  return {
    ok: true,
    value: {
      request_id, outcome: outcome as RootOutcome, message: isStr(message) ? message : '',
      ...(typeof exit_code === 'number' ? { exit_code } : {}),
    },
  };
}

const isInt = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v);

/** The reader treats absent and null windows as unreported, matching the writer’s
 * `Option`. Reject the complete body for any other invalid window. */
function readWindow(v: unknown, what: string): Parsed<UsageWindow | undefined> {
  if (v === undefined || v === null) return { ok: true, value: undefined };
  if (!isObj(v)) return bad(`${what} must be an object`);
  if (!isInt(v.pct) || v.pct < 0) return bad(`${what}.pct must be a whole, non-negative percentage`);
  if (!isInt(v.resets_at_ms)) return bad(`${what}.resets_at_ms must be a time in milliseconds`);
  return { ok: true, value: { pct: v.pct, resets_at_ms: v.resets_at_ms } };
}

function readHarnessLimits(v: unknown, what: string): Parsed<HarnessLimits> {
  if (!isObj(v)) return bad(`${what} must be an object`);
  const weekly = readWindow(v.weekly, `${what}.weekly`);
  if (!weekly.ok) return weekly;
  const fiveHour = readWindow(v.five_hour, `${what}.five_hour`);
  if (!fiveHour.ok) return fiveHour;
  if (v.error !== undefined && v.error !== null && !isStr(v.error)) return bad(`${what}.error must be a string`);
  if (!isInt(v.checked_at_ms)) return bad(`${what}.checked_at_ms must be a time in milliseconds`);
  return {
    ok: true,
    value: {
      ...(weekly.value ? { weekly: weekly.value } : {}),
      ...(fiveHour.value ? { five_hour: fiveHour.value } : {}),
      ...(isStr(v.error) ? { error: v.error } : {}),
      checked_at_ms: v.checked_at_ms,
    },
  };
}

/** The parser requires both harnesses and valid numeric fields, as the writer does.
 * A percentage used for planning cannot default to a smaller one, and an
 * absent harness does not mean it reported no usage. Invalid bodies leave
 * the screen’s deadline to report that no answer arrived. */
export function parseUsageLimits(body: unknown): Parsed<UsageLimits> {
  if (!isObj(body)) return bad('a usage_limits body must be an object');
  const claude = readHarnessLimits(body['claude-code'], 'claude-code');
  if (!claude.ok) return claude;
  const codex = readHarnessLimits(body.codex, 'codex');
  if (!codex.ok) return codex;
  return { ok: true, value: { claude: claude.value, codex: codex.value } };
}

/** Index parsers for conformance checks without routing frames through
 * this table. Callers select their parser and failure policy: dropping an
 * invalid listing is appropriate, but dropping a heartbeat loses liveness
 * evidence.
 *
 * Trace records are parsed by `trace-rows.ts`, which displays unknown records
 * as raw text instead of rejecting them. Split-record fragments
 * (`{"chunk": …}`) are rejoined before body parsing. A parser given a fragment
 * would reject it, so a large record would display after the session is
 * reopened but never live. */
const PARSERS: Record<string, (body: unknown) => Parsed<unknown>> = {
  heartbeat: parseHeartbeat,
  models: parseActivity,
  listing: parseListing,
  stop_ack: parseAck,
  launch_ack: parseAck,
  resume_ack: parseAck,
  forget_ack: parseAck,
  cancel_native_ack: parseCancelNativeAck,
  forget_many_ack: parseForgetManyAck,
  // Validate in `model/chat.ts`, where outstanding sends are recorded,
  // rather than in a connection `note*Ack` method.
  chat_ack: parseAck,
  compact_ack: parseCompactAck,
  harness_model_ack: parseHarnessModelAck,
  approval_ack: parseApprovalAck,
  notify_state: parseNotifyState,
  resident_exited: parseResidentExited,
  refused: parseRefused,
  file_listing: parseFileListing,
  file_window: parseFileWindow,
  found_transcript: parseFoundTranscript,
  preview_ready: parsePreviewReady,
  preview_refused: parsePreviewRefused,
  app_ready: parseAppReady,
  app_refused: parseAppRefused,
  deploy_card: parseDeployCard,
  deploy_result: parseDeployResult,
  deploy_fingerprint: parseDeployFingerprint,
  root_card: parseRootCard,
  root_result: parseRootResult,
  // Device state is the sole consumer of these bodies, so validators stay
  // in `model/devices.ts`. Register them here so conformance vectors can
  // reach them through the complete wire-kind index.
  device_list: parseDeviceList,
  revoke_ack: parseRevokeAck,
  rename_refused: parseRenameRefused,
  request_refused: parseRequestRefused,
  usage_limits: parseUsageLimits,
  launch_models_answer: parseLaunchModelsAnswer,
  file_write: parseFileWrite,
  resolve_paths_answer: parseResolvePathsAnswer,
  finished_children_answer: parseFinishedChildrenAnswer,
  dictation_ready: parseDictationReady,
  dictation_partial: parseDictationPartial,
  dictation_final: parseDictationFinal,
  dictation_failed: parseDictationFailed,
};

/** The parser restricts rename reasons to the two words that select phone
 * sentences. */
export function parseRenameRefused(body: unknown): Parsed<{ reason: 'blank' | 'too_long' }> {
  if (!isObj(body)) return bad('a rename_refused body must be an object');
  if (body.reason !== 'blank' && body.reason !== 'too_long') {
    return bad('rename_refused reason must be blank or too_long');
  }
  return { ok: true, value: { reason: body.reason } };
}

/** The parser matches `proto::payload::RequestRefused`: no command-specific answer
 * is available. Require the nonce for matching. Read the command without
 * acting on it. The body carries no refusal reason. */
export function parseRequestRefused(body: unknown): Parsed<{ command: string; nonce: string }> {
  if (!isObj(body)) return bad('a request_refused body must be an object');
  if (!isStr(body.command)) return bad('a request_refused must name the command it refuses');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a request_refused needs a nonce to be matched against');
  return { ok: true, value: { command: body.command, nonce: body.nonce } };
}

export function parserFor(kind: string): ((body: unknown) => Parsed<unknown>) | undefined {
  return PARSERS[kind];
}
