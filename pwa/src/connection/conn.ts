import { diagnosticsMessage } from '../diagnostics/recorder.js';
import { DIAG_OLDER_SERVER_REFUSAL, type DiagPiece, type LinkEvent } from '../diagnostics/schema.js';
import { XXInitiator, IKInitiator, Session } from '../noise.js';
import { encodeClient, encodeHello, decodeServer, PROTO_V, type Frame, type PairPayload, type PairRequestPayload, type DeviceRow, type UsageLimits, type LaunchModelsAnswer } from '../wire.js';
import { rejoin as rejoinPure, isUnjoinedBody, type Pieces } from './conn-rejoin.js';
import { correlate, PendingRequests } from './conn-correlate.js';
import { type ConnCore } from './conn-core.js';
import { ConnFiles } from './conn-files.js';
import { ConnDeploy } from './conn-deploy.js';
import { ConnLifecycle } from './conn-lifecycle.js';
import { type DeviceKeys, signPop, signedBody, hex } from '../identity.js';
import type { PairingBundle } from '../wire.js';
import type { PairedState } from '../store.js';
import type { RootCommand } from '../model/root.js';
import type { TraceCache } from '../cache.js';
import {
  parseCompactAck, parseHarnessModelAck,
  type FileEntry,
  parseUsageLimits, parseResolvePathsAnswer, type ResolvePathsAnswer,
  parseFinishedChildrenAnswer, type FinishedChildrenAnswer,
  parseDictationReady, parseDictationPartial, parseDictationFinal, parseDictationFailed,
  parseRenameRefused,
  parseRequestRefused,
  type DictationFailureStage, type DictationFailureReason,
} from '../frame-body.js';
import type { ApprovalDecision, Harness, LaunchOn, LaunchRow } from '../views/types.js';
import type { AppRefusal } from '../model/refusals.js';
import type { RefusalReason } from '../model/trace-rows.js';
import { parseDeviceList, parseRevokeAck } from '../model/devices.js';
import { MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES, MAX_RESOLVE_NONCE_BYTES } from '../model/path-links.js';
import type { FoundTranscript } from '../model/types.js';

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
  onClose(cb: (code?: number) => void): void;
  close(): void;
}

export type StopMode = 'interrupt' | 'stop';
/** The result type preserves unknown control-plane outcome strings so the operator can
 * still read a result from a newer server. */
export type StopResult = 'stopped' | 'interrupted' | 'failed' | 'not-found' | string;

type RangeOwner = 'refetch' | 'window';

export type HistoryPage =
  | { kind: 'page'; frames: Frame[]; last?: Frame; correlated: boolean }
  | { kind: 'unanswered' | 'unavailable' | 'cancelled' | 'nonadvancing' };

