import type { Harness } from './views/types.js';
import type {
  ActivityCapabilities, ActivityRow, DiskWarning, FoundTranscript, NativeCapabilities,
} from './model/types.js';
// The two device bodies live with their only reader; `devices.ts` imports
// nothing but types, so naming them here closes no cycle.
import { parseDeviceList, parseRevokeAck } from './model/devices.js';
import { APP_REFUSALS } from './model/refusals.js';
import type { AppRefusal } from './model/refusals.js';
import type {
  HarnessLimits, LaunchModelEntry, LaunchModelsAnswer, UsageLimits, UsageWindow,
} from './wire.js';

/**
 * Runtime checks for the bodies this app reads off the wire.
 *
 * Every handler used to cast and hope. The casts were not obviously wrong —
 * `?? ''` and `?? []` handle a *missing* field — but nothing handled a field
 * of the wrong type, and `entries` arriving as a string passed straight
 * through the default into code that expected an array. The activity map's
 * read had no default at all, and that map is the session list.
 *
 * A frame is still authenticated by the Noise session and by enrolment; this
 * is not a security boundary and does not stand in for the one in
 * `tunneld/src/session.rs`. It is about what the app does when the server
 * speaks a shape it does not know — a version skew across a deploy — where
 * the honest answer is to ignore the frame rather than render half of it.
 *
 * A field this app has never sent as anything but a fixed type is still
 * allowed to be *absent* — an older server simply predates it — so every
 * check below only rejects a field that is present with the wrong type. A
 * missing one keeps the old, forgiving default.
 *
 * An *unknown* field is tolerated everywhere here, and that is not laxness
 * left over from the casts: leniency about fields nobody asked for is what
 * lets the protocol grow additively without a version bump, and a bump is
 * every installed copy of this app dead until it is force-closed once.
 * Strictness belongs where a field grants or withholds authority, which is
 * the signed payloads this app *sends* — nothing it reads is on that side.
 */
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

/** The shape shared by every `*_ack` this app reads: `stop_ack`,
 *  `launch_ack`, `resume_ack`, `forget_ack`, and `chat_ack` (validated from
 *  `app.ts`, since that ack is applied there rather than in a `note*Ack`
 *  method of its own). `nonce` is the correlation an ack without one matches
 *  nothing against, so it is the one field this refuses to default. */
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

/** A cooperative native-cancellation result. Unlike the legacy command ack,
 *  this correlation is generation-fenced: without the exact generation the
 *  phone cannot know which activation the outcome belongs to. The result is
 *  open so a newer server can add outcomes without stranding the nonce. */
