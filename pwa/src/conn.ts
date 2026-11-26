import { XXInitiator, IKInitiator, Session } from './noise.js';
import { encodeClient, encodeHello, decodeServer, PROTO_V, type Frame, type PairPayload, type PairRequestPayload, type DeviceRow, type UsageLimits, type LaunchModelsAnswer } from './wire.js';
import { rejoin as rejoinPure, type Pieces } from './conn-rejoin.js';
import { nextAsk, advance as advancePure, boundedAsk, type Gap } from './conn-gap.js';
import { correlate, PendingRequests } from './conn-correlate.js';
import { type ConnCore } from './conn-core.js';
import { ConnFiles } from './conn-files.js';
import { ConnDeploy } from './conn-deploy.js';
import { ConnLifecycle } from './conn-lifecycle.js';
import { type DeviceKeys, signPop, signedBody, hex } from './identity.js';
import type { PairingBundle } from './wire.js';
import type { PairedState } from './store.js';
import type { RootCommand } from './model/root.js';
import type { TraceCache } from './cache.js';
import {
  parseCompactAck, parseHarnessModelAck,
  type FileEntry,
  parseUsageLimits, parseResolvePathsAnswer, type ResolvePathsAnswer,
  parseFinishedChildrenAnswer, type FinishedChildrenAnswer,
  parseDictationReady, parseDictationPartial, parseDictationFinal, parseDictationFailed,
  parseRenameRefused,
  parseRequestRefused,
  type DictationFailureStage, type DictationFailureReason,
} from './frame-body.js';
import type { ApprovalDecision, Harness, LaunchOn, LaunchRow } from './views/types.js';
import type { AppRefusal } from './model/refusals.js';
import type { RefusalReason } from './trace.js';
import { parseDeviceList, parseRevokeAck } from './model/devices.js';
import { MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES, MAX_RESOLVE_NONCE_BYTES } from './model/path-links.js';
import type { FoundTranscript } from './model/types.js';

/** An absent cursor requests the transcript tail. A before cursor uses
 * a page's `from`, and an after cursor uses its `end`. */
export type FoundCursor = { before: number } | { after: number } | undefined;
/** The request's cursor kind is retained so replies are applied according to
 * what this device requested, not fields asserted by the reply. */
export type FoundCursorKind = 'tail' | 'before' | 'after';

/** The found-transcript deadline allows a file read on a worker slot
 * before reporting a found transcript unanswered. Capacity refusal returns `busy` immediately, so a dropped
 * direct answer must still produce a visible deadline outcome. */
export const foundTranscriptTimeoutMs = 10000;

/** The launch-model deadline exceeds the control plane's Codex probe,
 * Ollama and ollama.com catalogue deadlines. Report dropped or unsent
 * answers as unreachable. A test reads those Rust deadlines and checks
 * this margin. */
export const launchModelsAnswerTimeoutMs = 15000;
/** How long one part of a save waits for its answer. */
export const writeAnswerTimeoutMs = 10_000;

/** The fields of one part of a save, as the editor supplies them. */
export interface WritePart {
  modelId: string; path: string; uploadId: string; part: number; parts: number;
  baseSha256: string; text: string;
}

/** The code-pairing deadline exceeds the server's `PAIRING_TTL` in
 * crates/tunneld/src/add_device.rs so the code cannot change while the
 * operator types it. The server answers or closes when its pairing step
 * ends. This deadline bounds a quiet socket that never closes. */
export const pairCodeWaitMs = 20 * 60_000;

/** The error exposes the server's `pair_request` refusal reason to pairing callers. */
export class PairRefusedError extends Error {
  constructor(readonly reason: string) {
    super(`pairing refused: ${reason}`);
    this.name = 'PairRefusedError';
  }
}

/** The app-open deadline allows app opening to finish before reporting it unanswered. The
 * control plane can wait for an earlier Back operation's open lock, stop
 * the previous app and any stale unit on the port, start the new unit
 * (`START_DEADLINE`), wait for listening (`APP_READY_DEADLINE` plus the
 * last probe's overshoot), probe all non-loopback addresses concurrently
 * (`APP_PROBE_TIMEOUT`), then check entry redirects (`MAX_REDIRECTS` + 1
 * requests). Failed checks stop the app before returning refusal. Each
 * stop can take `APP_STOP_GRACE` + `STOP_MARGIN` plus a `QUERY_DEADLINE`
 * state query. Outlast this bounded work so a valid reply does not race
 * a local timeout. This excludes the control plane's startup sweep and
 * more than one earlier operation queued on the open lock. A test reads
 * the Rust terms and verifies the deadline exceeds their sum. */
export const appOpenTimeoutMs = 150000;

export interface Transport {
  send(data: Uint8Array | string): void;
  onBinary(cb: (b: Uint8Array) => void): void;
  onText(cb: (t: string) => void): void;
  onClose(cb: () => void): void;
  close(): void;
}

export type StopMode = 'interrupt' | 'stop';
/** The result type preserves unknown control-plane outcome strings so the operator can
 * still read a result from a newer server. */
export type StopResult = 'stopped' | 'interrupted' | 'failed' | 'not-found' | string;