interface RangeAsk {
  channel: string;
  from: number;
  to: number;
  fromPart: number;
  owner: RangeOwner;
  answered?: (reply: HistoryPage) => void;
  sent?: () => void;
  disconnected?: () => void;
  signal?: AbortSignal;
}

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
  | { kind: 'history-ready'; channel: string }
  | { kind: 'history'; channel: string; frames: Frame[] }
  // An unanswered stop must become a visible unacknowledged outcome
  // rather than a perpetual spinner: termination has not been confirmed.
  | {
      kind: 'stop'; modelId: string; nonce: string; mode: StopMode;
      // `not-sent`: the request never left the phone (no link). Its nonce is
      // local to this attempt, so it has its own dismissal and replaces an
      // older outcome.
      state: 'pending' | 'acknowledged' | 'unacknowledged' | 'not-sent'; result?: StopResult;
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
  | { kind: 'diagnostics-refused' }
  | { kind: 'error'; message: string; about?: 'listing' | 'files' }
  // A listing refusal carries display text and empty entries. Older
  // servers can omit root and occupancy, so the view falls back to one
  // breadcrumb and no occupancy warning.
  | {
      kind: 'listing'; path: string; parent: string | null; root?: string;
      here_sessions?: number;
      entries: { name: string; sessions: number; modified: number }[]; error?: string; reason?: string;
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
      // `not-sent`: as for stop.
      state: 'pending' | 'acknowledged' | 'unacknowledged' | 'not-sent';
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
  | { kind: 'preview-refused'; modelId: string; path: string; reason: string }
  // Missing replies and generic refusals from older servers keep the
  // existing unanswered outcome.
  | { kind: 'preview-unanswered'; modelId: string; path: string }
  // The `started` flag determines whether to reload the app frame.
  // The reply's correlated nonce must match the screen's newest open.
  | {
    kind: 'app-ready'; modelId: string; path: string; nonce: string;
    manifest?: boolean;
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
  // The answer to a decline of a staged deploy; `unanswered` comes from the
  // command timeout.
  | { kind: 'deploy-decline-answer'; requestId: string; result: 'cancelled' | 'refused' | 'unanswered' }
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
  /** Reassemble `channel:seq` parts before cache insertion
   * and view events. Records above the delivery ceiling share a sequence
   * and differ by part. Higher layers must receive whole records only. */
  private pieces: Pieces = new Map();
  private refetches = new Map<string, { seq: number; fromPart: number; active: boolean }[]>();
  private openingFloors = new Map<string, number>();
  private storeFloors = new Map<string, number>();
  private nextRangeId = 1;
  private rangeIdsSupported = false;
  private rangeReplies = new Map<number, RangeAsk>();
  private rangeOnReconnect = new Set<RangeAsk>();
  private windowPieces = new WeakMap<AbortSignal, Pieces>();
  private readonly rangeAnswerTimeoutMs: number;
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
  /** Compactions the server has had no answer on by its deadline, by nonce.
   * The harness can still be compacting, so its late outcome is awaited with
   * no deadline of its own. One per resident: a new request replaces it. */
  private lateCompacts = new Map<string, string>();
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
  /** The transport of the resume handshake in flight, and its number. An
   *  attempt that is no longer the newest neither goes live nor retries. */
  private attempting: Transport | null = null;
  private attemptNo = 0;
  private handshakeTimeoutMs: number;
  private readonly backoffStart = 500;
  private readonly backoffCap = 15000;
  private backoffMs = 500;
  private openedLink = false;
  private readonly diagnosticsLink?: (link: Omit<LinkEvent, 'kind' | 't'>) => void;

  constructor(opts: {
    keys: DeviceKeys; cache: TraceCache; connect: () => Transport;
    diagnosticsLink?: (link: Omit<LinkEvent, 'kind' | 't'>) => void;
    now?: () => number; heartbeatTimeoutMs?: number; handshakeTimeoutMs?: number; stopAckTimeoutMs?: number;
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
    pairCodeWaitMs?: number; rangeAnswerTimeoutMs?: number;
  }) {
    this.rangeAnswerTimeoutMs = opts.rangeAnswerTimeoutMs ?? 10_000;
    this.keys = opts.keys;
    this.cache = opts.cache;
    this.connect = opts.connect;
    this.diagnosticsLink = opts.diagnosticsLink;
    this.now = opts.now ?? (() => Date.now());
    this.heartbeatTimeoutMs = opts.heartbeatTimeoutMs ?? 8000;
    // A phone can hold a socket open with no answer and no close, for
    // example while it brings its network back after a launch. Past this
    // the attempt is given up and retried, rather than showing Connecting
    // for as long as the phone holds it.
    this.handshakeTimeoutMs = opts.handshakeTimeoutMs ?? 10_000;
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
    // missing answers. A specific refusal ends it immediately with its
    // cause; a generic refusal from an older server uses the unanswered
    // outcome. The deadline still covers replies lost in transit.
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

  /** Connect with the stored pairing. Settles once live, or once the first
   *  attempt failed and a retry is scheduled: the app goes on drawing, and
   *  the retries carry on with growing backoff until one goes live. */
  async resume(state: PairedState): Promise<void> {
    this.pairedState = state;
    await this.attempt(state);
  }

  /** Try again at once if not live: give up a handshake in flight and any
   *  backoff wait. For the app's return to the screen, when a phone that
   *  held a socket while away may never answer on it. */
  retryNow(): void {
    if (this.disposed || !this.pairedState || this.transport) return;
    if (this.reconnectTimer) { clearTimeout(this.reconnectTimer); this.reconnectTimer = null; }
    this.backoffMs = this.backoffStart;
    void this.attempt(this.pairedState);
  }

  private attempt(state: PairedState): Promise<void> {
    const no = ++this.attemptNo;
    this.attempting?.close();
    return this.handshake(state, no).catch(() => {
      if (this.disposed || no !== this.attemptNo) return;
      this.backoffMs = Math.min(this.backoffMs * 2, this.backoffCap);
      this.scheduleReconnect();
    });
  }

  private async handshake(state: PairedState, no: number): Promise<void> {
    this.emit({ kind: 'status', state: 'connecting' });
    this.noteDiagnosticLink({ change: 'attempt' });
    const t = this.connect();
    this.attempting = t;
    const hs = new IKInitiator(this.keys.noisePriv, fromHex(state.serverPubHex));
    let established = false;
    let handshakeSent = this.now();
    let handshakeRtt = 0;
    let deadline: ReturnType<typeof setTimeout> | undefined;
    try {
      await new Promise<void>((resolve, reject) => {
        // The first attempt after a return to the app gives up quickly, since a
        // socket the phone held while away rarely answers; the deadline grows
        // with the backoff so a slow network is not cut off at every retry.
        deadline = setTimeout(() => {
          if (no === this.attemptNo) this.noteDiagnosticLink({ change: 'timeout' });
          reject(new Error('no answer to the resume handshake'));
          t.close();
        }, Math.min(this.handshakeTimeoutMs, Math.max(2000, 4 * this.backoffMs)));
        t.onBinary((b) => {
          try {
            if (!established) {
              if (no !== this.attemptNo || this.disposed) throw new Error('a newer attempt replaced this one');
              hs.readMsg2(b);
              this.session = hs.intoSession();
              this.transport = t;
              established = true;
              handshakeRtt = Math.max(0, Math.round(this.now() - handshakeSent));
              resolve();
            } else {
              this.onTransport(b);
            }
          } catch (e) { reject(e as Error); }
        });
        // Reject pre-handshake closure so `scheduleReconnect` doubles backoff
        // and retries while the server remains down. A post-handshake closure
        // starts the reconnect loop instead.
        t.onClose((code) => {
          if (!established) {
            reject(new Error('closed during resume handshake'));
          } else {
            this.noteDiagnosticLink({
              change: 'closed', ...(code !== undefined && code >= 1000 && code <= 4999 ? { code } : {}),
            });
            this.emit({ kind: 'status', state: 'reconnecting' });
            this.scheduleReconnect();
          }
        });
        t.send(encodeHello('resume'));
        handshakeSent = this.now();
        t.send(hs.writeMsg1());
      });
    } finally {
      clearTimeout(deadline);
      if (this.attempting === t) this.attempting = null;
    }
    this.backoffMs = this.backoffStart;
    this.resubscribeAll();
    this.emit({ kind: 'status', state: 'live' });
    this.noteDiagnosticLink({ change: this.openedLink ? 'resumed' : 'opened' });
    this.openedLink = true;
    this.noteDiagnosticLink({ change: 'ack', rtt_ms: handshakeRtt });
  }

  private noteDiagnosticLink(link: Omit<LinkEvent, 'kind' | 't'>): void {
    try { this.diagnosticsLink?.(link); } catch { /* Link handling owns the transport. */ }
  }

  /** Resume trace subscriptions from their cached sequence, not
   * `MAX_SAFE_INTEGER`. The latter yields a complete empty replay, so work
   * produced during an outage can remain undelivered and unmarked if the
   * resident emits no later live frame to expose a missing sequence.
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
    this.rangeReplies.clear();
    this.rangeIdsSupported = false;
    for (const ch of this.subs) {
      if (ch === 'control') this.sendSubscribe(ch, Number.MAX_SAFE_INTEGER);
      else if (ch === 'update') {
        this.cache.reset(ch);
        this.sendSubscribe(ch, 0);
      }
      else if (this.tailOwed.has(ch)) this.sendSubscribe(ch, 0, OPEN_TAIL);
      else this.sendSubscribe(ch, this.cache.lastSeq(ch));
    }
    for (const ask of this.rangeOnReconnect) {
      this.rangeOnReconnect.delete(ask);
      if (ask.answered && !this.sendRange(ask)) ask.answered({ kind: 'unavailable' });
    }
    for (const channel of this.refetches.keys()) this.requestRefetchPage(channel);
  }

  private scheduleReconnect(): void {
    if (this.disposed) return;
    if (this.reconnectTimer) return;
    this.session = null;
    this.transport = null;
    for (const ask of this.rangeReplies.values()) {
      if (ask.answered) {
        ask.disconnected?.();
        this.rangeOnReconnect.add(ask);
      }
    }
    this.rangeReplies.clear();
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      if (this.disposed || !this.pairedState) return;
      void this.attempt(this.pairedState);
    }, this.backoffMs);
  }

  private rejoin(f: Frame): Frame | null {
    const r = rejoinPure(this.pieces, f);
    this.pieces = r.pieces;
    return r.frame;
  }

  private onTransport(b: Uint8Array): void {
    if (this.disposed) return;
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
        if (this.deploy.noteDeclineAnswer(msg.frame)) break;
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
        if (this.tailOwed.has(f.channel)) {
          const first = this.openingFloors.get(f.channel);
          this.openingFloors.set(f.channel, Math.min(first ?? f.seq, f.seq));
        }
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
        this.cache.append(f);
        const refetch = this.refetches.get(f.channel)?.[0];
        if (refetch?.active && refetch.seq === f.seq) {
          this.emit({ kind: 'history', channel: f.channel, frames: [f] });
          if (this.rangeIdsSupported) {
            for (const [rid, ask] of this.rangeReplies) {
              if (ask.channel === f.channel && ask.owner === 'refetch') this.rangeReplies.delete(rid);
            }
            this.advanceRefetch(f.channel, [f]);
            this.requestRefetchPage(f.channel);
          }
        }
        this.emit({ kind: 'frame', frame: f });
        break;
      }
      case 'replay_gap': {
        if (this.tailOwed.has(msg.channel)) {
          this.openingFloors.set(msg.channel, msg.missing_from);
        }
        break;
      }
      // Completion follows all store-tail records and their gap marker,
      // so reconnect may now resume from the cache cursor.
      case 'tail_complete': {
        if (this.tailOwed.delete(msg.channel)) {
          this.storeFloors.set(msg.channel, this.openingFloors.get(msg.channel) ?? (this.cache.lastSeq(msg.channel) + 1));
          this.openingFloors.delete(msg.channel);
          this.emit({ kind: 'history-ready', channel: msg.channel });
        }
        break;
      }
      case 'history': {
        const rid = msg.rid === undefined && !this.rangeIdsSupported
          ? [...this.rangeReplies].find(([, request]) => request.channel === msg.channel)?.[0]
          : msg.rid;
        if (rid === undefined) break;
        const request = this.rangeReplies.get(rid);
        if (!request || request.channel !== msg.channel) break;
        const frames = msg.frames.filter((frame) => frame.channel === request.channel
          && frame.seq >= request.from && frame.seq < request.to
          && (frame.seq !== request.from || (frame.part ?? 0) >= request.fromPart));
        if (request.owner === 'refetch' && frames.length !== msg.frames.length) break;
        this.rangeReplies.delete(rid);
        if (msg.rid !== undefined) this.rangeIdsSupported = true;
        if (request.owner === 'window' && frames.length !== msg.frames.length) {
          request.answered?.({ kind: 'nonadvancing' });
          break;
        }
        if (request.owner !== 'window' || request.answered) {
          const joined: Frame[] = [];
          for (const raw of frames) {
            if (request.signal) {
              const result = rejoinPure(this.windowPieces.get(request.signal) ?? new Map(), raw);
              this.windowPieces.set(request.signal, result.pieces);
              if (result.frame) joined.push(result.frame);
            } else {
              const frame = this.rejoin(raw);
              if (frame) joined.push(frame);
            }
          }
          if (request.owner === 'window') {
            const last = frames.at(-1);
            request.answered?.({ kind: 'page', frames: joined, ...(last ? { last } : {}),
              correlated: msg.rid !== undefined });
          } else {
            this.emit({ kind: 'history', channel: msg.channel, frames: joined });
            this.advanceRefetch(msg.channel, frames);
          }
        }
        this.requestRefetchPage(msg.channel);
        break;
      }
      // Preserve server error text. Command and version refusals explain
      // conditions this client cannot reconstruct, including that its cached
      // version is too old.
      case 'error': {
        this.emit(msg.message === DIAG_OLDER_SERVER_REFUSAL
          ? { kind: 'diagnostics-refused' }
          : { kind: 'error', message: msg.message });
        break;
      }
      // Older apps drop unknown operations. Carry compatibility refusals
      // as `error` so those apps can display them.
      default: break;
    }
  }

  sendDiagnostics(piece: DiagPiece): boolean {
    if (!this.transport || !this.session) return false;
    try {
      this.txSend(diagnosticsMessage(piece, this.now()));
      return true;
    } catch { return false; }
  }

  /** Only processing `tail_complete` confirms the opening tail. One
   * displayed row does not prove all opening history arrived. */
  tailComplete(channel: string): boolean {
    return !this.tailOwed.has(channel);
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
    if (mode === 'from-zero') {
      this.tailOwed.add(channel);
      this.openingFloors.delete(channel);
    }
    // Record subscriptions even while offline so reconnect requests them,
    // including any opening tail still awaiting completion.
    if (!this.transport || !this.session) return;
    // Fetch only the conversation's tail on opening. An overnight session
    // once replayed an eleven-megabyte store record by record. Older
    // history remains fetchable through the store-backed window. Reconnect
    // uses the cached cursor after tail completion, and repeats the opening
    // tail until completion is confirmed.
    this.sendSubscribe(
      channel,
      mode === 'live' ? Number.MAX_SAFE_INTEGER : 0,
      mode === 'from-zero' ? OPEN_TAIL : 0,
    );
  }
  historyBounds(channel: string): { floor: number; newest: number } | undefined {
    const floor = this.storeFloors.get(channel);
    if (floor === undefined || this.tailOwed.has(channel)) return undefined;
    return { floor, newest: this.cache.lastSeq(channel) };
  }

  readHistoryPage(channel: string, from: number, to: number, fromPart: number, signal: AbortSignal): Promise<HistoryPage> {
    if (signal.aborted) return Promise.resolve({ kind: 'cancelled' });
    return new Promise((resolve) => {
      const conn = this;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const ask: RangeAsk = {
        channel, from, to, fromPart, owner: 'window', signal, answered: finish,
        sent: () => { timer = setTimeout(() => finish({ kind: 'unanswered' }), conn.rangeAnswerTimeoutMs); },
        disconnected: clearDeadline,
      };
      function clearDeadline(): void {
        if (timer !== undefined) clearTimeout(timer);
        timer = undefined;
      }
      function abort(): void { finish({ kind: 'cancelled' }); }
      function finish(reply: HistoryPage): void {
        clearDeadline();
        signal.removeEventListener('abort', abort);
        delete ask.answered;
        delete ask.sent;
        delete ask.disconnected;
        delete ask.signal;
        conn.rangeOnReconnect.delete(ask);
        if (conn.rangeIdsSupported) {
          for (const [rid, pending] of conn.rangeReplies) {
            if (pending === ask) conn.rangeReplies.delete(rid);
          }
        }
        resolve(reply);
      }
      signal.addEventListener('abort', abort, { once: true });
      if (!this.sendRange(ask)) finish({ kind: 'unavailable' });
    });
  }

  private canRequestRange(channel: string, owner: RangeOwner): boolean {
    return !this.disposed && this.transport !== null && this.session !== null
      && ![...this.rangeReplies.values()].some((request) => request.channel === channel
        && (!this.rangeIdsSupported || (request.owner === owner && (owner !== 'window' || request.answered))));
  }

  private sendRange(ask: RangeAsk): boolean {
    const { channel, from, to, fromPart, owner } = ask;
    if (!this.canRequestRange(channel, owner)) return false;
    for (const [rid, pending] of this.rangeReplies) {
      if (pending.channel === channel && pending.owner === 'window' && !pending.answered) this.rangeReplies.delete(rid);
    }
    const rid = this.nextRangeId++;
    this.rangeReplies.set(rid, ask);
    ask.sent?.();
    this.txSend({ op: 'range_request', channel, from_seq: from, to_seq: to, from_part: fromPart, rid });
    return true;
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
    const late = this.lateCompacts.get(nonce);
    if (late !== undefined && result !== 'unanswered') this.lateCompacts.delete(nonce);
    const entry = this.pendingCompacts.take(nonce) ?? (late !== undefined ? { modelId: late } : undefined);
    if (!entry) return;
    // No answer yet is not an outcome: the request stays compacting, and the
    // phone's own deadline, already cleared, no longer ends it.
    if (result === 'unanswered') {
      this.lateCompacts.set(nonce, entry.modelId);
      return;
    }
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
    if (!entry) return true;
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

  /** Ask the server to withdraw a staged deploy. Resolves true when sent. */
  sendDeployDecline(requestId: string): Promise<boolean> {
    if (this.disposed) return Promise.resolve(false);
    return this.deploy.sendDeployDecline(requestId);
  }

  /** Fetch one cached unjoined record again, continuing until all its parts
   * arrive. Answers use the usual history event, whose consumer replaces the
   * marker through TraceCache.replace. Repeated calls share the same walk. */
  refetchRecord(channel: string, seq: number): void {
    if (this.disposed || !isUnjoinedBody(this.cache.rangeFromCache(channel, seq, seq)[0]?.body)) return;
    const queue = this.refetches.get(channel) ?? [];
    if (queue.some((request) => request.seq === seq)) return;
    queue.push({ seq, fromPart: 0, active: false });
    this.refetches.set(channel, queue);
    if (queue.length === 1) this.requestRefetchPage(channel);
  }

  private requestRefetchPage(channel: string): void {
    const request = this.refetches.get(channel)?.[0];
    if (!request || this.disposed || !this.canRequestRange(channel, 'refetch')) return;
    if (!request.active) {
      // A fresh fetch must not reuse leftover parts from an older split layout.
      const pieces = new Map(this.pieces);
      pieces.delete(`${channel}:${request.seq}`);
      this.pieces = pieces;
      request.active = true;
    }
    this.sendRange({ channel, from: request.seq, to: request.seq + 1, fromPart: request.fromPart, owner: 'refetch' });
  }

  private advanceRefetch(channel: string, frames: readonly Frame[]): void {
    const queue = this.refetches.get(channel);
    const request = queue?.[0];
    if (!queue || !request) return;
    const last = frames.filter((f) => f.channel === channel && f.seq === request.seq).at(-1);
    // A reply unrelated to this record does not complete or advance its walk.
    if (frames.length > 0 && !last) return;
    if (last?.parts !== undefined && (last.part ?? 0) + 1 < last.parts) {
      const next = (last.part ?? 0) + 1;
      if (next > request.fromPart) {
        request.fromPart = next;
        this.requestRefetchPage(channel);
      }
      return;
    }
    // Empty means unavailable. Keep the marker so a later navigation can try
    // again, without a loop of empty requests or replacing another record.
    queue.shift();
    if (queue.length === 0) this.refetches.delete(channel);
  }

  sendDeployCommit(requestId: string): boolean { return this.deploy.sendDeployCommit(requestId); }

  /** Rename is unsigned because it changes a label, not authority.
   * The server identifies the device from the session, never the body,
   * and returns a listing or `rename_refused`. */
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
    for (const [late, id] of this.lateCompacts) if (id === modelId) this.lateCompacts.delete(late);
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

  sendRead(modelId: string, path: string, offset?: number): string | null { return this.files.sendRead(modelId, path, offset); }

  writeFits(p: WritePart): boolean { return this.files.writeFits(p); }

  sendWritePart(p: WritePart): string { return this.files.sendWritePart(p); }

  askFoundTranscript(foundId: string, cursor: FoundCursor): string | null { return this.files.askFoundTranscript(foundId, cursor); }

  askLaunchModels(row: LaunchRow): string | null { return this.files.askLaunchModels(row); }

  sendPreview(modelId: string, path: string): string { return this.files.sendPreview(modelId, path); }

  sendOpenApp(modelId: string, path: string, screen: string): string { return this.files.sendOpenApp(modelId, path, screen); }

  sendCloseApp(modelId: string, path: string, screen: string): void { this.files.sendCloseApp(modelId, path, screen); }

  sendRootResponse(command: RootCommand, decision: 'approve' | 'decline', pin?: string): Promise<string | null> { return this.deploy.sendRootResponse(command, decision, pin); }

  answerRoot(command: RootCommand, decision: 'approve' | 'decline', pin?: string): Promise<{ nonce: string } | { notSent: 'changed' | 'no-key' | 'wrong-pin' }> { return this.deploy.answerRoot(command, decision, pin); }

  sendDeployEnroll(deployPub: string): string { return this.deploy.sendDeployEnroll(deployPub); }

  sendDeployResponse(requestId: string, pin: string): Promise<string | null> { return this.deploy.sendDeployResponse(requestId, pin); }

  sendLaunch(path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn): string { return this.lifecycle.sendLaunch(path, create, harness, name, coordinator, on); }

  sendResume(modelId: string, prompt?: string): string | null { return this.lifecycle.sendResume(modelId, prompt); }

  sendStop(modelId: string): string { return this.lifecycle.sendStop(modelId); }
  sendForget(modelId: string): string { return this.lifecycle.sendForget(modelId); }

  sendForgetMany(modelIds: readonly string[]): string { return this.lifecycle.sendForgetMany(modelIds); }

  hasPendingForget(modelId: string): boolean { return this.lifecycle.hasPendingForget(modelId); }

  sendCancelNative(modelId: string, nativeGeneration: number): string | null { return this.lifecycle.sendCancelNative(modelId, nativeGeneration); }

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
      || this.deploy.expireDeployDecline(nonce)
      || this.deploy.expireDeployEnroll(nonce);
  }

  // Use these expiry functions for both timers and matching generic
  // refusals.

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
    const pieces = new Map(this.pieces);
    for (const [channel, queue] of this.refetches) {
      for (const request of queue) pieces.delete(`${channel}:${request.seq}`);
    }
    this.pieces = pieces;
    this.refetches.clear();
    for (const ask of [...this.rangeReplies.values(), ...this.rangeOnReconnect]) {
      ask.answered?.({ kind: 'cancelled' });
    }
    this.rangeReplies.clear();
    this.rangeOnReconnect.clear();
    this.deploy.dispose();
    for (const owner of this.requestLifetimeOwners) owner.cancelAll();
    this.lateCompacts.clear();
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
    this.attempting?.close();
    this.transport?.close();
  }
}