export function parseCancelNativeAck(body: unknown): Parsed<{
  nonce: string; model_id: string; native_generation: number; result: string;
}> {
  if (!isObj(body)) return bad('a cancel_native_ack body must be an object');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a cancellation ack needs a nonce');
  if (!isStr(body.model_id)) return bad('a cancellation ack needs a model_id');
  // Rust serializes u64 generations as JSON integers. Requiring a safe integer
  // avoids pretending a rounded JS number is the generation that was fenced.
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

/** The ordered per-resident outcomes for one signed bulk removal. Entries
 *  are kept in wire order and result words remain open; dropping an unknown
 *  result would turn a partial response into a false report of no outcome. */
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

/** A `compact_ack`. Its own parser rather than `parseAck` because it carries a
 *  `detail`: the harness's own sentence about why a compaction did not happen,
 *  which is worth more on the screen than any word this app would substitute
 *  for it.
 *
 *  `result` is required here, unlike on the generic ack. Every one of the five
 *  outcomes means something different to the operator, and an ack that arrived
 *  without one would leave the sheet unable to say anything at all. */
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

/** A `harness_model_ack`, the answer to a model switch.
 *
 *  The compact ack's shape and the compact ack's reasons: `result` is required
 *  because each of the five words means something different to the operator
 *  and an ack without one leaves the sheet unable to say anything at all, and
 *  `detail` carries a sentence written by whoever knew the reason — the
 *  harness's own prose on a failure, the control plane's on a refusal.
 *
 *  Its own function rather than a shared one parameterised by a noun: the
 *  reasons here are read by a person debugging a version skew, and "a compact
 *  ack needs a nonce" naming the wrong ack is the kind of small lie that
 *  costs an hour. */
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

/** A `launch_models_answer`: the models one harness row offers at launch.
 *  Mirrors `proto::payload::LaunchModelsAnswer`. Every entry needs an `id`
 *  and a `label`; a `place` is `local` or `cloud` when present, because the
 *  wheel draws each as its own tag and a word with no tag is not a place this
 *  app can say anything true about. `unreachable` is required so that "offers
 *  nothing" and "did not answer" cannot be read one for the other. */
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

/** A `resolve_paths_answer`: which of the candidates this device asked about
 *  are files. Mirrors `proto::payload::ResolvePathsAnswer`. Either `busy`,
 *  which says nothing about any candidate, or one result per candidate in the
 *  order asked, each a path relative to the resident's file root or `null`. */
export type ResolvePathsAnswer =
  | { nonce: string; busy: true }
  | { nonce: string; results: ({ path: string } | null)[] };

/** Whether a resolved path is one a `read` can be asked for: relative to the
 *  root and never climbing out of it. Two dots inside a name are a name. */
const isRootRelative = (path: string): boolean =>
  path !== '' && !path.startsWith('/') && !path.split('/').includes('..');

/** Reads a `resolve_paths_answer`. `busy` and `results` are kept apart: busy
 *  read as an empty list would say that no candidate is a file, which nobody
 *  looked at the disk to decide. One unreadable result refuses the answer
 *  whole, because results are matched to candidates by position and dropping
 *  one would move every result after it onto the wrong candidate. */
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

/** Reads the two direct `finished_children_answer` forms. Rows use the same
 * strict activity-row parser as the map; a slim row therefore cannot shed a
 * reader field and acquire a guessed value through a second parser. */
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

/** An `approval_ack`, which is the one ack that answers something other than
 *  "the thing you asked for" — a phone can hold several cards for one session
 *  at once, so the ack names the request as well as the nonce.
 *
 *  `request_id` is required rather than defaulted, for the same reason `nonce`
 *  is: it is a correlation, and an ack missing one matches nothing. It cannot
 *  ride on `parseAck` — that parser drops every field it does not name, which
 *  would leave this ack unable to say which card it answers. */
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
  entries: Entry[]; error?: string;
}> {
  if (!isObj(body)) return bad('a listing body must be an object');
  const { path, parent, root, here_sessions, entries, error, nonce } = body;
  if (path !== undefined && !isStr(path)) return bad('path must be a string');
  // The browse this listing answers. Additive, so a server that predates it
  // simply does not send one; present and not a string is a shape nothing can
  // be correlated against and is refused rather than guessed at.
  //
  // Checked here and deliberately not carried out: the correlation happens in
  // `Conn.noteListing` *before* this parse runs, because a listing that fails
  // to parse still has to be attributed to the browse that asked for it. A
  // second copy of the field on the way out is how somebody comes to correlate
  // on the later one and put that ordering back.
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  if (parent !== undefined && parent !== null && !isStr(parent)) return bad('parent must be a string or null');
  if (root !== undefined && !isStr(root)) return bad('root must be a string');
  if (here_sessions !== undefined && !isNum(here_sessions)) return bad('here_sessions must be a number');
  if (error !== undefined && !isStr(error)) return bad('error must be a string');
  // `?? []` used to let a string sail through untouched, since the default
  // only fires on `undefined` — so the array check has to run before
  // anything downstream treats this as a list.
  if (entries !== undefined && !Array.isArray(entries)) return bad('entries must be an array');
  const parsedEntries: Entry[] = [];
  for (const raw of (entries as unknown[] | undefined) ?? []) {
    const e = parseEntry(raw);
    // The one that renders "undefined sessions running" on the row: a
    // partial entry is not carried through with a gap in it, the whole
    // listing is refused instead.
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
    },
  };
}