export type ConnEvent =
  | { kind: 'status'; state: 'connecting' | 'live' | 'reconnecting' | 'unpaired' }
  // Report pending immediately, then the server's outcome or a local
  // unacknowledged result. The deadline must exceed
  // `COMPACT_OUTCOME_DEADLINE` plus a reconcile interval because the server
  // reports unanswered only when its sweep runs. Expiring first would give
  // one compaction two outcomes in either order.
  | {
      kind: 'compact'; modelId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: string; detail?: string;
    }
  // Use the compaction request's pending/answer/deadline contract. Model
  // switch deadlines must also allow the server deadline plus its sweep.
  // Retain the requested `harnessModel` because the acknowledgement omits
  // it, while the pending arrow must identify the chosen model.
  | {
      kind: 'harness-model'; modelId: string; nonce: string; harnessModel: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: string; detail?: string;
    }
  | { kind: 'frame'; frame: Frame }
  | { kind: 'resolve-paths'; modelId: string; nonce: string; answer: ResolvePathsAnswer }
  | { kind: 'resolve-paths-unanswered'; modelId: string; nonce: string }
  | { kind: 'finished-children-started'; nonce: string; request:
      | { kind: 'list'; parentId: string; topId: string; after?: string }
      | { kind: 'ids'; topId: string; ids: readonly string[] } }
  | { kind: 'finished-children'; answer: FinishedChildrenAnswer }
  | { kind: 'finished-children-unanswered'; nonce: string }
  // The `evicted` flag identifies a gap caused by this device's cache
  // dropping live records, rather than server replay or pagination.
  | { kind: 'gap'; channel: string; from: number; to: number; count: number; evicted?: true }
  // Close the marker after all requested frames arrive or the server
  // has no more. Do not keep offering expansion that cannot fetch anything.
  | { kind: 'gap-closed'; channel: string }
  | { kind: 'history'; channel: string; frames: Frame[] }
  // An unanswered stop must become a visible unacknowledged outcome
  // rather than a perpetual spinner: termination has not been confirmed.
  | {
      kind: 'stop'; modelId: string; nonce: string; mode: StopMode;
      state: 'pending' | 'acknowledged' | 'unacknowledged'; result?: StopResult;
    }
  | { kind: 'heartbeat-lost' }
  | { kind: 'heartbeat-ok' }
  | { kind: 'dictation-ready'; modelId: string; requestId: string; token: string }
  | {
      kind: 'dictation-partial'; modelId: string; requestId: string;
      revision: number; text: string; audioThroughMs: number;
    }
  | { kind: 'dictation-final'; modelId: string; requestId: string; revision: number; text: string }
  | {
      kind: 'dictation-failed'; modelId: string; requestId: string;
      stage: DictationFailureStage; reason: DictationFailureReason;
    }
  // Route malformed listing answers to their folder screen and malformed
  // read answers to Files through `about`. An arrived but unreadable answer
  // is distinct from timeout. Keep general stream, kind and version errors
  // unscoped so they do not falsely attribute failure to a valid folder.
  | { kind: 'error'; message: string; about?: 'listing' | 'files' }
  // A listing refusal carries display text and empty entries. Older
  // servers can omit root and occupancy, so the view falls back to one
  // breadcrumb and no occupancy warning.
  | {
      kind: 'listing'; path: string; parent: string | null; root?: string;
      here_sessions?: number;
      entries: { name: string; sessions: number; modified: number }[]; error?: string;
    }
  // Track launches from send so a missing answer becomes a visible
  // outcome instead of leaving an indefinite pending request.
  | {
      kind: 'launch'; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'started' | 'refused'; modelId?: string; reason?: string;
    }
  // Resume identifies an existing resident before send, unlike launch.
  // Preserve server result strings, including unknown future outcomes,
  // so the operator still receives the result.
  | {
      kind: 'resume'; modelId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'resumed' | 'not-found' | 'already-running' | 'starting' | 'handing-off' | 'in-use'
        | 'no-session' | 'unreachable' | 'failed' | string;
    }
  // Preserve server removal outcomes for the existing resident. In
  // particular, `busy` means no worker was free, not a dropped request
  // or generic failure.
  | {
      kind: 'forget'; modelId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'forgotten' | 'not-found' | 'running' | 'starting' | 'handing-off' | 'in-use'
        | 'maybe-in-use' | 'unreachable' | 'busy' | 'failed' | string;
    }
  // Capture removal ids before send so later selection changes cannot
  // reinterpret an acknowledgement. Preserve server result order.
  | {
      kind: 'forget-many'; modelIds: readonly string[]; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      results?: readonly { model_id: string; result: string }[];
    }
  // Correlate native cancellation with activation id and generation,
  // rather than execution owner. An old activation's answer must not
  // settle a newer activation.
  | {
      kind: 'native-cancel'; modelId: string; nativeGeneration: number; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged'; result?: string;
    }
  // Keep request id as well as nonce because several cards may belong
  // to one session. Preserve result distinctions: `stale` means nothing
  // remains to answer, while `undelivered` and `busy` leave the request
  // pending for retry. A `resolved` result means no longer pending, not
  // that the harness received the decision.
  | {
      kind: 'approval'; modelId: string; requestId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'resolved' | 'stale' | 'undelivered' | 'busy' | 'invalid' | string;
    }
  // File listings belong to one resident's working directory, unlike
  // launch-picker listings that count residents in the browse tree. Use
  // the pending request's `modelId` so an absent or different reply id
  // cannot redirect the answer to another explorer.
  // Render the server's refusal sentence instead of inferring containment
  // on this client.
  | {
      kind: 'file-listing'; modelId: string; path: string; entries: FileEntry[];
      truncated?: number; error?: string;
    }
  // Keep the wire spelling `first_line` through to the reader. Interpret
  // `refused` on screen, where its machine reason becomes display text
  // instead of file content. `path` is the server's: through a symbolic
  // link it names the file the link resolves to. `requestedPath` is the
  // path this device asked for, which is how the screen that asked knows
  // the file. Absent means the same as `path`.
  | {
      kind: 'file-window'; modelId: string; path: string; requestedPath?: string;
      total: number; offset: number; length: number; text: string;
      first_line?: number; refused?: string;
    }
  // Read replies are direct, not retained for replay, and a bounded
  // per-device queue can drop them rather than block. Report that
  // unanswered outcome so a reader window request cannot spin forever.
  | { kind: 'read-unanswered'; modelId: string; path: string }
  // One answer per part of a save, matched by that part's own nonce. The
  // `sha256` is the server's word: the new file on `saved`, the file on
  // disk on `changed`. It passes through unchanged.
  | {
      kind: 'file-write'; modelId: string; path: string; uploadId: string; part: number;
      outcome: 'received' | 'saved' | 'changed' | 'refused'; sha256?: string; reason?: string;
    }
  // A part with no answer in time, or one the server refused as a command.
  | { kind: 'write-unanswered'; modelId: string; path: string; uploadId: string; part: number }
  // Match found pages by nonce and retain the pending request's found
  // id and cursor. These direct replies use sequence zero.
  | { kind: 'found-transcript'; foundId: string; nonce: string; cursor: FoundCursorKind; page: FoundTranscript }
  // Emit once per expired found-transcript request.
  | { kind: 'found-transcript-unanswered'; foundId: string; nonce: string }
  // Match launch-model answers by nonce. Treat an unreadable answer
  // as unreachable rather than leaving a settled request pending.
  | { kind: 'launch-models'; nonce: string; answer: LaunchModelsAnswer }
  // Emit once per expired launch-model request.
  | { kind: 'launch-models-unanswered'; nonce: string }
  // Preserve the server's launch-model refusal reason for display.
  | { kind: 'launch-models-refused'; nonce: string; because: string }
  // Emit when releasing a queued same-file read, not on direct sends
  // or supersession. Release calls the ConnFiles method `emitRead` without a `send-read`
  // effect. The preceding answer clears loading, so this event must
  // restore loading for the newly outstanding window.
  | { kind: 'read-queue-released'; modelId: string; path: string; offset?: number }
  // Use `previewKind` for the server's PDF kind, distinct from the event
  // discriminant `kind`. Deliver the token directly at sequence zero and
  // do not store it: it is a bearer credential with limited validity, so
  // replaying it could open an expired URL.
  | { kind: 'preview-ready'; modelId: string; token: string; previewKind: 'pdf' }
  // Report both a missing preview answer and a matching `request_refused`
  // through this event so the preview cannot wait indefinitely. An unavailable
  // handoff socket, no free worker, a rejected path or a failed descriptor
  // handoff is diagnosed in the server log. None supplies a preview-specific
  // failure cause to the phone, though socket and worker refusals can return
  // a generic refusal that ends the wait early.
  | { kind: 'preview-unanswered'; modelId: string; path: string }
  // The `started` flag determines whether to reload the app frame.
  // The reply's correlated nonce must match the screen's newest open.
  | {
    kind: 'app-ready'; modelId: string; path: string; nonce: string;
    name: string; origin: string; started: boolean;
  }
  // Preserve the control plane's closed app-refusal vocabulary.
  | {
    kind: 'app-refused'; modelId: string; path: string; nonce: string;
    reason: AppRefusal; detail?: string;
  }
  // End an open on its boundary refusal from control or its session
  // trace. No app-specific answer follows that refusal.
  | { kind: 'app-refused-boundary'; modelId: string; path: string; nonce: string; reason: RefusalReason }
  // Report no app answer within `appOpenTimeoutMs`.
  | { kind: 'app-unanswered'; modelId: string; path: string; nonce: string }
  // Deliver the updater fingerprint directly at sequence zero, without
  // storing it for replay. It answers one enrolment attempt. Preserve
  // the nonce after correlation so the app applies it to that attempt.
  | { kind: 'deploy-fingerprint'; fingerprint: string; nonce: string }
  // The app owns the enrolment deadline. On a matching refusal, name
  // the attempt here so the app can apply its unanswered outcome early.
  | { kind: 'deploy-enroll-unanswered'; nonce: string }
  // A legacy `root_response` refusal carries no nonce. Correlate it
  // with this device's sole outstanding root response.
  | { kind: 'root-not-sent'; requestId: string; nonce: string }
  // Report an unanswered root decline after the approval deadline.
  // Approved commands retain their wait for the updater result.
  | { kind: 'root-unanswered'; requestId: string; nonce: string }
  // Device listings are direct sequence-zero state, not log records.
  // Preserve server decisions about this device, revocability and desk
  // instructions: the server derives them from the Noise session and
  // registry, which the client cannot independently verify.
  | { kind: 'devices-listed'; devices: DeviceRow[] }
  // Successful rename returns a listing. Preserve the server's refusal
  // reason separately when rename fails.
  | { kind: 'rename-refused'; reason: 'blank' | 'too_long' }
  // Use the server's explicit revoke result rather than inferring
  // success. Refusal reasons identify a failed server or helper step.
  | { kind: 'revoke-acked'; deviceId: string; nonce: string; ok: boolean; reason: string | null }
  // Keep unanswered revocation distinct from refusal. Silence leaves
  // access uncertain and requires refreshing the device listing. It must
  // produce a visible outcome rather than silently clearing the spinner.
  | { kind: 'revoke-unanswered'; deviceId: string; nonce: string }
  // Usage readings are direct sequence-zero account state, never stored
  // for replay. The server sends the same concurrent check to every
  // waiting device without a nonce, so accept readings without correlation.
  | { kind: 'usage-limits'; limits: UsageLimits }
  | { kind: 'usage-limits-unanswered' };

/** The initial conversation history bound lets an overnight session open
 * promptly with useful context. Expose older records as a fetchable gap. */
const OPEN_TAIL = 100;