/** Which harness a row is, decided here so no view has to.
 *
 *  The server omits this field for its default, so the overwhelmingly common
 *  row — a Claude one — arrives with no `harness` key at all: absent is the
 *  answer "Claude", not missing data, and the app carries no third state for
 *  a resident that failed to say.
 *
 *  A word this build does not know is read as the default rather than
 *  refusing the row, and that asymmetry with the launch payload is
 *  deliberate. A signed launch names a process that gets write authority over
 *  a directory, so an unknown word there must be refused. This is a row on
 *  the activity map — the screen the kill switch is on — where refusing costs
 *  the operator the ability to see or stop a resident that is running. A
 *  badge naming the wrong harness is wrong on one line; a resident missing
 *  from the map is wrong in the way this codebase fears most. The wrong word
 *  can only appear across a version skew, where the server knows a harness
 *  this build of the app does not. */
function parseHarness(v: unknown): Harness {
  return v === 'codex' ? 'codex' : 'claude-code';
}

/** Who serves a row's model. Only a word this build knows survives; any other
 *  becomes absence, because a row naming a provider this build has never heard
 *  of is still a resident the operator must be able to see and stop. */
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
  // `can_spawn` is accepted only for compatibility with the launch-era wire
  // row. It is not part of the normalized projection and cannot authorize a
  // view to offer a control.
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
  // A present word must be a non-empty string; an unknown non-empty one is
  // read as the default by parseHarness and parseProvider, never refused.
  if (v.harness !== undefined && (!isStr(v.harness) || v.harness === '')) return null;
  if (v.provider !== undefined && (!isStr(v.provider) || v.provider === '')) return null;
  // The four context fields are independently optional, and one of the
  // combinations is meaningful rather than degenerate: `context_used` present
  // with no window is a harness that reported what it used and could not say
  // against what. So each is checked on its own and none implies another.
  if (v.context_pct !== undefined && !isNum(v.context_pct)) return null;
  if (v.context_used !== undefined && !isNum(v.context_used)) return null;
  if (v.context_window !== undefined && !isNum(v.context_window)) return null;
  if (v.context_threshold_pct !== undefined && !isNum(v.context_threshold_pct)) return null;
  // The two model fields are independently optional and neither implies the
  // other: a resident can say what it is running and offer no list (an older
  // shim on one side of a deploy), and the sheet has a sentence for each
  // absence. A `harness_models` that is present but not a list of strings is
  // refused rather than passed through — the sheet turns each entry into a
  // button that signs a switch, so a number in there would be drawn as a model
  // the operator could pick.
  if (v.harness_model !== undefined && !isStr(v.harness_model)) return null;
  if (v.harness_models !== undefined
    && !(Array.isArray(v.harness_models) && v.harness_models.every(isStr))) return null;
  // Whether a stop is in flight, and what is holding one up. Independently
  // optional: a server can say a kill is running with nothing to add about
  // why, which is what almost every kill looks like. Refused when present and
  // of the wrong type rather than coerced, the same as every field above — the
  // pill is a claim about a resident the kill switch is aimed at, and a
  // truthy string would draw `Stopping…` over whatever the server actually
  // said.
  if (v.stopping !== undefined && typeof v.stopping !== 'boolean') return null;
  if (v.stopping_note !== undefined && !isStr(v.stopping_note)) return null;
  // Workspace and execution metadata is additive on the wire. Each optional
  // value may be absent for an older server, but an explicitly malformed
  // value cannot be allowed to become a guessed grouping or capability.
  for (const field of [
    'workspace_id', 'workspace_label', 'parent_id', 'origin', 'execution_kind',
    'execution_owner_id', 'authority_owner_id', 'execution_scope', 'native_state',
  ] as const) {
    if (v[field] !== undefined && !isStr(v[field])) return null;
  }
  // These are closed enum words on the Rust side. The PWA keeps an unknown
  // non-empty word for safe newer-server fallback, but the empty string is
  // not a member of any current enum and is rejected by the conformance set.
  for (const field of ['origin', 'execution_kind', 'execution_scope', 'native_state'] as const) {
    if (v[field] === '') return null;
  }
  if (v.native_generation !== undefined
    && (typeof v.native_generation !== 'number'
      || !Number.isSafeInteger(v.native_generation) || v.native_generation < 0)) return null;
  const capabilities = parseCapabilities(v.capabilities);
  // Mirrors proto::payload::valid_native_task_label; paths/prose are not labels.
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
    // `dir` remains display metadata. In particular, no fallback workspace
    // key is ever derived from it: old rows each get their own workspace.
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
    ...(v.stopping !== undefined ? { stopping: v.stopping as boolean } : {}),
    ...(v.stopping_note !== undefined ? { stopping_note: v.stopping_note as string } : {}),
  };
}

/** The activity map: the session list itself. Unlike every other body here,
 *  the old read had no default at all — `.models` off whatever arrived — so
 *  a missing or malformed `models` used to throw or hand the view
 *  `undefined` where it expected an array, taking the main screen with it. */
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

/** A device's own notification opt-ins, echoed back whole on every change. A
 *  missing `models` is an older server or a device with nothing turned on —
 *  both mean "nothing", the same leniency `?? []` gave before. A `models`
 *  that is present but not a list of ids is refused rather than passed
 *  through, since that is the one shape `?? []` could not catch. */
export function parseNotifyState(body: unknown): Parsed<{ models: string[] }> {
  if (!isObj(body)) return bad('a notify_state body must be an object');
  if (body.models === undefined) return { ok: true, value: { models: [] } };
  if (!Array.isArray(body.models) || !body.models.every(isStr)) {
    return bad('models must be a list of session ids');
  }
  return { ok: true, value: { models: body.models } };
}

/** The control plane's liveness ping — and the one parser here that cannot
 *  fail, deliberately.
 *
 *  Nothing reads a heartbeat's body. What the app does with one is note that
 *  it arrived: the "kill switch may be down" warning is raised by their
 *  *absence* and cleared by their arrival, and neither depends on a field.
 *  So there is no wrong type here that costs anything, and refusing a beat
 *  over one would take the warning down while the link was healthy — the
 *  operator sees a kill switch reported working, from a client that has
 *  stopped listening for the evidence. Nothing on screen changes, which is
 *  the failure shape this codebase fears most.
 *
 *  The beat time is offered because it is cheap, and omitted rather than
 *  defaulted when it is not readable: this app's own clock is the better
 *  answer to "how long since a beat", and a fabricated `t` would be worse
 *  than none. */
export function parseHeartbeat(body: unknown): Parsed<{ t?: number }> {
  const t = isObj(body) ? body.t : undefined;
  return { ok: true, value: isNum(t) ? { t } : {} };
}

/** A resident's end, as the control plane witnessed it. `code` is the harness
 *  process's exit status, and `null` where the connection closed without one
 *  being read — a distinct fact from a clean zero, so it is carried rather
 *  than flattened.
 *
 *  Both fields are optional here for the usual reason, and `model_id` for one
 *  more: the frame's own envelope names the session, so the copy in the body
 *  is a convenience and not the correlation. Present and not a string is
 *  still refused — a session id of some other type names nothing.
 *
 *  No reader in this app today. It is declared here because the alternative
 *  is where every other body in this file started: a cast at whichever
 *  handler is written first. */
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

/** A command the server turned away that had no session to be recorded
 *  against, carried on `control` because there is no trace for it to ride.
 *
 *  Two machine words and nothing else. Both are required rather than
 *  defaulted — the same reason an ack's `nonce` is: a refusal that cannot say
 *  which command, or why, is a line on the operator's list naming nothing,
 *  and a refusal nobody can read is the exact state the record exists to end.
 *  It is reported rather than dropped, which is the caller's part.
 *
 *  Whether each word is one this app has a sentence for is decided where the
 *  sentences live (`model/refusals.ts`); that is a question about vocabulary,
 *  not about shape. Surplus fields are tolerated: the link message behind this
 *  record carries the device that sent the refused command and the record
 *  deliberately drops it, so this body is one that may grow. */