const enc = new TextEncoder();
function fromHex(s: string): Uint8Array {
  const out = new Uint8Array(s.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(s.slice(i * 2, i * 2 + 2), 16);
  return out;
}

export class Conn {
  private keys: DeviceKeys;
  private cache: TraceCache;
  private connect: () => Transport;
  private now: () => number;
  private heartbeatTimeoutMs: number;
  private stopAckTimeoutMs: number;
  private compactAckTimeoutMs: number;
  private harnessModelAckTimeoutMs: number;
  private launchAckTimeoutMs: number;
  private approvalAckTimeoutMs: number;
  private readAnswerTimeoutMs: number;
  private writeAnswerTimeoutMs: number;
  private resolveAnswerTimeoutMs: number;
  private finishedAnswerTimeoutMs: number;
  private pairCodeWaitMs: number;
  private previewAnswerTimeoutMs: number;
  private appOpenTimeoutMs: number;
  private foundTranscriptTimeoutMs: number;
  private launchModelsAnswerTimeoutMs: number;
  private revokeAckTimeoutMs: number;
  private usageAnswerTimeoutMs: number;
  // Use one usage deadline because replies carry no nonce to distinguish
  // requests. Another request only resets the deadline.
  private usageTimer: ReturnType<typeof setTimeout> | null = null;
  private listeners: ((e: ConnEvent) => void)[] = [];
  private session: Session | null = null;
  private transport: Transport | null = null;
  /** The pairing socket is retained before it becomes the live transport so
   * `dispose()` can close it. The server withdraws a pending code request
   * only when that socket closes. */
  private pairingTransport: Transport | null = null;
  private subs = new Set<string>(); // Resubscribe these channels after reconnect.
  // Keep `from-zero` channels in `tailOwed` until their `tail_complete`.
  // Neither a live frame nor a gap proves the tail arrived whole. If
  // `tunneld` declines to relay it, no completion arrives and reconnect
  // requests the tail again. There is no separate deadline.
  private tailOwed = new Set<string>();
  // Paginate each missing range because one encrypted message cannot
  // carry arbitrary history. The `fromPart` offset resumes inside the
  // first missing sequence when a page ends in a split record.
  private gaps = new Map<string, Gap>();
  /** Defer counting front-evicted records while pagination runs or held
   * records separate them from the gap. The `settleEvicted` method merges
   * them only when the marker would count no cached record. */
  private evictedUncounted = new Map<string, { from: number; to: number }>();
  /** Reassemble `channel:seq` parts before gap detection, cache insertion
   * and view events. Records above the delivery ceiling share a sequence
   * and differ by part. Higher layers must receive whole records only. */
  private pieces: Pieces = new Map();
  private readonly core: ConnCore = this.makeCore();
  private readonly files = new ConnFiles(this.core);
  private readonly deploy = new ConnDeploy(this.core);
  private readonly lifecycle = new ConnLifecycle(this.core);
  private readonly requestLifetimeOwners: { cancelAll(): void }[] = [];

  private registerRequests<K, T>(owner: PendingRequests<K, T>): PendingRequests<K, T> {
    this.requestLifetimeOwners.push(owner);
    return owner;
  }

  private pendingCompacts = this.registerRequests(new PendingRequests<string, { modelId: string }>());
  /** Correlate revokes by their pending nonce. Another phone's response
   * or a replay must not clear a row still waiting for its own revoke. */
  private pendingRevokes = this.registerRequests(new PendingRequests<string, { deviceId: string }>());
  // Retain the requested model for the pending arrow because its
  // acknowledgement carries only resident and nonce, not the model choice.
  private pendingHarnessModels =
    this.registerRequests(new PendingRequests<string, { modelId: string; harnessModel: string }>());
  private pendingResolves = this.registerRequests(new PendingRequests<string, { modelId: string; count: number }>());
  private pendingFinished = new Map<string, {
    request: Extract<ConnEvent, { kind: 'finished-children-started' }>['request'];
    timer: ReturnType<typeof setTimeout>;
  }>();
  // Accept direct dictation results only for a locally established
  // resident/request pair, since they carry no device identity. Match
  // the server's active-capability bound and refuse a fifth local recording.
  private pendingDictations = new Set<string>();
  private hbTimer: ReturnType<typeof setTimeout> | null = null;
  private hbLost = false;
  private pairedState: PairedState | null = null;
  private disposed = false;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly backoffStart = 500;
  private readonly backoffCap = 15000;
  private backoffMs = 500;

  constructor(opts: {
    keys: DeviceKeys; cache: TraceCache; connect: () => Transport;
    now?: () => number; heartbeatTimeoutMs?: number; stopAckTimeoutMs?: number;
    compactAckTimeoutMs?: number;
    harnessModelAckTimeoutMs?: number;
    launchAckTimeoutMs?: number; approvalAckTimeoutMs?: number;
    readAnswerTimeoutMs?: number; writeAnswerTimeoutMs?: number; resolveAnswerTimeoutMs?: number; finishedAnswerTimeoutMs?: number;
    previewAnswerTimeoutMs?: number;
    appOpenTimeoutMs?: number;
    revokeAckTimeoutMs?: number;
    foundTranscriptTimeoutMs?: number;
    launchModelsAnswerTimeoutMs?: number;
    usageAnswerTimeoutMs?: number;
    pairCodeWaitMs?: number;
  }) {
    this.keys = opts.keys;
    this.cache = opts.cache;
    this.connect = opts.connect;
    this.now = opts.now ?? (() => Date.now());
    this.heartbeatTimeoutMs = opts.heartbeatTimeoutMs ?? 8000;
    // Outlast server termination confirmation and an interrupt's relaunch
    // budget. Otherwise the phone could report an unconfirmed kill while
    // the server is still completing it.
    this.stopAckTimeoutMs = opts.stopAckTimeoutMs ?? 20000;
    // Allow the server's three-minute compaction deadline, reconcile
    // interval and slack before reporting a missing answer locally.
    this.compactAckTimeoutMs = opts.compactAckTimeoutMs ?? 240000;
    // Outlast `SET_HARNESS_MODEL_DEADLINE` plus its reconcile sweep.
    // A shorter client deadline would produce two outcomes for one switch
    // in either arrival order.
    this.harnessModelAckTimeoutMs = opts.harnessModelAckTimeoutMs ?? 240000;
    // Launch needs time to start a systemd unit and harness before
    // replying, so allow longer than termination confirmation alone.
    this.launchAckTimeoutMs = opts.launchAckTimeoutMs ?? 30000;
    // Approval removes a pending request, writes a trace record and
    // delivers a line to the shim, without starting or killing a process.
    // Use a shorter deadline than Stop, but still report a dropped answer
    // rather than leaving the decision pending forever.
    this.approvalAckTimeoutMs = opts.approvalAckTimeoutMs ?? 15000;
    // The server answers revoke inline, with root-helper peer removal
    // bounded by its own deadline. Allow that work before reporting an
    // unanswered revoke on the row the operator just slid.
    this.revokeAckTimeoutMs = opts.revokeAckTimeoutMs ?? 15000;
    // Allow twice the harness usage probe's `usage::DEADLINE_MS`. Both
    // harnesses run concurrently and return individual failures. The extra
    // margin covers process startup, kill and transport so an on-time
    // reading does not race a client timeout.
    this.usageAnswerTimeoutMs = opts.usageAnswerTimeoutMs ?? 20000;
    // Read needs one filesystem operation on a worker, with immediate
    // capacity refusal and no process start or kill. Still bound waiting
    // for a direct reply that may be dropped while the operator uses the rail.
    this.readAnswerTimeoutMs = opts.readAnswerTimeoutMs ?? 10000;
    this.writeAnswerTimeoutMs = opts.writeAnswerTimeoutMs ?? writeAnswerTimeoutMs;
    // Resolver answers are direct and can be dropped rather than replayed.
    // Loaded path-resolution measurements fit within a third of this deadline.
    this.resolveAnswerTimeoutMs = opts.resolveAnswerTimeoutMs ?? 10000;
    // Finished-child queries read bounded registry state directly without
    // replay or a capacity/busy outcome. Bound local waiting so the count
    // row cannot remain pending forever.
    this.finishedAnswerTimeoutMs = opts.finishedAnswerTimeoutMs ?? 10000;
    this.pairCodeWaitMs = opts.pairCodeWaitMs ?? pairCodeWaitMs;
    // Preview requires a worker file open and local descriptor handoff,
    // without process startup or termination. Use the read deadline for
    // missing answers. A generic `request_refused` ends the request earlier
    // with the same unanswered outcome because no preview-specific failure
    // body identifies the cause. Increasing this deadline only prolongs
    // waiting for logged path or handoff failures that send no reply.
    this.previewAnswerTimeoutMs = opts.previewAnswerTimeoutMs ?? 10000;
    this.foundTranscriptTimeoutMs = opts.foundTranscriptTimeoutMs ?? foundTranscriptTimeoutMs;
    this.launchModelsAnswerTimeoutMs = opts.launchModelsAnswerTimeoutMs ?? launchModelsAnswerTimeoutMs;
    this.appOpenTimeoutMs = opts.appOpenTimeoutMs ?? appOpenTimeoutMs;
  }

  /** The one view of this connection its request families share. Every
   * member reads `conn` at call time, never a copy taken at construction. */
  private makeCore(): ConnCore {
    const conn = this;
    return {
      get keys() { return conn.keys; },
      get session() { return conn.session; },
      get transport() { return conn.transport; },
      get readAnswerTimeoutMs() { return conn.readAnswerTimeoutMs; },
      get writeAnswerTimeoutMs() { return conn.writeAnswerTimeoutMs; },
      get previewAnswerTimeoutMs() { return conn.previewAnswerTimeoutMs; },
      get appOpenTimeoutMs() { return conn.appOpenTimeoutMs; },
      get foundTranscriptTimeoutMs() { return conn.foundTranscriptTimeoutMs; },
      get launchModelsAnswerTimeoutMs() { return conn.launchModelsAnswerTimeoutMs; },
      get approvalAckTimeoutMs() { return conn.approvalAckTimeoutMs; },
      get launchAckTimeoutMs() { return conn.launchAckTimeoutMs; },
      get stopAckTimeoutMs() { return conn.stopAckTimeoutMs; },
      now: () => conn.now(),
      txSend: (m) => conn.txSend(m),
      emit: (e) => conn.emit(e),
    };
  }

  on(cb: (e: ConnEvent) => void): void { this.listeners.push(cb); }
  private emit(e: ConnEvent): void { for (const l of this.listeners) l(e); }

  /** Default the device name only for callers without a typed name,
   * such as test stacks and `#pair=` links. */
  async pair(bundle: PairingBundle, name = 'iphone'): Promise<PairedState> {
    // Send the app's schema in the greeting so a server can explain an
    // unsupported cached app version on the pairing screen before its
    // first ordinary frame fails.
    return this.pairOver(bundle.server_pub_hex, bundle.ws_url, 'pair',
      (pop): PairPayload => ({ token: bundle.token, name, sign_pub: this.keys.deviceId, pop }));
  }

  /** Code pairing pins `/server-key` exactly as a pasted bundle's server key. Reject a
   * mismatch before message 3 so the code and proof of possession are not
   * sent to another responder. Send nothing after message 3 while the
   * operator types: another message would desynchronise Noise counters.
   * Call `onSent` after message 3 is sent. Resolve with paired state or
   * reject with the server's `PairRefusedError` reason, socket/key error,
   * or expiry of `pairCodeWaitMs`. */
  async pairByCode(serverPubHex: string, wsUrl: string, code: string, onSent?: () => void): Promise<PairedState> {
    return this.pairOver(serverPubHex, wsUrl, 'pair_request',
      (pop): PairRequestPayload => ({ code, sign_pub: this.keys.deviceId, pop }), this.pairCodeWaitMs, onSent);
  }

  private async pairOver(
    serverPubHex: string, wsUrl: string, hello: 'pair' | 'pair_request',
    payloadFor: (pop: string) => PairPayload | PairRequestPayload, waitMs?: number, onSent?: () => void,
  ): Promise<PairedState> {
    this.emit({ kind: 'status', state: 'connecting' });
    const t = this.connect();
    this.pairingTransport = t;
    const hs = new XXInitiator(this.keys.noisePriv);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const paired = new Promise<PairedState>((resolve, reject) => {
      let stage = 0;
      t.onBinary((b) => {
        try {
          if (stage === 0) {
            hs.readMsg2(b);
            if (hex(hs.remoteStatic()) !== serverPubHex.toLowerCase()) {
              reject(new Error('server key mismatch: pinned key does not match responder'));
              return;
            }
            const pop = signPop(this.keys, hs.handshakeHash());
            t.send(hs.writeMsg3(enc.encode(JSON.stringify(payloadFor(pop)))));
            this.session = hs.intoSession();
            stage = 1;
            onSent?.();
          } else {
            const msg = decodeServer(this.session!.decrypt(b));
            if (msg.op === 'paired') {
              resolve({ serverPubHex, deviceId: msg.device_id, wsUrl });
            } else if (msg.op === 'pair_refused') {
              reject(new PairRefusedError(msg.reason));
            } else if (msg.op === 'error') { reject(new Error(msg.message)); }
          }
        } catch (e) { reject(e as Error); }
      });
      t.onClose(() => reject(new Error('closed during pairing')));
      if (waitMs !== undefined) timer = setTimeout(() => reject(new Error('no answer while pairing')), waitMs);
      t.send(encodeHello(hello));
      t.send(hs.writeMsg1());
    });
    try {
      await paired;
    } catch (e) {
      // Close every unsuccessful pairing socket so the server withdraws
      // any pending code request.
      t.close();
      throw e;
    } finally {
      if (timer !== undefined) clearTimeout(timer);
      if (this.pairingTransport === t) this.pairingTransport = null;
    }
    this.transport = t;
    return paired;
  }

  async resume(state: PairedState): Promise<void> {
    this.pairedState = state;
    this.emit({ kind: 'status', state: 'connecting' });
    const t = this.connect();
    const hs = new IKInitiator(this.keys.noisePriv, fromHex(state.serverPubHex));
    let established = false;
    await new Promise<void>((resolve, reject) => {
      t.onBinary((b) => {
        try {
          if (!established) {
            hs.readMsg2(b);
            this.session = hs.intoSession();
            this.transport = t;
            established = true;
            resolve();
          } else {
            this.onTransport(b);
          }
        } catch (e) { reject(e as Error); }
      });
      // Reject pre-handshake closure so `scheduleReconnect` doubles backoff
      // and retries while the server remains down. A post-handshake closure
      // starts the reconnect loop instead.
      t.onClose(() => {
        if (!established) {
          reject(new Error('closed during resume handshake'));
        } else {
          this.emit({ kind: 'status', state: 'reconnecting' });
          this.scheduleReconnect();
        }
      });
      t.send(encodeHello('resume'));
      t.send(hs.writeMsg1());
    });
    this.backoffMs = this.backoffStart;
    this.emit({ kind: 'status', state: 'live' });
    this.resubscribeAll();
  }

  /** Resume trace subscriptions from their cached sequence, not
   * `MAX_SAFE_INTEGER`. The latter yields a complete empty replay, so work
   * produced during an outage can remain undelivered and unmarked if the
   * resident emits no later live frame to trigger gap detection.
   * Subscribe control at now instead: its stored heartbeats create a large
   * backlog that would otherwise paginate on reconnect. An acknowledgement
   * produced during the outage can consequently be lost.
   * Request incomplete opening tails again with `OPEN_TAIL`. Without a
   * tail, replay uses the in-memory ring, which is empty after a deploy.
   * Only `tail_complete` proves opening history arrived whole: live frames
   * and gaps can arrive before its records.
   * Reset update's cache and request from zero because a restarted
   * `tunneld` numbers its ring from 1. Resuming an old high-water mark
   * could omit awaiting-commit state and prevent deployment confirmation.
   * Replaying from the same daemon repeats a few records, which the deploy
   * model accepts as the same state. */
  private resubscribeAll(): void {
    for (const ch of this.subs) {
      if (ch === 'control') this.sendSubscribe(ch, Number.MAX_SAFE_INTEGER);
      else if (ch === 'update') {
        this.cache.reset(ch);
        this.gaps.delete(ch);
        this.evictedUncounted.delete(ch);
        this.sendSubscribe(ch, 0);
      }
      else if (this.tailOwed.has(ch)) this.sendSubscribe(ch, 0, OPEN_TAIL);
      else this.sendSubscribe(ch, this.cache.lastSeq(ch));
      // Reissue active history pagination because replies target only the
      // connection that requested them. Otherwise a disconnect leaves the
      // marker unchanged and the first tap pending until another tap.
      if (this.gaps.get(ch)?.walking) this.requestGapPage(ch);
    }
  }

  private scheduleReconnect(): void {
    if (this.disposed) return;
    if (this.reconnectTimer) return;
    this.session = null;
    this.transport = null;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (this.disposed || !this.pairedState) return;
      this.resume(this.pairedState).catch(() => {
        this.backoffMs = Math.min(this.backoffMs * 2, this.backoffCap);
        this.scheduleReconnect();
      });
    }, this.backoffMs);
  }

  private rejoin(f: Frame): Frame | null {
    const r = rejoinPure(this.pieces, f);
    this.pieces = r.pieces;
    return r.frame;
  }

  private onTransport(b: Uint8Array): void {
    const msg = decodeServer(this.session!.decrypt(b));
    switch (msg.op) {
      case 'frame': {
        // Consume direct sequence-zero answers before reassembly, gap checks,
        // cache insertion and frame emission. They have no log position.
        // Caching read windows would evict control acknowledgements and
        // snapshots, while novelty and completeness checks would compare them
        // with unrelated sequences. Reads fit one frame before delivery and
        // never split. Buffering an unexpected part would wait for nonexistent
        // siblings and hide the answer.
        if (this.files.noteReadAnswer(msg.frame)) break;
        // A save part's answer is direct and unsequenced for the same reasons.
        if (this.files.noteWriteAnswer(msg.frame)) break;
        // Finished-child state is also direct and unsequenced, like file reads.
        if (this.noteFinishedChildrenAnswer(msg.frame)) break;
        // Path results are direct, sequence zero and never stored or split.
        if (this.noteResolveAnswer(msg.frame)) break;
        // Found-conversation pages are direct, unsplit state, not records
        // belonging to the control log.
        if (this.files.noteFoundTranscript(msg.frame)) break;
        // Launch-model lists are direct to this device, never stored or split.
        if (this.files.noteLaunchModels(msg.frame)) break;
        // Preview tokens are direct and unsplit, with no sequence that gap
        // or cache operations can meaningfully compare.
        if (this.files.notePreviewAnswer(msg.frame)) break;
        // App replies are device-directed sequence-zero state, never stored.
        if (this.files.noteAppAnswer(msg.frame)) break;
        // Fingerprint replies have sequence zero and no log position. Consume
        // them before novelty checks would discard every reply after the first
        // as a duplicate.
        if (this.deploy.noteFingerprintAnswer(msg.frame)) break;
        // Device state and revoke answers are direct to the requesting
        // connection, not published records. Consume them before cache, novelty
        // and gap operations compare their zero sequences with unrelated
        // positions and drop later replies as duplicates.
        if (this.noteDeviceList(msg.frame)) break;
        if (this.noteRevokeAck(msg.frame)) break;
        if (this.noteRenameRefused(msg.frame)) break;
        // Usage readings are direct sequence-zero state, never stored.
        if (this.noteUsageLimits(msg.frame)) break;
        if (this.noteDictationResult(msg.frame)) break;
        // Without an updater, `tunneld` answers root responses directly on
        // update at sequence zero, with no log position.
        if (this.deploy.noteDirectRootResult(msg.frame)) break;
        // Consume device-directed sequence-zero refusals before caching.
        // End only the pending request with the named nonce.
        if (this.noteRequestRefused(msg.frame)) break;
        const joined = this.rejoin(msg.frame);
        if (!joined) break;
        const f = joined;
        if (f.channel === 'control' && f.type === 'heartbeat') this.noteHeartbeat();
        this.files.noteAppBoundary(f);
        if (f.channel === 'control' && f.type === 'stop_ack') this.lifecycle.noteStopAck(f);
        if (f.channel === 'control' && f.type === 'compact_ack') this.noteCompactAck(f);
        if (f.channel === 'control' && f.type === 'harness_model_ack') this.noteHarnessModelAck(f);
        if (f.channel === 'control' && f.type === 'listing') this.files.noteListing(f);
        if (f.channel === 'control' && f.type === 'launch_ack') this.lifecycle.noteLaunchAck(f);
        if (f.channel === 'control' && f.type === 'resume_ack') this.lifecycle.noteResumeAck(f);
        if (f.channel === 'control' && f.type === 'forget_ack') this.lifecycle.noteForgetAck(f);
        if (f.channel === 'control' && f.type === 'forget_many_ack') this.lifecycle.noteForgetManyAck(f);
        if (f.channel === 'control' && f.type === 'cancel_native_ack') this.lifecycle.noteCancelNativeAck(f);
        if (f.channel === 'control' && f.type === 'approval_ack') this.lifecycle.noteApprovalAck(f);
        if (f.channel === 'update' && f.type === 'deploy_card') this.deploy.noteDeployCard(f);
        if (f.channel === 'update' && f.type === 'root_card') this.deploy.noteRootCard(f);
        if (f.channel === 'update' && f.type === 'root_result') this.deploy.noteRootResult(f);
        this.deploy.noteRootRefusal(f);
        this.files.noteLaunchModelsRefusal(f);
        const gap = this.cache.gapBefore(f.channel, f.seq);
        // A new live gap does not change active pagination. Preserve
        // `walking`, or a first tail record arriving after the user taps the
        // truncation marker would mark pagination idle and stop Load all after
        // one page. Preserve `rest` so bounded fetching cannot hide an older
        // untouched span when it completes. Preserve `fromPart` only when
        // `from` is unchanged: a part cursor belongs to that sequence. Resetting
        // it during a split-record fetch could leave a record permanently
        // incomplete, while retaining it for another sequence is invalid.
        if (gap && this.subs.has(f.channel)) {
          const held = this.gaps.get(f.channel);
          const fromPart = held && held.from === gap.from ? held.fromPart : 0;
          this.noteGap(f.channel, gap.from, gap.to, fromPart, held?.walking ?? false, held?.rest);
        }
        this.noteEvicted(f.channel, this.cache.append(f));
        this.emit({ kind: 'frame', frame: f });
        break;
      }
      case 'replay_gap': this.noteGap(msg.channel, msg.missing_from, msg.missing_to); break;
      // Completion follows all store-tail records and their gap marker,
      // so reconnect may now resume from the cache cursor.
      case 'tail_complete': this.tailOwed.delete(msg.channel); break;
      case 'history': {
        // Reassemble before emitting records, while advancing pagination
        // from raw parts. A page can end mid-record. Keep its parts across
        // later pages and reconnects until the remaining parts arrive.
        const joined: Frame[] = [];
        for (const raw of msg.frames) {
          const j = this.rejoin(raw);
          if (j) joined.push(j);
        }
        // Emit history before requesting the next page so the shell caches
        // this page before another can arrive.
        this.emit({ kind: 'history', channel: msg.channel, frames: joined });
        this.advanceGap(msg.channel, msg.frames);
        break;
      }
      // Preserve server error text. Command and version refusals explain
      // conditions this client cannot reconstruct, including that its cached
      // version is too old.
      case 'error': this.emit({ kind: 'error', message: msg.message }); break;
      // Older apps drop unknown operations. Carry compatibility refusals
      // as `error` so those apps can display them.
      default: break;
    }
  }

  /** The `noteGap` method records an inclusive missing range. The
   * `fromPart` offset resumes inside its first sequence when a page ended in a split record.
   * Default `walking` to false for a server-announced truncation. Active
   * pagination callers must pass true: `advanceGap` announces unbounded
   * successor ranges, and live detection retains the current flag. Losing
   * it classifies the next page as an unsolicited reply and stops fetching.
   * Pass `rest` explicitly. Live detection preserves a bounded request's
   * older untouched span, while server announcements and pagination
   * completion replace it. Implicit retention could restore a remainder
   * that a caller intended to clear. Reconnect separately reissues pages
   * that were pending on the old socket. */
  private noteGap(
    channel: string,
    from: number,
    to: number,
    fromPart = 0,
    walking = false,
    rest?: { from: number; to: number },
    evicted = false,
  ): void {
    if (to < from) return;
    this.gaps.set(channel, { from, to, fromPart, walking, rest });
    this.emit({ kind: 'gap', channel, from, to, count: to - from + 1, ...(evicted ? { evicted: true as const } : {}) });
    // An idle replacement gap may now adjoin deferred evictions. Try
    // merging them without counting cached records.
    if (!walking) this.settleEvicted(channel);
  }

  /** Fetch a gap using server-sized pages, continuing where each reply
   * stops. With a limit fetch only the newest sequences, then announce
   * the older untouched span. The marker sits above currently displayed
   * records, so a partial expansion should reveal their immediate
   * predecessors rather than the start of the conversation. Unbounded
   * expansion can fetch thousands of records.
   * Each tap reselects from everything still missing, including an older
   * `rest`. Continuation of an active request belongs to `advanceGap`. */
  expandGap(channel: string, limit?: number): void {
    const g = this.gaps.get(channel);
    if (!g) return;
    this.gaps.set(channel, boundedAsk(g, limit));
    this.requestGapPage(channel);
  }

  /** Distinguish progress events during requested pagination from idle
   * gap announcements that require another tap. */
  isWalking(channel: string): boolean {
    return this.gaps.get(channel)?.walking === true;
  }

  /** Only processing `tail_complete` confirms the opening tail. One
   * displayed row does not prove all opening history arrived. */
  tailComplete(channel: string): boolean {
    return !this.tailOwed.has(channel);
  }

  private requestGapPage(channel: string): void {
    const g = this.gaps.get(channel);
    if (!g) return;
    const ask = nextAsk(g);
    this.requestRange(channel, ask.from, ask.to, ask.fromPart);
  }

  /** Continue the next history page, announce a bounded request's older
   * untouched span, or close the gap. Empty replies and replies wholly
   * below the request end pagination, avoiding endless empty retries. */
  private advanceGap(channel: string, frames: Frame[]): void {
    const g = this.gaps.get(channel);
    // Ignore history for an idle gap. Direct delivery is keyed by device,
    // not view, so a previous app instance's reply can arrive here. Advancing
    // it would fetch and close the whole gap without a tap in this view.
    if (!g || !g.walking) return;
    const r = advancePure(g, frames);
    if (r.gap) {
      // Announce unbounded progress with its active flag. Bounded progress
      // updates silently until completion so the marker does not undercount
      // its untouched older span.
      if (r.announce) this.noteGap(channel, r.gap.from, r.gap.to, r.gap.fromPart, r.gap.walking);
      else this.gaps.set(channel, r.gap);
      this.requestGapPage(channel);
      return;
    }
    this.endWalk(channel, r.rest);
  }

  /** After bounded pagination, restore the older untouched span as a
   * fetchable marker. Otherwise close the marker unless deferred
   * evictions create another missing range. */
  private endWalk(channel: string, rest: Gap['rest']): void {
    // Include records evicted during pagination in the resulting marker.
    if (rest) {
      this.noteGap(channel, rest.from, rest.to);
      return;
    }
    this.gaps.delete(channel);
    // If pagination left no range, deferred evictions may still require
    // a marker rather than a gap-closed event.
    this.settleEvicted(channel);
    if (!this.gaps.has(channel)) this.emit({ kind: 'gap-closed', channel });
  }

  /** The `noteEvicted` method counts evicted front records so long live
   * sessions do not leave an unmarked, unfetchable span just above the displayed history.
   * Defer merging until `settleEvicted` can count only missing records.
   * Expose this method because the shell also appends history to the cache. */
  noteEvicted(channel: string, evicted: readonly Frame[]): void {
    if (evicted.length === 0 || channel === 'control' || channel === 'update' || !this.subs.has(channel)) return;
    const seqs = evicted.map((f) => f.seq);
    const prev = this.evictedUncounted.get(channel);
    this.evictedUncounted.set(channel, {
      from: Math.min(...seqs, prev?.from ?? Infinity),
      to: Math.max(...seqs, prev?.to ?? -Infinity),
    });
    this.settleEvicted(channel, true);
  }

  /** Merge evictions only when the combined marker would include no
   * cached record. There is one inclusive gap per channel, so an interior
   * gap cannot merge with front evictions while held records separate
   * them. Otherwise its count would include displayed records, and
   * expansion would reduce the count without showing new content. Defer
   * until the gap closes or those held records are evicted. Never merge
   * during pagination, whose range must remain stable until `endWalk`. */
  private settleEvicted(channel: string, evicted = false): void {
    let dropped = this.evictedUncounted.get(channel);
    if (!dropped) return;
    const g = this.gaps.get(channel);
    if (g?.walking) return;
    // Remove recovered records from either end of the evicted span before
    // counting it as missing again.
    const back = new Set(this.cache.rangeFromCache(channel, dropped.from, dropped.to).map((f) => f.seq));
    let { from: lo, to: hi } = dropped;
    while (lo <= hi && back.has(lo)) lo += 1;
    while (hi >= lo && back.has(hi)) hi -= 1;
    if (lo > hi) { this.evictedUncounted.delete(channel); return; }
    dropped = { from: lo, to: hi };
    this.evictedUncounted.set(channel, dropped);
    const from = g ? Math.min(g.from, dropped.from) : dropped.from;
    const to = g ? Math.max(g.to, dropped.to) : dropped.to;
    if (this.cache.rangeFromCache(channel, from, to).length > 0) return;
    this.evictedUncounted.delete(channel);
    this.noteGap(channel, from, to, g && g.from === from ? g.fromPart : 0, false, undefined, evicted);
  }

  private txSend(msg: Parameters<typeof encodeClient>[0]): void {
    this.transport!.send(this.session!.encrypt(encodeClient(msg)));
  }
  private sendSubscribe(channel: string, afterSeq: number, tail = 0): void {
    this.txSend({ op: 'subscribe', channel, after_seq: afterSeq, tail });
  }

  /** Live starts at now. From-zero requests the conversation's opening
   * tail. Backlog uses `after_seq: 0, tail: 0` to read `tunneld`'s ring.
   * Any positive tail routes to the control plane trace store in session.rs.
   * Update data never reaches that store, so it needs backlog to show a
   * build staged before the phone opened. The existing mode comparisons
   * produce both zero values for backlog. */
  subscribe(channel: string, mode: 'live' | 'from-zero' | 'backlog'): void {
    this.subs.add(channel);
    if (mode === 'from-zero') this.tailOwed.add(channel);
    // Record subscriptions even while offline so reconnect requests them,
    // including any opening tail still awaiting completion.
    if (!this.transport || !this.session) return;
    // Fetch only the conversation's tail on opening. An overnight session
    // once replayed an eleven-megabyte store record by record. Older
    // history remains fetchable through the server's gap marker. Reconnect
    // uses the cached cursor after tail completion, and repeats the opening
    // tail until completion is confirmed.
    this.sendSubscribe(
      channel,
      mode === 'live' ? Number.MAX_SAFE_INTEGER : 0,
      mode === 'from-zero' ? OPEN_TAIL : 0,
    );
  }
  requestRange(channel: string, from: number, to: number, fromPart = 0): void {
    this.txSend({ op: 'range_request', channel, from_seq: from, to_seq: to, from_part: fromPart });
  }
  setPushSubscription(sub: string): void {
    this.txSend({ op: 'set_push_subscription', subscription: sub });
  }

  /** Compaction acknowledgements require this device's pending compaction nonce.
   * Another phone's answer or a replay must not close a sheet awaiting its own result. */
  private noteCompactAck(frame: Frame): void {
    const parsed = parseCompactAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, result, detail } = parsed.value;
    const entry = this.pendingCompacts.take(nonce);
    if (!entry) return;
    this.emit({
      kind: 'compact', modelId: entry.modelId, nonce,
      state: 'acknowledged', result,
      ...(detail !== undefined ? { detail } : {}),
    });
  }

  /** Consume unsequenced device state rather than publishing a frame.
   * Check channel as well as kind to keep the direct-answer contract
   * consistent. This does not authenticate a forged frame already on
   * control, since the control-plane link can publish there.
   * Retain the previous listing when parsing fails. Emptying it would
   * falsely imply no devices remain enrolled. */
  private noteDeviceList(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'device_list') return false;
    const parsed = parseDeviceList(frame.body);
    if (!parsed.ok) return true;
    this.emit({ kind: 'devices-listed', devices: parsed.value });
    return true;
  }

  /** Rename refusals are connection-directed sequence-zero state,
   * like the successful device listing, and must not enter the cache. */
  private noteRenameRefused(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'rename_refused') return false;
    const parsed = parseRenameRefused(frame.body);
    if (!parsed.ok) return true;
    this.emit({ kind: 'rename-refused', reason: parsed.value.reason });
    return true;
  }

  /** Revoke acknowledgements require this device's pending revoke nonce.
   * A foreign answer must not clear a row whose device may still have access. */
  private noteRevokeAck(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'revoke_ack') return false;
    const parsed = parseRevokeAck(frame.body);
    if (!parsed.ok) return true;
    const { nonce, ok, reason } = parsed.value;
    const entry = this.pendingRevokes.take(nonce);
    if (!entry) return true; // Ignore an ack for a revoke this device is not awaiting.
    // Identify the row from the pending request, not the echoed device.
    this.emit({ kind: 'revoke-acked', deviceId: entry.deviceId, nonce, ok, reason });
    return true;
  }

  /** Consume unreadable usage answers without clearing the deadline.
   * It will report that no usable reading arrived. */
  private noteUsageLimits(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'usage_limits') return false;
    const parsed = parseUsageLimits(frame.body);
    if (!parsed.ok) return true;
    if (this.usageTimer) { clearTimeout(this.usageTimer); this.usageTimer = null; }
    this.emit({ kind: 'usage-limits', limits: parsed.value });
    return true;
  }

  private dictationKey(modelId: string, requestId: string): string {
    return JSON.stringify([modelId, requestId]);
  }

  /** Consume dictation kinds before reassembly, gap and cache operations.
   * Drop malformed, split, stale or mismatched direct replies here so
   * they cannot become generic frames with false control-log positions. */
  private noteDictationResult(frame: Frame): boolean {
    const kinds = new Set(['dictation_ready', 'dictation_partial', 'dictation_final', 'dictation_failed']);
    if (!kinds.has(frame.type)) return false;
    if (frame.channel !== 'control' || frame.seq !== 0 || frame.part !== undefined || frame.parts !== undefined) {
      return true;
    }
    if (frame.type === 'dictation_ready') {
      const parsed = parseDictationReady(frame.body);
      if (!parsed.ok) return true;
      const value = parsed.value;
      if (!this.pendingDictations.has(this.dictationKey(value.model_id, value.request_id))) return true;
      this.emit({ kind: 'dictation-ready', modelId: value.model_id,
        requestId: value.request_id, token: value.token });
    } else if (frame.type === 'dictation_partial') {
      const parsed = parseDictationPartial(frame.body);
      if (!parsed.ok) return true;
      const value = parsed.value;
      if (!this.pendingDictations.has(this.dictationKey(value.model_id, value.request_id))) return true;
      this.emit({ kind: 'dictation-partial', modelId: value.model_id,
        requestId: value.request_id, revision: value.revision, text: value.text,
        audioThroughMs: value.audio_through_ms });
    } else if (frame.type === 'dictation_final') {
      const parsed = parseDictationFinal(frame.body);
      if (!parsed.ok) return true;
      const value = parsed.value;
      const key = this.dictationKey(value.model_id, value.request_id);
      if (!this.pendingDictations.has(key)) return true;
      this.pendingDictations.delete(key);
      this.emit({ kind: 'dictation-final', modelId: value.model_id,
        requestId: value.request_id, revision: value.revision, text: value.text });
    } else {
      const parsed = parseDictationFailed(frame.body);
      if (!parsed.ok) return true;
      const value = parsed.value;
      const key = this.dictationKey(value.model_id, value.request_id);
      if (!this.pendingDictations.has(key)) return true;
      this.pendingDictations.delete(key);
      this.emit({ kind: 'dictation-failed', modelId: value.model_id,
        requestId: value.request_id, stage: value.stage, reason: value.reason });
    }
    return true;
  }

  sendDictateBegin(request: {
    modelId: string; requestId: string; leftContext: string; rightContext: string;
  }): string {
    const { modelId, requestId, leftContext, rightContext } = request;
    if (modelId === '' || requestId === '') throw new Error('dictation ids must be nonempty');
    const enc = new TextEncoder();
    if (enc.encode(leftContext).length > 4_096 || enc.encode(rightContext).length > 4_096) {
      throw new Error('dictation context exceeds its ceiling');
    }
    const key = this.dictationKey(modelId, requestId);
    if (this.pendingDictations.has(key)) throw new Error('dictation request is already outstanding');
    if (this.pendingDictations.size >= 4) {
      throw new Error('too many outstanding dictations');
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'dictate_begin', model_id: modelId, request_id: requestId,
      left_context: leftContext, right_context: rightContext, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'dictate_begin', content_type: 'application/json', body,
      model_id: modelId,
    };
    this.txSend({ op: 'send_frame', frame });
    this.pendingDictations.add(key);
    return nonce;
  }

  retireDictation(modelId: string, requestId: string): void {
    this.pendingDictations.delete(this.dictationKey(modelId, requestId));
  }

  /** Sign usage requests because they start harness processes under the
   * operator's account. A fresh single-use nonce prevents a captured
   * request from repeatedly starting them. The returned nonce is not
   * echoed in readings, so it does not correlate their answers. */
  sendUsageLimits(): string | null {
    if (!this.transport || !this.session) return null;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, { action: 'usage_limits', nonce, issued_at: Date.now() });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'usage_limits', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    if (this.usageTimer) clearTimeout(this.usageTimer);
    this.usageTimer = setTimeout(() => {
      this.usageTimer = null;
      this.emit({ kind: 'usage-limits-unanswered' });
    }, this.usageAnswerTimeoutMs);
    return nonce;
  }

  /** Cancel the usage deadline on refusal so it cannot later report
   * a second unanswered outcome. */
  cancelUsageDeadline(): void {
    if (this.usageTimer) { clearTimeout(this.usageTimer); this.usageTimer = null; }
  }

  /** See ConnDeploy.sendDeployCommit. */
  sendDeployCommit(requestId: string): boolean { return this.deploy.sendDeployCommit(requestId); }

  /** Rename is unsigned because it changes a label, not authority.
   * The server identifies the device from the session, never the body,
   * and returns a listing or `rename_refused`. Return false offline. */
  sendRenameDevice(name: string): boolean {
    if (!this.transport || !this.session) return false;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'rename_device', content_type: 'application/json', body: { name },
    };
    this.txSend({ op: 'send_frame', frame });
    return true;
  }

  /** Device listing is unsigned: it reads state without creating or
   * granting authority. Noise enrolment identifies the caller, and the
   * server marks this device from the session, not caller input.
   * Keep no deadline or pending entry: reopening Settings can refresh a
   * stale listing after silence. Return false offline so the caller
   * can also retry on link recovery. */
  sendListDevices(): boolean {
    if (!this.transport || !this.session) return false;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'list_devices', content_type: 'application/json', body: {},
    };
    this.txSend({ op: 'send_frame', frame });
    return true;
  }

  /** Revoke the tunnel peer, enrolment and live connection in that order.
   * Sign the device target inside the payload so transit changes cannot
   * redirect approval to another device, including the approving phone.
   * Return its nonce for the row's pending state. Do not supersede or
   * queue revokes: each is an irreversible separate action. */
  sendRevoke(deviceId: string): string | null {
    if (!this.transport || !this.session) return null;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'revoke_device', device_id: deviceId, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'revoke_device', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireRevoke(nonce); }, this.revokeAckTimeoutMs);
    this.pendingRevokes.arm(nonce, { deviceId }, timer);
    return nonce;
  }

  /** Sign compaction's action and resident id because it irreversibly
   * replaces model context with a summary, whereas stopping preserves
   * context for resume. A measured Claude Code 2.1.251 compaction took
   * 51 seconds without output. Allow the server's three-minute deadline
   * plus its reconcile sweep before reporting a client timeout, or one
   * tap can produce competing outcomes. */
  sendCompact(modelId: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'compact', model_id: modelId, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'compact', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireCompact(nonce); }, this.compactAckTimeoutMs);
    this.pendingCompacts.arm(nonce, { modelId }, timer);
    this.emit({ kind: 'compact', modelId, nonce, state: 'pending' });
    return nonce;
  }

  /** Model-switch acknowledgements require this device's pending model-switch nonce.
   * Another phone's answer or a replay must not clear an arrow awaiting its own result. */
  private noteHarnessModelAck(frame: Frame): void {
    const parsed = parseHarnessModelAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, result, detail } = parsed.value;
    const entry = this.pendingHarnessModels.take(nonce);
    if (!entry) return;
    this.emit({
      kind: 'harness-model', modelId: entry.modelId, harnessModel: entry.harnessModel, nonce,
      state: 'acknowledged', result,
      ...(detail !== undefined ? { detail } : {}),
    });
  }

  /** Sign model changes because they alter the spending rate of future
   * turns and persist across relaunches. Send `harnessModel` exactly as
   * offered: aliases and reported full ids can differ, and mapping
   * between them here would sign a guessed model selection. */
  sendSetHarnessModel(modelId: string, harnessModel: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'set_harness_model', model_id: modelId, harness_model: harnessModel, nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'set_harness_model', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireHarnessModel(nonce); }, this.harnessModelAckTimeoutMs);
    this.pendingHarnessModels.arm(nonce, { modelId, harnessModel }, timer);
    this.emit({ kind: 'harness-model', modelId, harnessModel, nonce, state: 'pending' });
    return nonce;
  }

  /** See ConnFiles.sendBrowse. */
  sendBrowse(path: string): void { this.files.sendBrowse(path); }

  /** The bounded batch uses the path-link model's nonce. On false
   * return, the caller retires model request state so a later draw can
   * retry without a stranded transport request. */
  sendResolvePaths(modelId: string, candidates: readonly string[], nonce: string): boolean {
    if (this.disposed || !this.transport || !this.session) return false;
    if (nonce === '' || enc.encode(nonce).length > MAX_RESOLVE_NONCE_BYTES
      || enc.encode(modelId).length > MAX_RESOLVE_NONCE_BYTES
      || candidates.length > MAX_RESOLVE_CANDIDATES
      || candidates.some((c) => enc.encode(c).length > MAX_RESOLVE_CANDIDATE_BYTES)
      || this.pendingResolves.has(nonce)) return false;
    for (const [, p] of this.pendingResolves.entries()) if (p.modelId === modelId) return false;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'resolve_paths', content_type: 'application/json',
      body: { model_id: modelId, candidates: [...candidates], nonce },
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireResolvePaths(nonce); }, this.resolveAnswerTimeoutMs);
    this.pendingResolves.arm(nonce, { modelId, count: candidates.length }, timer);
    return true;
  }

  private sendFinishedChildren(
    request: Extract<ConnEvent, { kind: 'finished-children-started' }>['request'],
  ): string | null {
    if (this.disposed || !this.transport || !this.session) return null;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(16)));
    const body = request.kind === 'list'
      ? { model_id: request.parentId, nonce,
          ...(request.after !== undefined ? { after: request.after } : {}) }
      : { nonce, ids: [...request.ids] };
    const timer = setTimeout(() => { this.expireFinishedChildren(nonce); }, this.finishedAnswerTimeoutMs);
    this.pendingFinished.set(nonce, { request, timer });
    // Emit correlation state before a test transport can synchronously
    // reply. On throwing send, clear both sides through the unanswered
    // event so no pending nonce or timer remains.
    this.emit({ kind: 'finished-children-started', nonce, request });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'finished_children', content_type: 'application/json', body,
    };
    try {
      this.txSend({ op: 'send_frame', frame });
    } catch {
      const pending = this.pendingFinished.get(nonce);
      if (pending) clearTimeout(pending.timer);
      this.pendingFinished.delete(nonce);
      this.emit({ kind: 'finished-children-unanswered', nonce });
      return null;
    }
    return nonce;
  }

  sendFinishedChildrenList(parentId: string, topId = parentId, after?: string): string | null {
    if (enc.encode(parentId).length === 0 || enc.encode(parentId).length > 128
      || enc.encode(topId).length === 0 || enc.encode(topId).length > 128
      || (after !== undefined && (enc.encode(after).length === 0 || enc.encode(after).length > 256))) {
      return null;
    }
    return this.sendFinishedChildren({ kind: 'list', parentId, topId,
      ...(after !== undefined ? { after } : {}) });
  }

  sendFinishedChildrenIds(topId: string, ids: readonly string[]): string | null {
    if (enc.encode(topId).length === 0 || enc.encode(topId).length > 128
      || ids.length === 0 || ids.length > 64
      || ids.some((id) => enc.encode(id).length === 0 || enc.encode(id).length > 128)) return null;
    return this.sendFinishedChildren({ kind: 'ids', topId, ids: [...ids] });
  }

  private noteFinishedChildrenAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'finished_children_answer') return false;
    const parsed = parseFinishedChildrenAnswer(frame.body);
    if (!parsed.ok) return true;
    const answer = parsed.value;
    const pending = this.pendingFinished.get(answer.nonce);
    if (!pending) return true;
    const request = pending.request;
    const matches = request.kind === 'list' ? 'rows' in answer
      : 'entries' in answer && answer.entries.length === request.ids.length
        && answer.entries.every((entry, index) => entry.id === request.ids[index]);
    if (!matches) return true;
    clearTimeout(pending.timer);
    this.pendingFinished.delete(answer.nonce);
    this.emit({ kind: 'finished-children', answer });
    return true;
  }

  private noteResolveAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'resolve_paths_answer') return false;
    const parsed = parseResolvePathsAnswer(frame.body);
    if (!parsed.ok) return true;
    const answer = parsed.value;
    const pending = this.pendingResolves.take(answer.nonce,
      (p) => 'busy' in answer || answer.results.length === p.count);
    if (!pending) return true;
    this.emit({ kind: 'resolve-paths', modelId: pending.modelId, nonce: answer.nonce, answer });
    return true;
  }

  /** See ConnFiles.sendRead. */
  sendRead(modelId: string, path: string, offset?: number): string | null { return this.files.sendRead(modelId, path, offset); }

  /** See ConnFiles.writeFits. */
  writeFits(p: WritePart): boolean { return this.files.writeFits(p); }

  /** See ConnFiles.sendWritePart. */
  sendWritePart(p: WritePart): string { return this.files.sendWritePart(p); }

  /** See ConnFiles.askFoundTranscript. */
  askFoundTranscript(foundId: string, cursor: FoundCursor): string | null { return this.files.askFoundTranscript(foundId, cursor); }

  /** See ConnFiles.askLaunchModels. */
  askLaunchModels(row: LaunchRow): string | null { return this.files.askLaunchModels(row); }

  /** See ConnFiles.sendPreview. */
  sendPreview(modelId: string, path: string): string { return this.files.sendPreview(modelId, path); }

  /** See ConnFiles.sendOpenApp. */
  sendOpenApp(modelId: string, path: string, screen: string): string { return this.files.sendOpenApp(modelId, path, screen); }

  /** See ConnFiles.sendCloseApp. */
  sendCloseApp(modelId: string, path: string, screen: string): void { this.files.sendCloseApp(modelId, path, screen); }

  /** See ConnDeploy.sendRootResponse. */
  sendRootResponse(command: RootCommand, decision: 'approve' | 'decline', pin?: string): Promise<string | null> { return this.deploy.sendRootResponse(command, decision, pin); }

  /** See ConnDeploy.answerRoot. */
  answerRoot(command: RootCommand, decision: 'approve' | 'decline', pin?: string): Promise<{ nonce: string } | { notSent: 'changed' | 'no-key' | 'wrong-pin' }> { return this.deploy.answerRoot(command, decision, pin); }

  /** See ConnDeploy.sendDeployEnroll. */
  sendDeployEnroll(deployPub: string): string { return this.deploy.sendDeployEnroll(deployPub); }

  /** See ConnDeploy.sendDeployResponse. */
  sendDeployResponse(requestId: string, pin: string): Promise<string | null> { return this.deploy.sendDeployResponse(requestId, pin); }

  /** See ConnLifecycle.sendLaunch. */
  sendLaunch(path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn): string { return this.lifecycle.sendLaunch(path, create, harness, name, coordinator, on); }

  /** See ConnLifecycle.sendResume. */
  sendResume(modelId: string, prompt?: string): string { return this.lifecycle.sendResume(modelId, prompt); }

  /** See ConnLifecycle.sendStop. */
  sendStop(modelId: string): string { return this.lifecycle.sendStop(modelId); }
  /** See ConnLifecycle.sendForget. */
  sendForget(modelId: string): string { return this.lifecycle.sendForget(modelId); }

  /** See ConnLifecycle.sendForgetMany. */
  sendForgetMany(modelIds: readonly string[]): string { return this.lifecycle.sendForgetMany(modelIds); }

  /** See ConnLifecycle.hasPendingForget. */
  hasPendingForget(modelId: string): boolean { return this.lifecycle.hasPendingForget(modelId); }

  /** See ConnLifecycle.sendCancelNative. */
  sendCancelNative(modelId: string, nativeGeneration: number): string | null { return this.lifecycle.sendCancelNative(modelId, nativeGeneration); }

  /** See ConnLifecycle.sendApproval. */
  sendApproval(modelId: string, requestId: string, decision: ApprovalDecision, targetKind?: 'write_grant'): string { return this.lifecycle.sendApproval(modelId, requestId, decision, targetKind); }

  /** Notify is unsigned because it changes only this device's alert
   * preferences, not another device's authority. The daemon identifies
   * the device from Noise rather than caller data. Draw the bell from
   * the returned stored `notify_state` set rather than a tracked nonce.
   * An undelivered change therefore leaves its previous bell state. */
  sendNotify(modelId: string, on: boolean): void {
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'notify', content_type: 'application/json', body: { model_id: modelId, on },
    };
    this.txSend({ op: 'send_frame', frame });
  }

  /** See ConnLifecycle.sendChat. */
  sendChat(modelId: string, text: string, nativeGeneration?: number): string | null { return this.lifecycle.sendChat(modelId, text, nativeGeneration); }

  noteHeartbeat(): void {
    if (this.hbTimer) clearTimeout(this.hbTimer);
    if (this.hbLost) { this.hbLost = false; this.emit({ kind: 'heartbeat-ok' }); }
    this.hbTimer = setTimeout(() => { this.hbLost = true; this.emit({ kind: 'heartbeat-lost' }); }, this.heartbeatTimeoutMs);
  }
  /** Consume generic control refusals before reassembly, cache and model
   * updates because they are direct sequence-zero replies with no log
   * position. A valid nonce ends the corresponding pending request.
   * Malformed refusals settle nothing and leave deadlines active. */
  private noteRequestRefused(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'request_refused') return false;
    const parsed = parseRequestRefused(frame.body);
    if (parsed.ok) this.expireNow(parsed.value.nonce);
    return true;
  }

  /** End only the request owning this nonce using its own deadline
   * outcome. Each family checks local pending identity, so at most one
   * acts. A generic refusal reports that outcome early rather than
   * introducing a second family-specific failure state. */
  private expireNow(nonce: string): boolean {
    return this.lifecycle.expireStop(nonce)
      || this.expireCompact(nonce)
      || this.expireHarnessModel(nonce)
      || this.lifecycle.expireLaunch(nonce)
      || this.lifecycle.expireResume(nonce)
      || this.lifecycle.expireForget(nonce)
      || this.lifecycle.expireForgetMany(nonce)
      || this.lifecycle.expireApproval(nonce)
      || this.lifecycle.expireNativeCancel(nonce)
      || this.expireRevoke(nonce)
      || this.expireFinishedChildren(nonce)
      || this.expireResolvePaths(nonce)
      || this.files.expireRead(nonce)
      || this.files.expireWrite(nonce)
      || this.files.expirePreview(nonce)
      || this.files.expireFoundTranscript(nonce)
      || this.files.expireLaunchModels(nonce)
      || this.files.expireAppOpen(nonce)
      || this.deploy.expireRootResponse(nonce)
      || this.deploy.expireDeployEnroll(nonce);
  }

  // Use these expiry functions for both timers and matching generic
  // refusals. Return false when this family has no pending nonce.

  private expireCompact(nonce: string): boolean {
    const entry = this.pendingCompacts.take(nonce);
    if (!entry) return false;
    this.emit({ kind: 'compact', modelId: entry.modelId, nonce, state: 'unacknowledged' });
    return true;
  }

  private expireHarnessModel(nonce: string): boolean {
    const entry = this.pendingHarnessModels.take(nonce);
    if (!entry) return false;
    this.emit({
      kind: 'harness-model', modelId: entry.modelId, harnessModel: entry.harnessModel, nonce,
      state: 'unacknowledged',
    });
    return true;
  }

  private expireRevoke(nonce: string): boolean {
    const entry = this.pendingRevokes.take(nonce);
    if (!entry) return false;
    this.emit({ kind: 'revoke-unanswered', deviceId: entry.deviceId, nonce });
    return true;
  }

  private expireFinishedChildren(nonce: string): boolean {
    const entry = this.pendingFinished.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingFinished.delete(nonce);
    this.emit({ kind: 'finished-children-unanswered', nonce });
    return true;
  }

  private expireResolvePaths(nonce: string): boolean {
    const entry = this.pendingResolves.take(nonce);
    if (!entry) return false;
    this.emit({ kind: 'resolve-paths-unanswered', modelId: entry.modelId, nonce });
    return true;
  }

  dispose(): void {
    this.disposed = true;
    this.deploy.dispose();
    for (const owner of this.requestLifetimeOwners) owner.cancelAll();
    for (const { timer } of this.pendingFinished.values()) clearTimeout(timer);
    this.pendingFinished.clear();
    this.lifecycle.dispose();
    this.files.dispose();
    if (this.usageTimer) { clearTimeout(this.usageTimer); this.usageTimer = null; }
    this.pendingDictations.clear();
    if (this.hbTimer) clearTimeout(this.hbTimer);
    if (this.reconnectTimer) { clearTimeout(this.reconnectTimer); this.reconnectTimer = null; }
    this.pairingTransport?.close();
    this.pairingTransport = null;
    this.transport?.close();
  }
}