export function parseRefused(
  body: unknown,
): Parsed<{ command: string; because: string; nonce?: string }> {
  if (!isObj(body)) return bad('the body is not an object');
  if (!isStr(body.command)) return bad('it does not say which command');
  if (!isStr(body.because)) return bad('it does not say why');
  // The refused command's nonce, where the server read one from a payload
  // that parsed. Optional, since older records and most refusals carry none.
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

/** One name in a directory inside a resident's own working directory.
 *
 *  All four fields are required, for the reason `Entry`'s three are: an entry
 *  read with a gap in it renders a row claiming a file is an undefined number
 *  of bytes, and the listing is refused whole rather than delivered with one
 *  bad row in it.
 *
 *  `kind` — `dir` or `file` today — is an open string and not a closed set, for
 *  the reason a session's `state` is one. A word this build does not have is a
 *  newer server, and a name the operator cannot see at all is a worse answer
 *  than a row whose icon is wrong. So it is required to be *present* and any
 *  string will do, the empty one included. */
export interface FileEntry { name: string; kind: string; size: number; modified: number }

function parseFileEntry(v: unknown): FileEntry | null {
  if (!isObj(v)) return null;
  if (!isStr(v.name) || !isStr(v.kind) || !isNum(v.size) || !isNum(v.modified)) return null;
  return { name: v.name, kind: v.kind, size: v.size, modified: v.modified };
}

/** One directory inside a resident's working directory — and, on the same
 *  kind, what a read that failed looks like.
 *
 *  Not `parseListing`, which answers the launch picker: that one counts
 *  residents per directory and carries directories only, because it exists to
 *  choose a place to start work in. This one carries every name and no counts.
 *
 *  `path` is **relative to the session root**, and `''` is the root itself, so
 *  the empty string is a legitimate value here rather than a missing one.
 *
 *  The failure arm carries `error` and no entries, which is why an empty
 *  `entries` is not treated as a shape to refuse. */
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
  // How many names were left out of a capped listing, and omitted rather than
  // sent as zero — so it is carried through absent rather than defaulted, or
  // every ordinary listing would claim it was cut short by nothing.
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

/** A window of one file's text, and enough about the whole file for the rail
 *  to place it.
 *
 *  **`total`, `offset` and `length` are required, and that is the one place
 *  this module's own leniency rule is deliberately not applied.** Everywhere
 *  else a missing field is an older server and the old forgiving default is
 *  kept. Here zero is a legitimate value — an offset of zero is the top of the
 *  file — so an absent `offset` read through a default is indistinguishable
 *  from a window that really does start at the beginning, and the reader draws
 *  the middle of a file as its opening lines and puts the rail at the top,
 *  silently. `length` is what the reader adds to the offset to ask for the next
 *  window, so a defaulted zero is not a short window but a rail that cannot
 *  advance; `total` is what the rail sizes itself against.
 *
 *  Nothing predates any of the three: they are fields of a type that did not
 *  exist before the file explorer, so there is no older server for the leniency
 *  to be protecting.
 *
 *  `first_line` is absent above the server's line-count ceiling, where the
 *  reader shows a percentage instead — absent rather than zero, because a
 *  1-based number has no value meaning "unknown". `refused` (`not_text`,
 *  `unreadable`, `too_large`) is set *instead of* `text`, and is an open string
 *  for the reason a refusal's `because` is one: which words have a sentence is
 *  decided where the sentences live. */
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

/** One page of a found Claude Code conversation (`proto::payload::
 *  FoundTranscript`). `from`, `end` and `size` are required for a file
 *  window's `offset` reason: zero is a real position, so a defaulted one is a
 *  page drawn in the wrong place. `model_id` is required because it is what
 *  the answer is matched to the open screen by. The records themselves are not
 *  checked here: the trace renderer reads each one and falls an unknown shape
 *  to a visible raw line. */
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

/** A minted preview capability: the app sends this view to `preview/<token>`
 *  and the server redeems it as many times as asked for while it lives — a reload is a second
 *  GET, and a PDF viewer pages a document by byte range, so one document is
 *  many requests, not one.
 *
 *  `token` is the one field in this module that is a capability rather than a
 *  description, so it is refused empty as well as absent — for the reason an
 *  ack's `nonce` is: an empty one redeems nothing, and a body naming none
 *  leaves the app building a URL with a hole in it.
 *
 *  `kind` is required too and is a closed set of one, `pdf`: a preview is
 *  handed to the engine's own PDF viewer and nothing else is served, so a body
 *  naming any other kind — the page kind an earlier server sent included — is
 *  refused, as the server's own check refuses it. A surplus `scripts` from such
 *  a server is an unknown field and is ignored like any other. */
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

/** An app is open and the phone may frame `origin`. Mirrors
 *  `proto::payload::AppReady`. `origin` is refused empty, as a preview's token
 *  is: the frame's `src` is built from it. `started` is required, being what
 *  decides whether the frame loads afresh. */
export interface AppReady {
  model_id: string; path: string; name: string; origin: string; started: boolean; nonce?: string;
}

export function parseAppReady(body: unknown): Parsed<AppReady> {
  if (!isObj(body)) return bad('an app_ready body must be an object');
  const { model_id, path, name, origin, started, nonce } = body;
  if (!isStr(model_id)) return bad('an open app must name its session');
  if (!isStr(path)) return bad('an open app must name its folder');
  if (!isStr(name)) return bad('an open app must have a name');
  if (!isStr(origin) || origin === '') return bad('an app with no origin cannot be framed');
  if (typeof started !== 'boolean') return bad('started must be a boolean');
  if (nonce !== undefined && !isStr(nonce)) return bad('nonce must be a string');
  return {
    ok: true,
    value: { model_id, path, name, origin, started, ...(nonce !== undefined ? { nonce } : {}) },
  };
}

/** An app did not open. Mirrors `proto::payload::AppRefused`. `reason` must be
 *  a word this build knows: the sentence drawn is chosen by it. */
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

/** One thing a staged build will replace, and how large the replacement is.
 *  Mirrors `proto::update::DeployTarget`. Both fields required: a target list
 *  is shown to the operator as the whole account of what a tap authorizes
 *  touching, and a row missing its own size is not a smaller claim, it is a
 *  gap in that account — the same reasoning `Entry` and `FileEntry` above are
 *  held to. */
export interface DeployTarget { name: string; bytes: number }

function parseDeployTarget(v: unknown): DeployTarget | null {
  if (!isObj(v)) return null;
  if (!isStr(v.name) || !isNum(v.bytes)) return null;
  return { name: v.name, bytes: v.bytes };
}

/** Whether `s` is exactly the shape a SHA-256 digest's hex encoding is: 64
 *  characters, each `0`-`9` or `a`-`f`. Mirrors
 *  `proto::update::is_lowercase_sha256_hex`. Checked on this side too, and not
 *  only on the one that mints the card: `bundle_sha256` is the fact a card's
 *  whole account rests on — it is what the operator's tap is shown as
 *  authorizing, and what a later `deploy_inner_string` reconstruction is
 *  signed against — so a malformed one is refused here rather than rendered
 *  and trusted, the same way `parsePreviewReady` refuses an empty token rather
 *  than build a URL with a hole in it. */
function isLowercaseSha256Hex(s: string): boolean {
  return s.length === 64 && /^[0-9a-f]+$/.test(s);
}

/** A build staged in quarantine, offered to the phone as something to
 *  approve. Mirrors `proto::update::DeployCard`.
 *
 *  Every field but the two claims is required and none is defaulted: this
 *  shape did not exist before this round, so there is no older server for the
 *  usual leniency to protect, on `FileWindow`'s reasoning above. `serial`,
 *  `staged_at`, `expires_at` and a target's `bytes` all have a real zero value,
 *  so an absent one is refused rather than read through a default that would
 *  silently claim a build was staged at the epoch, or already expired, or
 *  weighs nothing.
 *
 *  `claimed_commit` and `claimed_summary` are carried through **exactly as
 *  sent, verbatim, and never checked against anything** — including each
 *  other. They are the staging process's own account of itself, not a fact
 *  this reader can verify, and a parser that tried to make them agree with
 *  `provenance` or with one another would be pretending to a verification it
 *  cannot perform. `bundle_sha256`, `serial` and `targets` are different: the
 *  card names them as what quarantine itself measured, which is why they get
 *  a shape check here and the two claims do not. */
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

/** What became of an install the phone approved. Mirrors
 *  `proto::update::DeployResult`.
 *
 *  `request_id` and `serial` are required for `DeployCard`'s reasons.
 *  `message` is defaulted to `''` on a missing value, mirroring the Rust
 *  struct's own `#[serde(default)]` — open text nothing downstream branches
 *  on, so leniency here costs nothing.
 *
 *  **`outcome` is required but open, on `state`/`kind`'s footing — a
 *  deliberate departure from `DeployOutcome`'s own Rust type, not an
 *  oversight.** `DeployOutcome` is a closed `serde` enum with no
 *  `#[serde(other)]` fallback, so an unrecognised word fails to deserialize
 *  at all on that side — but that closedness is an artifact of how the type
 *  happens to be derived, not a considered "this must be unreadable" rule;
 *  `message` on the same struct is `#[serde(default)]` precisely because
 *  nothing branches on its bytes. The scenario that matters is a *newer*
 *  server sending a fourth outcome to an *older* phone: refusing the whole
 *  body there would throw away `request_id`, `serial` and — above all —
 *  `message`, the one field carrying the server's own human account of what
 *  happened ("the new tunneld failed its own health check"), at exactly the
 *  moment the operator is anxiously checking whether their approved install
 *  broke the server. `FileEntry.kind`'s own doc states the same trade-off:
 *  "a name the operator cannot see at all is a worse answer than a row whose
 *  icon is wrong." A view that switches on `outcome` decides how to render a
 *  word it does not recognise; this parser's job is only to not throw the
 *  rest of the result away over it. */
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

/** The updater's own identity, echoed back to a phone enrolling a
 *  deploy-signing key against it — the frame body `tunneld`'s
 *  `fingerprint_frame` actually sends (`crates/tunneld/src/cardlink.rs`),
 *  which is narrower than the card.sock `Fingerprint` variant it is built
 *  from: no `device_id`, because this rides a `Direct` frame already
 *  addressed to one device's own socket.
 *
 *  Both fields are required and refused empty, on the same footing
 *  `parsePreviewReady`'s `token` is: `nonce` is the enroll's own correlation,
 *  which the phone's direct-answer path matches strictly, and an empty one
 *  matches nothing; `fingerprint` is the one fact the whole card exists to
 *  show the operator before they trust a key to it, and an empty string is not
 *  a smaller fingerprint, it is no identity at all. */
export function parseDeployFingerprint(body: unknown): Parsed<{ fingerprint: string; nonce: string }> {
  if (!isObj(body)) return bad('a deploy_fingerprint body must be an object');
  const { fingerprint, nonce } = body;
  if (!isStr(fingerprint) || fingerprint === '') return bad('a fingerprint that names no identity at all');
  if (!isStr(nonce) || nonce === '') return bad('a fingerprint that answers no enroll a phone can match it against');
  return { ok: true, value: { fingerprint, nonce } };
}

/** A command a resident asked to run as root, as `tunel-updated` offers it
 *  (`proto::update::RootCard`). `argv` is exactly what runs, so every element
 *  must be a string and an absent list is refused rather than read as an
 *  empty one: the card shows the operator what they are approving, and a
 *  command it could not read whole is not a command it may show. `model_id`
 *  is optional; without it the card falls back to a generic title. */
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

/** The words `proto::update::RootOutcome` sends. Closed on the phone too: each
 *  has its own sentence on the card, and a word with none would be a result
 *  the operator cannot read. `running` is not an ending: an approved command
 *  has started, and one of the others follows. */
export const ROOT_OUTCOMES = ['running', 'ran', 'declined', 'expired', 'withdrawn', 'refused'] as const;
export type RootOutcome = typeof ROOT_OUTCOMES[number];

/** What became of a root request (`proto::update::RootResult`). */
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

/** A whole number of the kind the wire's integer fields carry. */
const isInt = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v);

/** One usage window, or `undefined` for one the harness did not report —
 *  absent and `null` both, as the writer's `Option` reads them. Anything else
 *  that is not a window refuses the whole body. */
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

/** The answer to a `usage_limits`: both harnesses, always.
 *
 *  As strict as the writer about every field, because what is drawn from it is
 *  a number the operator plans their week by: a percentage that cannot be read
 *  is not a smaller one, and a body missing a harness is not one where that
 *  harness has nothing to say. A refused body draws nothing, and the screen's
 *  own deadline says that no answer came. */
export function parseUsageLimits(body: unknown): Parsed<UsageLimits> {
  if (!isObj(body)) return bad('a usage_limits body must be an object');
  const claude = readHarnessLimits(body['claude-code'], 'claude-code');
  if (!claude.ok) return claude;
  const codex = readHarnessLimits(body.codex, 'codex');
  if (!codex.ok) return codex;
  return { ok: true, value: { claude: claude.value, codex: codex.value } };
}

/** Every kind the control plane sends a device, against the parser for its
 *  body. Two things are true of this table and neither is obvious.
 *
 *  It is an index, not a gate. Nothing routes frames through it, and a caller
 *  that started doing so would be deciding — for every kind at once — that an
 *  unreadable body means a dropped frame. That answer is right for a listing
 *  and catastrophic for a heartbeat, which is why each caller reaches for the
 *  parser it needs by name. What the table is for is the question "is this
 *  kind still being cast and hoped over", which nothing could answer while
 *  the parsers were only ever named at their call sites.
 *
 *  Two shapes are absent on purpose. A **trace record** (`trace`) is read by
 *  `trace.ts`, which falls a record it does not recognise to a visible raw
 *  line rather than refusing it — a parser here would be a second and
 *  stricter opinion about the same bytes. A **piece of a split record**
 *  (`{"chunk": …}`) is not a body at all: it is a fragment of one, and the
 *  rejoin that puts it back together runs below everything here. A parser
 *  that ever saw a piece would refuse it, since no piece carries the fields
 *  of the record it belongs to, and the symptom is one already paid for — a
 *  large record readable after reopening a session and never live. */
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
  // Validated from `model/chat.ts` rather than a `note*Ack` on the
  // connection, since that ack is applied where the sends it answers are
  // remembered.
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
  app_ready: parseAppReady,
  app_refused: parseAppRefused,
  deploy_card: parseDeployCard,
  deploy_result: parseDeployResult,
  deploy_fingerprint: parseDeployFingerprint,
  root_card: parseRootCard,
  root_result: parseRootResult,
  // Validated in `model/devices.ts` rather than here, because that slice is
  // their only reader: the listing feeds its rows and nothing else, and the
  // ack resolves a revoke this device sent and nothing else. Registered here
  // all the same, so that the kind table is the whole answer to "what does
  // this app validate" — it is what the conformance vectors reach a validator
  // through, and a parser reachable by no kind is one the gate cannot measure.
  device_list: parseDeviceList,
  revoke_ack: parseRevokeAck,
  rename_refused: parseRenameRefused,
  request_refused: parseRequestRefused,
  usage_limits: parseUsageLimits,
  launch_models_answer: parseLaunchModelsAnswer,
  resolve_paths_answer: parseResolvePathsAnswer,
  finished_children_answer: parseFinishedChildrenAnswer,
  dictation_ready: parseDictationReady,
  dictation_partial: parseDictationPartial,
  dictation_final: parseDictationFinal,
  dictation_failed: parseDictationFailed,
};

/** A `rename_refused` body: why the server turned a rename away. Closed to the
 *  two words it sends, because the phone holds a sentence for each. */
export function parseRenameRefused(body: unknown): Parsed<{ reason: 'blank' | 'too_long' }> {
  if (!isObj(body)) return bad('a rename_refused body must be an object');
  if (body.reason !== 'blank' && body.reason !== 'too_long') {
    return bad('rename_refused reason must be blank or too_long');
  }
  return { ok: true, value: { reason: body.reason } };
}

/** A `request_refused` body: the server could not carry out the command whose
 *  nonce this names, and has no answer of that command's own kind to give.
 *  Mirrors `proto::payload::RequestRefused`. `nonce` is refused empty, being
 *  the one thing it is matched by; `command` is read but nothing here acts on
 *  it, and no reason travels. */
export function parseRequestRefused(body: unknown): Parsed<{ command: string; nonce: string }> {
  if (!isObj(body)) return bad('a request_refused body must be an object');
  if (!isStr(body.command)) return bad('a request_refused must name the command it refuses');
  if (!isStr(body.nonce) || body.nonce === '') return bad('a request_refused needs a nonce to be matched against');
  return { ok: true, value: { command: body.command, nonce: body.nonce } };
}

/** The parser for a wire kind, or `undefined` where this module has none. */
export function parserFor(kind: string): ((body: unknown) => Parsed<unknown>) | undefined {
  return PARSERS[kind];
}
