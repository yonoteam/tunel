import { XXInitiator, IKInitiator, Session } from './noise.js';
import { encodeClient, encodeHello, decodeServer, PROTO_V, type Frame, type PairPayload, type PairRequestPayload, type DeviceRow, type UsageLimits, type LaunchModelsAnswer } from './wire.js';
import { rejoin as rejoinPure, type Pieces } from './conn-rejoin.js';
import { nextAsk, advance as advancePure, boundedAsk, type Gap } from './conn-gap.js';
import { correlate, PendingRequests } from './conn-correlate.js';
import { type DeviceKeys, signPop, signedBody, hex } from './identity.js';
import type { PairingBundle } from './wire.js';
import type { PairedState } from './store.js';
import { loadDeployKey } from './store.js';
import { rootCommandOf, sameRootCommand, type RootCommand } from './model/root.js';
import { unwrapDeployKey, deploySign, deployInnerString, rootInnerString } from './deploy-identity.js';
import type { TraceCache } from './cache.js';
import {
  parseAck, parseApprovalAck, parseCompactAck, parseHarnessModelAck, parseListing, parseFileListing, parseFileWindow,
  parseDeployCard, parseDeployFingerprint, parseRootCard, parseRootResult, parsePreviewReady, type FileEntry,
  parseCancelNativeAck, parseForgetManyAck, parseUsageLimits, parseResolvePathsAnswer, type ResolvePathsAnswer,
  parseFinishedChildrenAnswer, type FinishedChildrenAnswer,
  parseDictationReady, parseDictationPartial, parseDictationFinal, parseDictationFailed,
  parseFoundTranscript, parseAppReady, parseAppRefused, parseRenameRefused, parseLaunchModelsAnswer, parseRefused,
  parseRequestRefused,
  type DictationFailureStage, type DictationFailureReason,
} from './frame-body.js';
import type { ApprovalDecision, Harness, LaunchOn, LaunchRow } from './views/types.js';
import type { AppRefusal } from './model/refusals.js';
import { REFUSAL_REASONS, type RefusalReason } from './trace.js';
import { parseDeviceList, parseRevokeAck } from './model/devices.js';
import { MAX_IDS_PER_REQUEST } from './model/bulk-removal.js';
import { MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES, MAX_RESOLVE_NONCE_BYTES } from './model/path-links.js';
import type { FoundTranscript } from './model/types.js';

/** Where a found conversation's ask starts: the end of the transcript
 *  (`undefined`), before a page's `from`, or after a page's `end`. */
export type FoundCursor = { before: number } | { after: number } | undefined;
/** Which of the three an ask was, kept with its pending entry so the answer
 *  is applied by the ask it answers rather than by anything it says. */
export type FoundCursorKind = 'tail' | 'before' | 'after';

/** How long a found conversation's ask waits before it is reported
 *  unanswered. A read's deadline, for a read's reason: one file read on a
 *  worker slot, a capacity refusal answered at once as `busy`, so the only
 *  silence is an answer dropped on the way. */
export const foundTranscriptTimeoutMs = 10000;

/** How long the launch picker waits for one harness row's models before it
 *  treats the list as unreachable. The control plane answers within its own
 *  slowest deadline on that path (a Codex probe, Ollama, the ollama.com
 *  catalogue), so silence past this means the answer was dropped or never
 *  sent, and from the phone that reads the same. A test holds it above those
 *  deadlines, read from the Rust. */
export const launchModelsAnswerTimeoutMs = 15000;

/** How long a code pairing waits for the operator to type the code at the
 *  computer. The server holds the request for as long as the computer's
 *  pairing step is open (`PAIRING_TTL` in `crates/tunneld/src/add_device.rs`)
 *  and answers or hangs up when it ends, so this is only the backstop for a
 *  socket that went quiet without closing. It sits above that step's
 *  lifetime, because a deadline inside it would change the code on the
 *  screen while the operator is typing it. */
export const pairCodeWaitMs = 20 * 60_000;

/** A `pair_request` the server turned away, carrying its word. */
export class PairRefusedError extends Error {
  constructor(readonly reason: string) {
    super(`pairing refused: ${reason}`);
    this.name = 'PairRefusedError';
  }
}

/** How long an `open_app` waits before it is reported unanswered.
 *
 *  The longest wait on this connection, because the most can happen behind
 *  it, all in `tunel-cp`: a stop the phone's earlier Back handed off still
 *  holding the open lock; the previous app stopped, and a unit left on this
 *  app's port stopped too; the new one started (`START_DEADLINE`), waited on
 *  until it listens (`APP_READY_DEADLINE`, plus the last pass's overshoot),
 *  checked beyond loopback (one `APP_PROBE_TIMEOUT`, every address at once)
 *  and at its entry (`MAX_REDIRECTS` + 1 requests); and, if a check fails,
 *  stopped again before the refusal is sent. Each stop may take
 *  `APP_STOP_GRACE` + `STOP_MARGIN` and a `QUERY_DEADLINE` state query. Every
 *  one of those ends in an answer of its own — the control plane refuses
 *  rather than falls silent — so this catches only an answer that was lost,
 *  and it must outlast the worst case or it would report silence over an
 *  answer still on its way. Not counted: the startup sweep after a restart of
 *  `tunel-cp`, and more than one earlier operation queued on the open lock. A
 *  test reads every term from the Rust and holds this above their sum. */
export const appOpenTimeoutMs = 150000;

export interface Transport {
  send(data: Uint8Array | string): void;
  onBinary(cb: (b: Uint8Array) => void): void;
  onText(cb: (t: string) => void): void;
  onClose(cb: () => void): void;
  close(): void;
}

export type StopMode = 'interrupt' | 'stop';
/** What the control plane says it did. Any other string is passed through
 *  rather than mapped to a known one: an outcome the client does not recognise
 *  is still an outcome the user should see. */
export type StopResult = 'stopped' | 'interrupted' | 'failed' | 'not-found' | string;

export type ConnEvent =
  | { kind: 'status'; state: 'connecting' | 'live' | 'reconnecting' | 'unpaired' }
  // What became of a compact this device asked for. `pending` the moment it is
  // sent; then one of the server's five words, or `unacknowledged` if nothing
  // arrives inside this device's own deadline.
  //
  // That deadline has to be longer than the server's, not shorter. The server
  // waits `COMPACT_OUTCOME_DEADLINE` and then *sweeps*, so its own
  // `unanswered` arrives up to one reconcile interval late — a shorter deadline
  // here would produce two outcomes for one tap, in either order.
  | {
      kind: 'compact'; modelId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: string; detail?: string;
    }
  // What became of a model switch this device asked for, on the compact
  // event's own footing: `pending` the moment it is sent, then one of the
  // server's five words, or `unacknowledged` if nothing arrives inside this
  // device's own deadline — which is deliberately longer than the server's,
  // for the reason the compact event above gives.
  //
  // `harnessModel` is the model that was asked for, echoed back because the
  // ack does not carry it: the phone is holding the request the nonce
  // correlates, and the pending arrow has to name what was picked.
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
  // `evicted`: raised because this device's cache dropped records, on a
  // live frame, rather than because the server or a walk reported a span.
  | { kind: 'gap'; channel: string; from: number; to: number; count: number; evicted?: true }
  // The gap is behind us: either every frame of it came back, or the server
  // has no more of it to give. Either way the marker must stop offering to
  // expand something that will not grow.
  | { kind: 'gap-closed'; channel: string }
  | { kind: 'history'; channel: string; frames: Frame[] }
  // What became of a stop this device asked for. `pending` the moment it is
  // sent, then either the control plane's own answer or — if none arrives
  // within the deadline — `unacknowledged`, which is the kill switch failing
  // to report and must be shown as such rather than as a spinner.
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
  // `about` says which screen the message belongs on. A listing the app could
  // not read is about the folder the user just tapped, and `files` is the same
  // thing on the explorer — a read whose answer arrived and would not parse,
  // which is a different outcome from one that never arrived and must not be
  // reported as the deadline's silence. Everything else the server reports — a
  // lagged stream, a refused frame kind, an unsupported version — is on no
  // screen in particular, and captioning it on the browse screen would blame a
  // folder that read perfectly well.
  | { kind: 'error'; message: string; about?: 'listing' | 'files' }
  // A directory listing the server served, or refused. `error` is the sentence
  // to show; `entries` is empty when it is set. `root` and `here_sessions` are
  // optional: a server that predates them simply does not send them, and the
  // view falls back to rendering a single crumb and no occupancy warning.
  | {
      kind: 'listing'; path: string; parent: string | null; root?: string;
      here_sessions?: number;
      entries: { name: string; sessions: number; modified: number }[]; error?: string;
    }
  // What became of a launch this device asked for. Tracked from the moment it
  // is sent, so a launch the server never answers is reported as its own
  // outcome rather than left as a request with no answer.
  | {
      kind: 'launch'; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'started' | 'refused'; modelId?: string; reason?: string;
    }
  // What became of a resume this device asked for. Unlike a launch, the model
  // id names an existing, stopped resident rather than a new one, so it is
  // known before the attempt and rides every state rather than only the ack.
  // `result` is the control plane's own vocabulary, passed through rather
  // than narrowed: an outcome this client does not recognise is still an
  // outcome the user should see.
  | {
      kind: 'resume'; modelId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'resumed' | 'not-found' | 'already-running' | 'starting' | 'handing-off' | 'in-use'
        | 'no-session' | 'unreachable' | 'failed' | string;
    }
  // What became of a forget this device asked for. Same shape as a resume:
  // the model id names an existing resident, known before the attempt, and
  // `result` is the control plane's own word for what happened rather than a
  // narrowed set this client picked in advance — `busy` in particular means
  // the control plane answered with no free worker slot instead of dropping
  // the request, and the phone must show that rather than a generic failure.
  | {
      kind: 'forget'; modelId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'forgotten' | 'not-found' | 'running' | 'starting' | 'handing-off' | 'in-use'
        | 'maybe-in-use' | 'unreachable' | 'busy' | 'failed' | string;
    }
  // One signed request that may retire several independently eligible rows.
  // The ids are captured before sending, so an ack cannot be reinterpreted
  // against a later selection; results preserve the server's order.
  | {
      kind: 'forget-many'; modelIds: readonly string[]; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      results?: readonly { model_id: string; result: string }[];
    }
  // Cooperative cancellation is addressed to one native activation, not to
  // its execution owner. Both identity and generation are required to settle
  // an answer; an old activation's ack cannot finish a newer one.
  | {
      kind: 'native-cancel'; modelId: string; nativeGeneration: number; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged'; result?: string;
    }
  // What became of one approval decision. It carries the request id as well as
  // the nonce because a phone can be holding several cards for one session at
  // once, and the card that has to change is the one the decision answered.
  //
  // `result` is the control plane's own word. Two of them are failures that
  // mean opposite things — `stale` is "there is nothing left to answer", while
  // `undelivered` and `busy` are "still pending, the same tap will try again"
  // — so none of them is narrowed to a boolean here. `resolved` says the
  // request is no longer pending; it is not a receipt from the harness, which
  // may never have been listening.
  | {
      kind: 'approval'; modelId: string; requestId: string; nonce: string;
      state: 'pending' | 'acknowledged' | 'unacknowledged';
      result?: 'resolved' | 'stale' | 'undelivered' | 'busy' | 'invalid' | string;
    }
  // One directory inside one resident's own working directory, as the answer
  // to a `read` this device sent. Not the same event as `listing`, which
  // answers the launch picker and counts residents per directory: this one
  // carries every name and no counts, and it belongs to one session rather
  // than to the browsable tree.
  //
  // `modelId` is the session this device *asked* about, taken from the
  // outstanding read rather than from the body — the control plane leaves the
  // echoed id out where a device sent one too wide to stamp, and an answer
  // with no session on it would be applied to whichever explorer is open.
  //
  // `error` is the server's own sentence and is set instead of entries, for
  // the same reason a `listing`'s is: the app never computes containment, so a
  // refusal is that answer rendered rather than a judgement made here.
  | {
      kind: 'file-listing'; modelId: string; path: string; entries: FileEntry[];
      truncated?: number; error?: string;
    }
  // One window of one file's bytes. The wire's own spelling is kept for
  // `first_line` so nothing is renamed between the payload and the reader that
  // draws it. `refused` is a machine word set instead of `text`, and the
  // sentence a person reads is chosen on the screen rather than here.
  | {
      kind: 'file-window'; modelId: string; path: string;
      total: number; offset: number; length: number; text: string;
      first_line?: number; refused?: string;
    }
  // A read that went out and was never answered. It has its own event because
  // a read's answer can be lost in two ways nothing else on this link can be:
  // it is delivered directly to one device rather than published, so it is not
  // kept for redelivery, and it is offered to a bounded per-device queue that
  // drops rather than blocks. Silence is therefore a real outcome and has to
  // reach the screen — a rail that asked for a window and heard nothing would
  // otherwise sit under a waiting line forever.
  | { kind: 'read-unanswered'; modelId: string; path: string }
  // One page of a found Claude Code conversation, or its refusal, matched to
  // the ask this device sent by nonce. `foundId` and `cursor` are the ask's,
  // never the body's. Direct and `seq: 0`, like a read's answer.
  | { kind: 'found-transcript'; foundId: string; nonce: string; cursor: FoundCursorKind; page: FoundTranscript }
  // A found-conversation ask nobody answered within its deadline, raised once.
  | { kind: 'found-transcript-unanswered'; foundId: string; nonce: string }
  // One harness row's models for the launch picker, matched to the ask by
  // nonce. An answer that would not parse arrives as an unreachable one.
  | { kind: 'launch-models'; nonce: string; answer: LaunchModelsAnswer }
  // A launch-models ask nobody answered within its deadline, raised once.
  | { kind: 'launch-models-unanswered'; nonce: string }
  // The server refused this device's current launch-models ask; `because` is
  // the refusal's own word, for the sentence the landing uses for it.
  | { kind: 'launch-models-refused'; nonce: string; because: string }
  // A read that had queued behind another for the same file has just gone
  // out. Only a queue release raises this — never the read sent directly,
  // and never a supersede — because it is the one dispatch on this path that
  // does not run through the `send-read` effect that ordinarily arms a
  // screen's loading state: `releaseQueuedRead` calls `emitRead` straight,
  // so without an event here the answer that resolves the read in flight
  // clears that state and nothing re-arms it for the window now outstanding
  // behind it.
  | { kind: 'read-queue-released'; modelId: string; path: string; offset?: number }
  // Where a preview this device asked for can be redeemed. `previewKind` is
  // the server's own word for what the file turned out to be — `pdf`, the
  // only kind the parser lets through — spelled apart from this union's own
  // `kind` discriminant because the two answer different questions and one
  // field cannot answer both.
  //
  // Rides the same `Direct`/`seq: 0` path a read's answer does, and nothing
  // stores it for a reason of its own on top of that one: the token is a
  // bearer credential good only inside its window, so a replayed one frames a
  // URL that no longer opens anything.
  | { kind: 'preview-ready'; modelId: string; token: string; previewKind: 'pdf' }
  // A preview that went out and was never answered. It has its own event for
  // a sharper reason than a read's. There is no refusal shape on this wire at
  // all: a server with no preview socket configured, a control plane with no
  // worker slot free, a path the opener will not serve (outside the root, too
  // large, not a regular file) and a descriptor handoff that fails all end the
  // same way — a line in the operator's log on the server, and nothing
  // whatever on the phone. This event is the only thing that separates any of
  // those four from a screen that waits forever, so it must reach the screen
  // as an outcome and not as a silent return to whatever was showing before.
  | { kind: 'preview-unanswered'; modelId: string; path: string }
  // An app this device asked to open is ready to be framed at `origin`.
  // `started` is whether this open started the process, which decides whether
  // the frame loads afresh. `nonce` is the open it answers — the one this
  // connection was waiting on, never a guess — and the model matches it
  // against the screen's newest send.
  | {
    kind: 'app-ready'; modelId: string; path: string; nonce: string;
    name: string; origin: string; started: boolean;
  }
  // The app did not open, in the control plane's own closed vocabulary.
  | {
    kind: 'app-refused'; modelId: string; path: string; nonce: string;
    reason: AppRefusal; detail?: string;
  }
  // The boundary turned the `open_app` away before anything could answer it —
  // a `refused` record naming `open_app`, on `control` or in the session's
  // trace. Nothing else is coming for that open, so its wait ends here.
  | { kind: 'app-refused-boundary'; modelId: string; path: string; nonce: string; reason: RefusalReason }
  // An open that went out and came back with nothing inside `appOpenTimeoutMs`.
  | { kind: 'app-unanswered'; modelId: string; path: string; nonce: string }
  // The updater's own identity, in answer to a `deploy_enroll` this device
  // sent. Rides the same `Direct`/`seq: 0` path a read's answer does, and for
  // the same reason nothing stores it: a fingerprint is a one-off answer to
  // one ceremony, never a fact worth replaying. `nonce` is carried through
  // rather than dropped after correlation, since it is the enroll's own
  // token and a screen showing several ceremonies in flight (there is at most
  // one today) would need it to tell them apart.
  | { kind: 'deploy-fingerprint'; fingerprint: string; nonce: string }
  // The server refused the `deploy_enroll` this device is waiting a
  // fingerprint for. The deadline on that wait is the app's, so this says
  // which ceremony ended and the app gives it that deadline's outcome.
  | { kind: 'deploy-enroll-unanswered'; nonce: string }
  // `tunneld` refused this device's own `root_response` before it reached the
  // updater. The refusal record names no nonce; this device correlates it
  // with the one answer it has outstanding.
  | { kind: 'root-not-sent'; requestId: string; nonce: string }
  // This device's own `root_response` drew neither a result nor a refusal
  // within the approval deadline.
  | { kind: 'root-unanswered'; requestId: string; nonce: string }
  // Every device enrolled on this server, in answer to a `list_devices` this
  // device sent. Rides the same `seq: 0`, never-stored path a read's answer
  // does: a listing of enrolled devices is state this daemon holds rather than
  // a record, so nothing gave it a position and nothing keeps it.
  //
  // The rows are passed through as they arrived. Which one is the phone in the
  // operator's hand, whether a row can be revoked from here, and what to do at
  // the desk when it cannot are all decided on the server, from the Noise
  // session and the registry; this side has nothing to check them against and
  // does not try.
  | { kind: 'devices-listed'; devices: DeviceRow[] }
  // The server refused this device's rename, with its word. A successful
  // rename is answered with the listing and arrives as `devices-listed`.
  | { kind: 'rename-refused'; reason: 'blank' | 'too_long' }
  // What became of a revoke this device asked for. `ok` is the server's own
  // answer and is never inferred: one outcome is "every step ran", and a
  // refusal carries the word — out of the server's closed set, or the root
  // helper's own — that says which step did not.
  | { kind: 'revoke-acked'; deviceId: string; nonce: string; ok: boolean; reason: string | null }
  // A revoke that went out and was never answered. Its own event rather than a
  // refusal, because the two mean opposite things to whoever is holding the
  // phone: a refusal is the server saying it did not act, and silence leaves
  // the operator unable to say whether the device still has access. Asking for
  // the listing again is what settles it, and a screen with neither an outcome
  // nor a spinner would never prompt anyone to.
  | { kind: 'revoke-unanswered'; deviceId: string; nonce: string }
  // How much of each harness's usage limits the account has used, in answer
  // to a `usage_limits` this device sent. Rides the same `seq: 0`,
  // never-stored path a read's answer does: it is an account's state at one
  // moment, answered to the one device that asked. It carries no nonce — the
  // server answers every device waiting on its one check in flight with the
  // same reading — so it is not correlated; any reading is the newest there is.
  | { kind: 'usage-limits'; limits: UsageLimits }
  // A check that went out and came back with nothing inside this device's own
  // deadline.
  | { kind: 'usage-limits-unanswered' };

/** How many records of a conversation opening it brings back.
 *
 *  Enough to be the conversation rather than a fragment of it, and small
 *  enough that a session which has been running all night opens at once.
 *  Everything older is a gap the app already draws and can ask for. */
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
  private resolveAnswerTimeoutMs: number;
  private finishedAnswerTimeoutMs: number;
  private pairCodeWaitMs: number;
  private previewAnswerTimeoutMs: number;
  private appOpenTimeoutMs: number;
  private foundTranscriptTimeoutMs: number;
  private launchModelsAnswerTimeoutMs: number;
  private revokeAckTimeoutMs: number;
  private usageAnswerTimeoutMs: number;
  // The one usage check this device is waiting on. One, not a map: the
  // answer carries no nonce to tell two apart, and a second ask only moves
  // the deadline.
  private usageTimer: ReturnType<typeof setTimeout> | null = null;
  private listeners: ((e: ConnEvent) => void)[] = [];
  private session: Session | null = null;
  private transport: Transport | null = null;
  /** A pairing's socket while its handshake or its wait is in flight, before
   *  it becomes `transport`. Held here so `dispose()` can hang it up: a code
   *  pairing waits on it for as long as the computer's pairing step lasts,
   *  and the server withdraws the request only when the socket closes. */
  private pairingTransport: Transport | null = null;
  private subs = new Set<string>(); // channels we want, resubscribed on reconnect
  // Channels opened with a tail whose answer has not been confirmed whole.
  // Entered by a `'from-zero'` subscribe; left only on that channel's
  // `tail_complete`. See `resubscribeAll` for why nothing else may clear it.
  // A tail `tunneld` declines to relay sends no `tail_complete`, so the
  // channel stays owed and the next link-up asks again; no deadline is kept.
  private tailOwed = new Set<string>();
  // The part of a known gap that is still missing, per channel. A gap is
  // walked in pages: one reply cannot carry an arbitrary span, because the
  // server has to keep each message under what this transport can encrypt.
  // `fromPart` is where inside the first missing sequence the walk resumes —
  // a record too large for one frame arrives as several sharing that
  // sequence, and a page can stop in the middle of one.
  private gaps = new Map<string, Gap>();
  /** Records the cache dropped off a channel's front that the marker does not
   *  count yet: while a walk runs on the channel, or while records are still
   *  held between them and the tracked gap. `settleEvicted` folds them into
   *  the marker as soon as that can be done without counting a held record. */
  private evictedUncounted = new Map<string, { from: number; to: number }>();
  /** Pieces of records still being reassembled, keyed `channel:seq`.
   *
   *  A record above the delivery ceiling arrives as several frames sharing one
   *  sequence, told apart by `part`. Nothing above this method should know
   *  that: gap detection, the cache and every view see whole records only,
   *  which is why the join happens here and not in a view. */
  private pieces: Pieces = new Map();
  private readonly requestLifetimeOwners: { cancelAll(): void }[] = [];

  private registerRequests<K, T>(owner: PendingRequests<K, T>): PendingRequests<K, T> {
    this.requestLifetimeOwners.push(owner);
    return owner;
  }

  // Stops sent from this device that have not been answered yet, by nonce.
  private pendingStops = this.registerRequests(new PendingRequests<string, { modelId: string; mode: StopMode }>());
  private pendingCompacts = this.registerRequests(new PendingRequests<string, { modelId: string }>());
  /** Revokes this device has sent and is still owed an answer for, by nonce.
   *
   *  Keyed and correlated exactly as a stop is: an ack carrying a nonce this
   *  device never sent resolves nothing, so another phone's revoke — or a
   *  replay of one — cannot clear a row that is still waiting on its own
   *  answer. */
  private pendingRevokes = this.registerRequests(new PendingRequests<string, { deviceId: string }>());
  // Model switches sent from this device that have not been answered yet, by
  // nonce. The model asked for is remembered here rather than looked up when
  // the ack lands: the ack names only the resident and the nonce, and the
  // pending arrow has to say what was picked.
  private pendingHarnessModels =
    this.registerRequests(new PendingRequests<string, { modelId: string; harnessModel: string }>());
  // The browse this device is waiting for, by nonce — at most one, because the
  // browse screen shows one directory and a second tap is a decision to look
  // somewhere else. A superseded browse is therefore not merely un-awaited but
  // unanswerable: its listing arrives with a nonce no longer here and is
  // dropped, rather than repainting the folder the operator has already left.
  private pendingBrowse = new Map<string, true>();
  // The read this device is waiting for, by nonce — at most one, superseding,
  // for `pendingBrowse`'s reason: the explorer shows one directory or one
  // window of one file, and a second tap is a decision to look somewhere else.
  // Unlike a browse it carries a deadline, so superseding has to clear the
  // timer it replaces as well as the entry: a deadline left running would put
  // "that read was never answered" over a screen that has since been answered.
  //
  // That still holds across files — a tap on a different (model, path) drops
  // whatever was in flight, `queuedRead` below included. It is `sendRead`'s
  // own comment that explains the one case this no longer covers: the next
  // window of the file already outstanding.
  private pendingReads = new Map<string, { modelId: string; path: string; timer: ReturnType<typeof setTimeout> }>();
  private pendingResolves = this.registerRequests(new PendingRequests<string, { modelId: string; count: number }>());
  private pendingFinished = new Map<string, {
    request: Extract<ConnEvent, { kind: 'finished-children-started' }>['request'];
    timer: ReturnType<typeof setTimeout>;
  }>();
  // The next window asked for while a read for the *same* (model, path) is
  // still outstanding. One deep, and the newest replaces whatever was
  // waiting — the reader that keeps asking wants the window it just dragged
  // to, not every window it passed on the way. Released by `noteReadAnswer`
  // once the in-flight read is answered, and dropped rather than sent if that
  // read's own deadline fires first: a follow-up sent the moment the server
  // has gone silent would re-arm a spinner over a screen already told the
  // read failed.
  private queuedRead: { modelId: string; path: string; offset?: number } | null = null;
  // The found-conversation ask this device is waiting on, by nonce — at most
  // one, superseding: one screen shows one found conversation and asks one
  // thing at a time, and a new ask (a reset to the end, another row) means the
  // old answer is no longer wanted. Superseding clears the old deadline too,
  // `pendingReads`' reason.
  // The launch-models ask this device is waiting on, by nonce: at most one,
  // as a found page's. A second ask is the operator choosing a row again, and
  // only the newest answer is the list on screen.
  private pendingLaunchModels = new Map<string, { timer: ReturnType<typeof setTimeout> }>();
  private pendingFound = new Map<string, { foundId: string; cursor: FoundCursorKind; timer: ReturnType<typeof setTimeout> }>();
  // The preview this device is waiting for, by nonce — at most one,
  // superseding, `pendingBrowse`'s reason: the screen frames one preview and a
  // second tap is a decision to look at something else. Superseding clears the
  // timer it replaces as well as the entry, `pendingReads`' reason: a deadline
  // left running would announce that a preview was never answered over a
  // screen showing a different preview that was. Nothing queues behind it,
  // unlike a read — a preview is one whole thing rather than one window of
  // several, so there is no next piece of it to hold back.
  private pendingPreviews = new Map<string, { modelId: string; path: string; timer: ReturnType<typeof setTimeout> }>();
  // The app open this device is waiting for, by nonce — at most one,
  // superseding, for `pendingPreviews`' reason: one app screen is shown at a
  // time, and a reopen of it replaces the open before it.
  private pendingApps = new Map<string, { modelId: string; path: string; timer: ReturnType<typeof setTimeout> }>();
  // Launches sent from this device that have not been answered yet, by nonce.
  private pendingLaunches = this.registerRequests(new PendingRequests<string, true>());
  // Resumes sent from this device that have not been answered yet, by nonce.
  private pendingResumes = this.registerRequests(new PendingRequests<string, { modelId: string }>());
  // Forgets sent from this device that have not been answered yet, by nonce.
  private pendingForgets = this.registerRequests(new PendingRequests<string, { modelId: string }>());
  // Keyed by the nonce of the batch on the wire. A removal larger than one
  // request travels as several, one after another, under the nonce of the
  // first: `operation` is that nonce and every id it names, `batch` the ids
  // this request carries, `next` the batches still to send, and `results`
  // what earlier batches answered.
  private pendingForgetMany = new Map<string, {
    modelIds: readonly string[]; timer: ReturnType<typeof setTimeout>;
    operation: { readonly nonce: string; readonly modelIds: readonly string[] };
    next: readonly (readonly string[])[];
    results: readonly { model_id: string; result: string }[];
  }>();
  /** Separate removals share one wire lane. A header removal queued behind a
   * landing removal cannot place its first batch between that removal's
   * batches, while each operation still reports pending immediately. */
  private forgetManyQueue: Array<{
    readonly nonce: string; readonly modelIds: readonly string[];
    readonly batches: readonly (readonly string[])[];
  }> = [];
  private pendingNativeCancels = this.registerRequests(new PendingRequests<string, {
    modelId: string; nativeGeneration: number;
  }>());
  // Approval decisions sent from this device that have not been answered yet,
  // by nonce. The request id rides along because the ack has to be routed back
  // to one card among several.
  private pendingApprovals = this.registerRequests(new PendingRequests<string, { modelId: string; requestId: string }>());
  // Direct results carry no device identity and are useful only if this app
  // established their exact resident/request pair locally. Bounded by the
  // server's active-capability ceiling; a fifth local recording is refused.
  private pendingDictations = new Set<string>();
  // The `deploy_enroll` this device is waiting a fingerprint for, by nonce —
  // at most one, `pendingBrowse`'s reason: a second enroll tap is a decision
  // to start a fresh ceremony, and the fingerprint answering the first one
  // would otherwise be shown for a ceremony the operator has already left. No
  // deadline, unlike a read: an unanswered enroll simply leaves the ceremony
  // screen showing nothing, which is a state that screen already has to
  // handle before any enroll is sent at all.
  private pendingDeployEnrolls = new Map<string, true>();
  // The most recently observed `deploy_card`'s own identifying facts — never
  // anything else about it, and never a value this device computed. Held so
  // `sendDeployResponse` signs exactly what the card itself said rather than
  // trusting a caller to pass the hash and serial back correctly; overwritten
  // wholesale by each new card, the same "only the newest stays answerable"
  // rule a browse or a read supersedes under.
  private currentDeployCard: { requestId: string; bundleSha256: string; serial: number } | null = null;
  // The most recently observed `root_card`, exactly as it arrived: the
  // command and folder the card on screen was drawn from. `sendRootResponse`
  // signs these, never a caller's copy and never the escaped text the card
  // shows, on `currentDeployCard`'s footing.
  private currentRootCard: RootCommand | null = null;
  // A request id that arrived twice with different contents. Nothing under it
  // is ever held or signed again.
  private distrustedRootId: string | null = null;
  // This device's own `root_response` that has gone out and has no result yet.
  // A refusal of it by `tunneld` names no nonce, so this is what correlates
  // one: there is at most one, as there is at most one root card.
  private pendingRootResponse: { requestId: string; nonce: string } | null = null;
  // The deadline on `pendingRootResponse`: `approvalAckTimeoutMs`, the one an
  // approval card's answer already waits under.
  private rootResponseTimer: ReturnType<typeof setTimeout> | null = null;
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
    readAnswerTimeoutMs?: number; resolveAnswerTimeoutMs?: number; finishedAnswerTimeoutMs?: number;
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
    // Longer than the server's own budget for answering a stop: it confirms
    // the resident is gone before acking (a couple of seconds), and an
    // interrupt then relaunches the session, which it allows ten more for. A
    // shorter deadline here would report the kill switch down while the kill
    // was still being carried out.
    this.stopAckTimeoutMs = opts.stopAckTimeoutMs ?? 20000;
    // Four minutes: the server's own three-minute deadline plus its reconcile
    // interval plus slack, so the server always speaks first and this is only
    // ever reached when the link itself is gone.
    this.compactAckTimeoutMs = opts.compactAckTimeoutMs ?? 240000;
    // Four minutes, and the same pair the compact path uses: the server waits
    // `SET_HARNESS_MODEL_DEADLINE` (three minutes) and then sweeps, so its own
    // `unanswered` can arrive up to a reconcile interval after that. A shorter
    // deadline here would give one tap two outcomes, in either order.
    this.harnessModelAckTimeoutMs = opts.harnessModelAckTimeoutMs ?? 240000;
    // Longer than a stop's: starting a resident means a systemd unit coming up
    // and a harness process starting before the control plane can answer, where
    // a stop only has to confirm a kill.
    this.launchAckTimeoutMs = opts.launchAckTimeoutMs ?? 30000;
    // Shorter than a stop's, because far less has to happen: the control plane
    // takes the request out of its pending set, writes one trace record and
    // one line to the resident's shim. Nothing is started and nothing is
    // killed. The deadline exists at all because a payload signed for some
    // other action is answered with nothing — silence is a real outcome here,
    // and it must not read as a decision still in flight forever.
    this.approvalAckTimeoutMs = opts.approvalAckTimeoutMs ?? 15000;
    // The same fifteen seconds an approval gets, and for a related reason: the
    // server answers a revoke inline on this very connection, and the one step
    // that can take real time — asking the root helper to remove the tunnel
    // peer — is bounded by the helper deadline the daemon holds. So an answer
    // is either quick or it is not coming, and the operator is watching a row
    // they have just slid.
    this.revokeAckTimeoutMs = opts.revokeAckTimeoutMs ?? 15000;
    // Twice the server's own deadline. The control plane gives each harness
    // ten seconds (`usage::DEADLINE_MS`), the two concurrently, and then
    // answers with a sentence for whichever did not — so a check that is
    // going to be answered at all is answered in a little over ten seconds,
    // process start and kill included. Equal to it, an answer that came on
    // time could lose the race to this timer and the screen would say nothing
    // came back while a reading was in flight; the doubled margin is the room
    // for a slow start and the link.
    this.usageAnswerTimeoutMs = opts.usageAnswerTimeoutMs ?? 20000;
    // The shortest deadline here, because the least has to happen: one
    // filesystem read on a worker slot, answered directly rather than through
    // the store, and answered *immediately* when the server has no slot free —
    // a capacity refusal is a frame, not a silence. Nothing on this path waits
    // on a process starting or a resident dying, so the only way a read
    // produces nothing is that the answer was dropped, and the operator is
    // holding a rail while it happens.
    this.readAnswerTimeoutMs = opts.readAnswerTimeoutMs ?? 10000;
    // Like read, a direct answer can be dropped rather than stored. Loaded
    // resolver walk measurements fit below a third of this deadline.
    this.resolveAnswerTimeoutMs = opts.resolveAnswerTimeoutMs ?? 10000;
    // A bounded registry read answered directly and never replayed. The
    // registry path has no capacity/busy arm, so silence is retired locally
    // instead of leaving the count row waiting forever.
    this.finishedAnswerTimeoutMs = opts.finishedAnswerTimeoutMs ?? 10000;
    this.pairCodeWaitMs = opts.pairCodeWaitMs ?? pairCodeWaitMs;
    // A read's deadline, for a read's reason: the work behind it is one open
    // on a worker slot plus a descriptor handed across a local socket, and
    // nothing on that path waits for a process to start or a resident to die.
    // What it carries is heavier than a read's, though. A read's refusals come
    // back as frames — a capacity refusal is answered immediately, an
    // unreadable file comes back as a window saying so — and this deadline
    // catches only a dropped answer. A preview has no refusal shape on the
    // wire at all, so every way one can fail arrives here as silence, and
    // lengthening this only makes the operator wait longer for an answer that
    // is never coming.
    this.previewAnswerTimeoutMs = opts.previewAnswerTimeoutMs ?? 10000;
    this.foundTranscriptTimeoutMs = opts.foundTranscriptTimeoutMs ?? foundTranscriptTimeoutMs;
    this.launchModelsAnswerTimeoutMs = opts.launchModelsAnswerTimeoutMs ?? launchModelsAnswerTimeoutMs;
    this.appOpenTimeoutMs = opts.appOpenTimeoutMs ?? appOpenTimeoutMs;
  }

  on(cb: (e: ConnEvent) => void): void { this.listeners.push(cb); }
  private emit(e: ConnEvent): void { for (const l of this.listeners) l(e); }

  /** Pairs with a token the computer printed, under the name the operator
   *  typed. `name` defaults only for callers that type none: the test stacks
   *  and a `#pair=` link, which carries no name of its own. */
  async pair(bundle: PairingBundle, name = 'iphone'): Promise<PairedState> {
    // The greeting names the schema this app speaks. A server whose own is
    // newer refuses here, with a sentence written for the operator, and the
    // rejection carries it to the pairing screen unchanged — a phone
    // pairing fresh from a stale cached bundle is a real state, and it must
    // be told what is wrong rather than fail on its first frame.
    return this.pairOver(bundle.server_pub_hex, bundle.ws_url, 'pair',
      (pop): PairPayload => ({ token: bundle.token, name, sign_pub: this.keys.deviceId, pop }));
  }

  /** Pairs by a six-digit code the operator types at the computer.
   *
   *  `serverPubHex` is the key `/server-key` answered, pinned exactly as a
   *  pasted bundle's `server_pub_hex` is: a responder holding any other key is
   *  refused before message 3, so neither the code nor the proof of
   *  possession reaches it. After message 3 the phone sends nothing at all:
   *  the server holds the socket open while the operator types, and anything
   *  sent on it would step the Noise counters out of line with the answer.
   *
   *  `onSent` is called once message 3, the request itself, has gone out.
   *
   *  Settles with the paired state, or rejects with a `PairRefusedError`
   *  naming the server's word, or with an ordinary error for a dropped
   *  socket, a key mismatch, or a wait past `pairCodeWaitMs`. */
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
      // Every way a pairing ends short of `paired` hangs up its socket, so a
      // server holding a code request lets it go.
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
      // A single onClose distinguishes a pre-handshake close (server still
      // down mid-reconnect: the promise MUST reject so scheduleReconnect()'s
      // .catch() doubles the backoff and retries) from a live-session close
      // (drop after we were established: kick off the reconnect loop).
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
    this.backoffMs = this.backoffStart; // a successful (re)connect resets the backoff
    this.emit({ kind: 'status', state: 'live' });
    this.resubscribeAll();
  }

  /** Asks again for every channel this device wants, once the link is back.
   *
   *  A conversation resumes; the control channel lands at "now".
   *
   *  Asking for MAX_SAFE_INTEGER means "everything from here", which the
   *  server reads as nothing missing — `replay_from` returns a *complete*
   *  empty replay rather than a gap — and this app's own gap detection only
   *  runs when the next live frame arrives to be compared against the cache.
   *  A resident that falls quiet after an outage therefore leaves its work
   *  undelivered and unannounced, which is the one failure this whole
   *  channel exists to make impossible.
   *
   *  `control` is excluded deliberately, and not for symmetry: every frame
   *  published is appended to the store, heartbeats included, so its log
   *  grows by thousands of records a day. Resuming it would put the phone
   *  through that backlog a page at a time on a link that has just come
   *  back. The cost of the exclusion is that an ack arriving during an
   *  outage is still lost.
   *
   *  A channel whose opening tail never completed is re-asked *with* its
   *  tail. A resume without one is answered from `tunneld`'s in-memory ring,
   *  and that ring is empty after every deploy, so a conversation opened while
   *  the link was down — or whose tail was cut off by the drop — would ask the
   *  one place that holds nothing and draw an empty history. Only
   *  `tail_complete` says the store's answer arrived whole: a live frame or a
   *  gap marker can reach the phone ahead of the tail's records, so neither
   *  is evidence that the tail landed.
   *
   *  `update` is asked for from 0, with its cache emptied first. It lives
   *  only in `tunneld`'s ring, and a deploy restarts `tunneld`, whose ring
   *  then numbers the channel from 1 again: resuming from the old high-water
   *  mark would ask a ring holding seq 1 for everything after seq 7, and the
   *  updater's "awaiting" state — what a device open through the restart
   *  needs to confirm the new build — would never arrive. Asking from 0 on a
   *  reconnect to the *same* `tunneld` replays a few records the app already
   *  holds; the deploy model takes a repeat as the same state. */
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
      // A page asked for on the connection that just went is answered to that
      // connection and nowhere else, so a walk in flight is asked again here.
      // Without this the walk waited for ever: the tap that started it showed
      // nothing and the marker never moved, until a second tap.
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

  /** The whole record, once every piece of it is here; otherwise null. */
  private rejoin(f: Frame): Frame | null {
    const r = rejoinPure(this.pieces, f);
    this.pieces = r.pieces;
    return r.frame;
  }

  private onTransport(b: Uint8Array): void {
    const msg = decodeServer(this.session!.decrypt(b));
    switch (msg.op) {
      case 'frame': {
        // A read's answer is handled and returned **above** everything below —
        // the rejoin, the gap check, the cache and the frame event. It reaches
        // this device by the direct route rather than by being published, so
        // nothing stored it and it carries `seq: 0` on `control`: a position
        // no log gave it. Every step below reads a sequence. A scrub of one
        // file would otherwise put a page per drag into the control channel's
        // ring — which evicts from the front, so the acks and snapshots that
        // channel exists for are what leave to make room — and each page would
        // be measured for novelty and completeness against sequences it has
        // nothing to do with.
        //
        // Above the rejoin as well, and deliberately: a read answer is never
        // split. The reader cuts a window to fit one frame before it is sent,
        // so a `part` on one of these would be a shape this app has no contract
        // for, and holding it in `pieces` to wait for siblings that do not
        // exist would lose it in silence.
        if (this.noteReadAnswer(msg.frame)) break;
        // Finished-row pages and by-id reads are direct, unsequenced state in
        // exactly the same class as a file read.
        if (this.noteFinishedChildrenAnswer(msg.frame)) break;
        // Direct, seq: 0, never stored or split, just as a read's answer.
        if (this.noteResolveAnswer(msg.frame)) break;
        // A found conversation's page travels the identical `Direct`/`seq: 0`
        // path, for the identical reasons: never stored, never split, and a
        // page of somebody's conversation is not a record of the control
        // channel.
        if (this.noteFoundTranscript(msg.frame)) break;
        // A harness row's model list travels the identical `Direct`/`seq: 0`
        // path, for the identical reasons: answered to this device alone,
        // never stored, never split.
        if (this.noteLaunchModels(msg.frame)) break;
        // A `preview_ready` travels the identical `Direct`/`seq: 0` path and
        // is handled here for the identical reasons — no sequence any step
        // below could compare against, and never split, since what it carries
        // is a token rather than the file.
        if (this.notePreviewAnswer(msg.frame)) break;
        // An app's answer travels that identical path, for the identical
        // reasons: answered to this device alone, never stored, `seq: 0`.
        if (this.noteAppAnswer(msg.frame)) break;
        // A `deploy_fingerprint` answer travels the identical `Direct`/
        // `seq: 0` path a read's answer does, above the rejoin for the same
        // reason: nothing stored it, so it carries no sequence any step below
        // could compare against, and every `seq: 0` after the first would
        // otherwise be read as a repeat of it and dropped before this app
        // ever sees it — see `noteFingerprintAnswer`'s own doc comment.
        if (this.noteFingerprintAnswer(msg.frame)) break;
        // A `device_list` and a `revoke_ack` travel that identical path, and
        // the daemon that composes them says so: neither is ever published,
        // because a listing of enrolled devices is state rather than a record
        // and an ack is addressed to the one connection that asked. Both carry
        // `seq: 0` on `control`, so every step below — novelty, gap detection,
        // the cache — would be comparing them against sequences they have
        // nothing to do with, and the second of them would be read as a repeat
        // of the first and dropped before this app ever saw it.
        if (this.noteDeviceList(msg.frame)) break;
        if (this.noteRevokeAck(msg.frame)) break;
        if (this.noteRenameRefused(msg.frame)) break;
        // A `usage_limits` answer travels that identical path, for the same
        // reasons: answered to this device alone, never stored, `seq: 0`.
        if (this.noteUsageLimits(msg.frame)) break;
        if (this.noteDictationResult(msg.frame)) break;
        // A `root_result` sent to this device alone (no updater is set up, so
        // `tunneld` answers the approval itself) carries `seq: 0` on `update`,
        // the same position no log gave it as the answers above.
        if (this.noteDirectRootResult(msg.frame)) break;
        // A `request_refused` travels the identical `Direct`/`seq: 0` path,
        // answered to this device alone and never stored, so it stops here
        // for the same reasons. It ends whichever request holds its nonce.
        if (this.noteRequestRefused(msg.frame)) break;
        const joined = this.rejoin(msg.frame);
        if (!joined) break;
        const f = joined;
        if (f.channel === 'control' && f.type === 'heartbeat') this.noteHeartbeat();
        this.noteAppBoundary(f);
        if (f.channel === 'control' && f.type === 'stop_ack') this.noteStopAck(f);
        if (f.channel === 'control' && f.type === 'compact_ack') this.noteCompactAck(f);
        if (f.channel === 'control' && f.type === 'harness_model_ack') this.noteHarnessModelAck(f);
        if (f.channel === 'control' && f.type === 'listing') this.noteListing(f);
        if (f.channel === 'control' && f.type === 'launch_ack') this.noteLaunchAck(f);
        if (f.channel === 'control' && f.type === 'resume_ack') this.noteResumeAck(f);
        if (f.channel === 'control' && f.type === 'forget_ack') this.noteForgetAck(f);
        if (f.channel === 'control' && f.type === 'forget_many_ack') this.noteForgetManyAck(f);
        if (f.channel === 'control' && f.type === 'cancel_native_ack') this.noteCancelNativeAck(f);
        if (f.channel === 'control' && f.type === 'approval_ack') this.noteApprovalAck(f);
        if (f.channel === 'update' && f.type === 'deploy_card') this.noteDeployCard(f);
        if (f.channel === 'update' && f.type === 'root_card') this.noteRootCard(f);
        if (f.channel === 'update' && f.type === 'root_result') this.noteRootResult(f);
        this.noteRootRefusal(f);
        this.noteLaunchModelsRefusal(f);
        // gap detection: first live frame after our last-seen
        const gap = this.cache.gapBefore(f.channel, f.seq);
        // A live frame revealing a span this device does not hold says nothing
        // about whether a walk is running, so the walk's flag is carried over
        // rather than reset. Opening a long session is exactly when both
        // happen at once: the truncation marker draws the control before the
        // tail's own records have landed, so a tap starts a walk and the first
        // tail record then arrives as a live frame past a cursor still at
        // zero. Announcing that as an idle gap makes the walk's own next page
        // read as somebody else's delivery, and "Load all" stops dead after
        // one page with the marker unchanged.
        // Two further pieces of the walk's state survive the same way, and for
        // the same reason: a live frame is evidence about what is missing, not
        // about how far a walk has got. `rest` is what a bounded ask set aside
        // — lose it and the walk finishes believing it drained everything, so
        // the marker vanishes with the older span still missing and nothing on
        // screen admitting it. `fromPart` is the other half of a cursor that is
        // `(seq, part)` rather than a sequence, so resetting it steps a resumed
        // ask back to the first piece of a record whose later pieces are
        // already held, leaving that record permanently half-fetched. It is
        // only meaningful while `from` is unchanged; a span that now starts
        // somewhere else has no part to be partway through.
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
      // The gap marker and every record of a store-served tail have gone
      // ahead of this, so the channel's opening history is held and a
      // reconnect may resume it from its cursor.
      case 'tail_complete': this.tailOwed.delete(msg.channel); break;
      case 'history': {
        // Rejoined below gap detection, same as the live arm: a page can stop
        // mid-record, and an incomplete set is kept in `pieces` rather than
        // emitted — the rest arrives on a later page or a later reconnect,
        // whichever comes first, because the buffer outlives both.
        const joined: Frame[] = [];
        for (const raw of msg.frames) {
          const j = this.rejoin(raw);
          if (j) joined.push(j);
        }
        // Emitted before the walk continues, so whoever is caching these
        // frames has them before the next page is asked for.
        this.emit({ kind: 'history', channel: msg.channel, frames: joined });
        this.advanceGap(msg.channel, msg.frames);
        break;
      }
      // The server's own sentence, passed through untouched. Two of them are
      // written for the operator rather than for a log — a refused command,
      // and the version refusal that answers a greeting from an app the server
      // will no longer talk to — and neither can be reconstructed here: this
      // side does not know the server's version and does not know it is old.
      // Rewriting or summarising one loses the only account of it there is.
      case 'error': this.emit({ kind: 'error', message: msg.message }); break;
      // Anything else is dropped in silence, which is what makes the refusal
      // above ride `error` rather than an op of its own: an app old enough to
      // need telling is old enough not to know a new op exists.
      default: break;
    }
  }

  /** Records a missing span and tells the view how much of it is missing.
   *
   *  `fromPart` is where inside `from` the walk resumes — 0 unless a previous
   *  page stopped in the middle of a record that spans this sequence.
   *
   *  `walking` says whether a walk this client asked for is in flight over the
   *  span being recorded, and the default is the safe half of the answer: a
   *  gap that has only come to light is not being walked and must wait to be
   *  tapped. Every caller that knows better says so, and two of them do.
   *  `advanceGap` announces an unbounded walk's successor span through here on
   *  every page, and that one *is* being walked; announcing it as idle would
   *  make the next reply look like somebody else's and stop the walk after one
   *  server page. Live-frame gap detection carries over whatever the channel
   *  was already doing, because a frame arriving is not an answer about a walk
   *  either way.
   *
   *  The default stands for the truncation marker that answers a subscribe.
   *  That one is a fresh open or a reconnect, and a reconnect has taken the
   *  socket — and with it any range request whose reply is still out — so
   *  there is no walk left for it to be part of.
   *
   *  `rest` is what a bounded ask deliberately left behind, and it is passed
   *  rather than inferred. The three callers disagree about it for reasons
   *  that are not guessable from inside here: a server-announced gap and a
   *  bounded walk's own successor span each *replace* whatever was set aside,
   *  while live-frame detection must carry the existing one across untouched.
   *  Defaulting it to "keep what was there" would silently resurrect a
   *  discharged remainder on the two callers that mean to clear it. */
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
    // A gap replaced by anything but a walk may now sit next to what the cache
    // dropped, so what is still uncounted is tried against it.
    if (!walking) this.settleEvicted(channel);
  }

  /**
   * Asks for the outstanding gap on `channel`, or for the newest `limit`
   * records of it.
   *
   * Without a limit the whole gap is walked: the server answers with as much
   * of it as one message can carry and the walk continues from where that
   * reply stopped, so the client never has to guess the server's page size.
   *
   * With one, only the newest `limit` sequences are walked and everything
   * older is announced again as a smaller gap once they are here. The newest
   * end rather than the oldest, because that is the end the reader is at: the
   * marker sits immediately above the records already on screen, so "a bit
   * more" means the records that come just before them. Without the bound a
   * single tap pulls an entire conversation — thousands of records — through
   * the tunnel.
   *
   * Either way this is a fresh decision about everything still missing,
   * including whatever an earlier bounded ask set aside. Continuing a walk
   * already in flight is `advanceGap`'s job and does not come through here.
   */
  expandGap(channel: string, limit?: number): void {
    const g = this.gaps.get(channel);
    if (!g) return;
    this.gaps.set(channel, boundedAsk(g, limit));
    this.requestGapPage(channel);
  }

  /** Whether a walk this device started is still running on `channel`. A
   *  `gap` event raised while one is runs is the walk reporting progress; one
   *  raised when none is says the walk has ended and what is still missing. */
  isWalking(channel: string): boolean {
    return this.gaps.get(channel)?.walking === true;
  }

  /** Whether the channel's opening tail has arrived whole: its `tail_complete`
   *  has been processed. A drawn row is not evidence of that. */
  tailComplete(channel: string): boolean {
    return !this.tailOwed.has(channel);
  }

  /** Asks for what is left of the span currently being walked. */
  private requestGapPage(channel: string): void {
    const g = this.gaps.get(channel);
    if (!g) return;
    const ask = nextAsk(g);
    this.requestRange(channel, ask.from, ask.to, ask.fromPart);
  }

  /**
   * Moves the walk past what a history reply brought back, and either asks for
   * the next page, hands the marker back what a bounded ask set aside, or
   * declares the gap closed.
   *
   * A reply that brings nothing back — or nothing at or above what was asked
   * for — ends the walk rather than being retried: the frames are not on the
   * server, and asking again would produce the same empty answer forever.
   */
  private advanceGap(channel: string, frames: Frame[]): void {
    const g = this.gaps.get(channel);
    // A reply on a channel whose gap is only *announced* is not this walk's
    // next page — nothing on this screen asked for one. The direct channel is
    // keyed by device rather than by view, so a reply to a walk an earlier
    // instance of the app started arrives here long after the screen that
    // asked for it is gone. Advancing on it walks the whole span, closes the
    // marker and hands the reader a conversation nobody asked for.
    if (!g || !g.walking) return;
    const r = advancePure(g, frames);
    if (r.gap) {
      // A bounded walk sets its successor gap silently and only reveals it
      // once the walk itself finishes; an unbounded one (and a bounded one
      // running out) announces immediately, through the same path a fresh
      // gap uses — carrying the walk flag, because the walk is still running.
      if (r.announce) this.noteGap(channel, r.gap.from, r.gap.to, r.gap.fromPart, r.gap.walking);
      else this.gaps.set(channel, r.gap);
      this.requestGapPage(channel);
      return;
    }
    this.endWalk(channel, r.rest);
  }

  /** Ends the walk in flight. What a bounded ask set aside becomes the marker
   *  again, so the reader is told what is still there and can ask for it;
   *  otherwise there is nothing left to offer and the marker goes. */
  private endWalk(channel: string, rest: Gap['rest']): void {
    // What the cache dropped while the walk ran is missing again, and the
    // marker this walk leaves behind has to count it.
    if (rest) {
      this.noteGap(channel, rest.from, rest.to);
      return;
    }
    this.gaps.delete(channel);
    // With nothing left of the walk's span, what the cache dropped while it ran
    // becomes the marker, rather than the marker going.
    this.settleEvicted(channel);
    if (!this.gaps.has(channel)) this.emit({ kind: 'gap-closed', channel });
  }

  /**
   * Tells the marker about records the cache has just pushed off the front of
   * `channel`, which are the oldest held and so the ones directly under the
   * marker. Without this a long live session silently dropped them: the
   * marker went on counting only what was missing before, a tap fetched the
   * page before that hole, and the records directly above the screen never
   * came back.
   *
   * The drop is kept as uncounted and then settled (`settleEvicted`), which
   * counts it only where that counts no held record.
   *
   * Public because the shell appends history pages to the same cache.
   */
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

  /**
   * Folds what the cache dropped into the marker, if that can be done without
   * the marker counting a record this device holds.
   *
   * One gap per channel, and the marker counts every sequence between its two
   * ends. So the dropped span and the tracked gap become one only when nothing
   * held lies between them: always for a gap at the front of what is held,
   * never for a gap in the middle (a live frame that jumped, a replay after a
   * deploy) while records are still held below it. Merged there, the marker
   * would count records already drawn, and a tap would fetch them again while
   * the count dropped and nothing new appeared. Left uncounted, the drop waits
   * until the gap closes or the cache has dropped everything below it.
   *
   * Never while a walk runs: its span is the walk's, and `endWalk` settles.
   */
  private settleEvicted(channel: string, evicted = false): void {
    let dropped = this.evictedUncounted.get(channel);
    if (!dropped) return;
    const g = this.gaps.get(channel);
    if (g?.walking) return;
    // A walk may have fetched some of the dropped span back. What it brought
    // from either end is held again and no longer missing.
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

  /** `'live'` asks for nothing before now; `'from-zero'` asks for the end of
   *  a conversation, the same trade-off the doc comment below describes.
   *  `'backlog'` is neither: `after_seq: 0, tail: 0`, the one shape that
   *  answers from `tunneld`'s ring rather than from `tunel-cp`'s trace store
   *  — `session.rs:253-258` routes any `tail > 0` subscribe there, which the
   *  `update` channel has never reached, so a tailed subscribe on it would
   *  deliver nothing at all in exactly the case it exists for: a build staged
   *  and a phone opened later. It falls out of the same two ternaries below
   *  without a third branch — `mode === 'live'` is false and
   *  `mode === 'from-zero'` is false, so `after_seq` and `tail` both land on
   *  their non-live, non-tailed defaults. */
  subscribe(channel: string, mode: 'live' | 'from-zero' | 'backlog'): void {
    this.subs.add(channel);
    if (mode === 'from-zero') this.tailOwed.add(channel);
    // With the link down, wanting the channel is all there is to record: the
    // resume that brings the link back asks for it (`resubscribeAll`), tail
    // included while one is owed.
    if (!this.transport || !this.session) return;
    // Opening a conversation asks for the end of it. A session that had run
    // overnight replayed every record it held, one after another, and the
    // store behind one of them was eleven megabytes. What is cut is not
    // dropped: the server reports it as a gap, which this app already tracks
    // and draws as something to tap. A reconnect asks for no tail once this
    // one has completed — it carries its own cursor and everything after it
    // is new — and asks for it again until then (`resubscribeAll`).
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
  /**
   * Matches a `stop_ack` to the stop that asked for it.
   *
   * The nonce is the correlation, and an ack carrying one this device never
   * sent resolves nothing: another device's stop, or a replay of an old one,
   * must not clear a pending state or claim an outcome for a request still in
   * flight.
   */
  private noteStopAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    // A body that does not even parse is ignored the same way an ack for a
    // nonce this device never sent already is — there is no pending request
    // to attribute it to either way, so nothing is lost by staying quiet.
    if (!parsed.ok) return;
    const { nonce, result } = parsed.value;
    const entry = this.pendingStops.take(nonce);
    if (!entry) return;
    this.emit({
      kind: 'stop', modelId: entry.modelId, nonce, mode: entry.mode,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  /** Matches a `compact_ack` to the compact that asked for it.
   *
   *  Same correlation rule as a stop: an ack carrying a nonce this device never
   *  sent resolves nothing. Another phone's compact, or a replay, must not
   *  close a sheet that is still waiting on its own answer.
   */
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

  /** Reads a listing of every device enrolled on this server.
   *
   *  Consumed here rather than passed on as a frame, for the reason the answer
   *  itself carries: it is state addressed to this connection, with no
   *  sequence and no position in any log.
   *
   *  Checked on `channel` as well as on `type`, the rule the fingerprint
   *  answer already states: the control plane's link can put frames on
   *  `control`, so a kind-only match would let a forged listing reach the
   *  screen that decides which phones exist. Matching the channel does not
   *  make that impossible — this is the channel — but it keeps the rule one
   *  rule everywhere rather than one this arm quietly opted out of.
   *
   *  A body that does not parse leaves the previous listing standing: the
   *  screen showing what it last knew is better than the screen going empty,
   *  which reads as "no devices are enrolled" — a sentence that is never
   *  true. */
  private noteDeviceList(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'device_list') return false;
    const parsed = parseDeviceList(frame.body);
    if (!parsed.ok) return true; // consumed; nothing readable to show
    this.emit({ kind: 'devices-listed', devices: parsed.value });
    return true;
  }

  /** Reads the server's refusal of a rename. Addressed to this connection
   *  alone and never stored, with `seq: 0`, like the listing it replaces. */
  private noteRenameRefused(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'rename_refused') return false;
    const parsed = parseRenameRefused(frame.body);
    if (!parsed.ok) return true;
    this.emit({ kind: 'rename-refused', reason: parsed.value.reason });
    return true;
  }

  /** Matches a `revoke_ack` to the revoke that asked for it.
   *
   *  The correlation rule every other ack on this link follows, and the
   *  strictest consequence of getting it wrong: an ack this device did not ask
   *  for must never clear a row's spinner, because the row it would clear is
   *  one whose device may still hold access. */
  private noteRevokeAck(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'revoke_ack') return false;
    const parsed = parseRevokeAck(frame.body);
    if (!parsed.ok) return true; // consumed; nothing readable to correlate
    const { nonce, ok, reason } = parsed.value;
    const entry = this.pendingRevokes.take(nonce);
    if (!entry) return true; // answers no revoke this device is still waiting on
    // The device the *request* named, not the one the ack echoes. They agree
    // today and the ack is not what decides which row stops spinning: the
    // pending entry is this device's own record of what it asked for.
    this.emit({ kind: 'revoke-acked', deviceId: entry.deviceId, nonce, ok, reason });
    return true;
  }

  /** Reads a `usage_limits` answer. A body this app cannot read is consumed
   *  and draws nothing; the deadline then says no answer came, which is true
   *  of every answer it could not read. */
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

  /** Consumes every dictation result kind above rejoin/gap/cache handling.
   * Malformed, split, stale and mismatched direct frames disappear here; none
   * can become a generic frame or acquire a fake control-channel position. */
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

  /** Asks the server how much of each harness's usage limits is used.
   *
   *  Signed, though it names nothing: answering it makes the server start a
   *  process per harness, and starting a process is what the signed set is
   *  for. The signature buys freshness and single use, so a captured frame
   *  cannot be replayed into a stream of harness starts — which is why the
   *  nonce is fresh on every ask, a second ask included.
   *
   *  Returns the nonce. The answer does not carry it (see `usage-limits`), so
   *  nothing here correlates by it. */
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

  /** Stops waiting on the usage check in flight — the server refused it, so
   *  no answer is coming and the deadline must not later report silence. */
  cancelUsageDeadline(): void {
    if (this.usageTimer) { clearTimeout(this.usageTimer); this.usageTimer = null; }
  }

  /** Asks which devices are enrolled on this server.
   *
   *  Unsigned, like `chat` and `browse` and for the same reason: it creates
   *  nothing, destroys nothing and grants nothing, and the Noise session plus
   *  this device's enrolment already say who is asking. The answer is composed
   *  from the session's own device id, so one enrolled phone cannot ask for a
   *  listing that lies about which device the operator is holding.
   *
   *  No deadline and no pending entry. A listing is re-askable — leaving the
   *  screen and coming back sends another — so silence costs a stale screen
   *  rather than an outcome nobody can recover. */
  /** Confirms, as this device, that the build the updater is waiting on
   *  works. Unsigned: `tunneld` stamps the session's device, and the body
   *  names only the request. Whether to send it is the deploy model's
   *  decision (`commitSaw`); this only puts it on the wire. False when there
   *  is no link to carry it. */
  sendDeployCommit(requestId: string): boolean {
    if (!this.transport || !this.session) return false;
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.now(),
      type: 'deploy_commit', content_type: 'application/json', body: { request_id: requestId },
    };
    this.txSend({ op: 'send_frame', frame });
    return true;
  }

  /** Names the device this connection belongs to. Unsigned: a name is a
   *  label and authorises nothing, and the server takes the device from the
   *  session, never from the body. Answered with the listing, or with
   *  `rename_refused`. False when there is no link to carry it. */
  sendRenameDevice(name: string): boolean {
    if (!this.transport || !this.session) return false;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'rename_device', content_type: 'application/json', body: { name },
    };
    this.txSend({ op: 'send_frame', frame });
    return true;
  }

  /** Asks for the device listing. False when there is no link to carry it,
   *  so the caller can ask again once the link is up. */
  sendListDevices(): boolean {
    if (!this.transport || !this.session) return false;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'list_devices', content_type: 'application/json', body: {},
    };
    this.txSend({ op: 'send_frame', frame });
    return true;
  }

  /** Takes another device's access away: its tunnel peer, then its enrolment,
   *  then the connection it is holding.
   *
   *  Signed, and the target lives *inside* the signature. Read from the frame
   *  envelope instead, an approval the operator gave for one device could be
   *  re-aimed at another in transit — including at the phone in their hand.
   *
   *  Returns the nonce so the caller can hold the row it belongs to. There is
   *  no supersede here and no queue: a revoke is unretractable, so a second
   *  one is a second act rather than a replacement for the first. */
  sendRevoke(deviceId: string): string | null {
    // No link to carry it: nothing is sent and no deadline is armed.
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

  /** Asks a resident to summarise its conversation and carry on from the
   *  summary.
   *
   *  Signed, like a stop: the action and the model id sit inside the signature,
   *  so neither can be changed in transit. What is being asked for is
   *  irreversible for the model's own memory — a stopped session, by contrast,
   *  resumes with its context intact.
   *
   *  The deadline is deliberately long, and longer than the server's. A
   *  compaction is a summarization call over the whole conversation; one
   *  measured on Claude Code 2.1.251 took 51 seconds and the harness printed
   *  nothing at all while it ran. The server waits three minutes and then
   *  sweeps, so its own answer can arrive up to a reconcile interval after
   *  that; a deadline here that expired first would give one tap two outcomes.
   */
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

  /** Matches a `harness_model_ack` to the switch that asked for it.
   *
   *  Same correlation rule as a stop or a compact: an ack carrying a nonce this
   *  device never sent resolves nothing. Another phone's switch, or a replay,
   *  must not clear an arrow that is still waiting on its own answer.
   */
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

  /** Asks a resident's harness to run a different model from the next turn on.
   *
   *  Signed, like a stop and a compact, and for a reason neither of those
   *  gives: `chat` spends at the configured rate and this reconfigures the
   *  rate — a standing change to the terms every later turn runs under, and a
   *  durable one, since the server stores the choice and re-applies it on every
   *  relaunch.
   *
   *  `harnessModel` goes on the wire exactly as the resident offered it. One
   *  harness offers aliases and reports full ids, so anything mapped between
   *  the two here would be a guess sitting inside a signature.
   */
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

  /** Asks for a directory listing. An empty `path` means the browsable root —
   *  the client is never told where that is and must not assume.
   *
   *  The nonce is what a listing is matched against, the same correlation
   *  every other round trip on this link uses. A directory read runs on a
   *  worker over a filesystem that can be slow, so two folder taps in quick
   *  succession are answered in whatever order they finish; untagged, the
   *  first folder's refusal was applied to the second folder's screen, which
   *  told the operator something untrue about where they were.
   *
   *  Asking supersedes: only the newest browse stays outstanding. There is no
   *  deadline to clear, so the map is replaced rather than added to — an
   *  answer that never comes leaves one entry behind, not one per tap. */
  sendBrowse(path: string): void {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    this.pendingBrowse = new Map([[nonce, true]]);
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'browse', content_type: 'application/json', body: { path, nonce },
    };
    this.txSend({ op: 'send_frame', frame });
  }

  /** Resolve one bounded batch from the path-link model. The caller supplies
   *  its model request's nonce. A false return leaves no transport request;
   *  the caller retires its model request so a later draw may ask again. */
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
    // Correlation reaches the pure model before bytes can synchronously turn
    // around through a test transport. A throwing send rolls both sides back
    // with the ordinary unanswered event, leaving no stranded nonce or timer.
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

  /** Asks to read inside one resident's own working directory.
   *
   *  `path` is relative to that directory and `''` is the directory itself.
   *  Unsigned, in the same class as `browse` and `chat`: it creates nothing and
   *  destroys nothing, and the control plane takes the recipient from the Noise
   *  session rather than from this body, so a read cannot have one phone's
   *  files delivered to another's link.
   *
   *  **`offset` is where in a file to start, and nothing else.** It is not the
   *  question being asked: the control plane resolves the path against the
   *  filesystem and answers a directory with a listing and a regular file with
   *  a window, whichever was sent. So a folder row omits it, a file row sends
   *  `0`, the rail sends where it was dragged to — and a path the operator
   *  typed omits it too, because this side does not know what the path names
   *  and one ask is all it takes. There is nothing to probe and nothing to
   *  retry; asking for a listing and re-asking on the refusal it came back with
   *  cost two round trips and put an error on screen for the most ordinary
   *  thing a person does with a path field.
   *
   *  Absent and zero are different on the wire, which is why this is optional
   *  rather than defaulted: zero is the top of a file, named.
   *
   *  Returns the nonce it went out under, for the same reason `sendChat` does
   *  — or `null` when nothing was sent at all, because a read for the same
   *  (model, path) is already outstanding. That ask is not lost: it queues,
   *  one deep, and goes out once the one in flight is answered or times out.
   *  A caller that always wants *something* on the wire back should keep
   *  asking for a different file; queuing exists for a reader that dragged
   *  its rail again before the last window came back. */
  sendRead(modelId: string, path: string, offset?: number): string | null {
    // A read for the file already in flight queues rather than superseding
    // it — the two are windows of one answer the screen is still waiting on,
    // not a decision to look somewhere else. Compared on (model, path)
    // together: two sessions routinely hold the same relative path, and
    // comparing the path alone would queue a new session's open behind an
    // old session's window that has nothing to do with it.
    for (const p of this.pendingReads.values()) {
      if (p.modelId === modelId && p.path === path) {
        this.queuedRead = { modelId, path, offset };
        return null;
      }
    }
    return this.emitRead(modelId, path, offset);
  }

  /** `sendRead`'s current body, verbatim — the one path that actually puts a
   *  `read` frame on the wire, reached either directly (nothing was already
   *  in flight for this file) or from `noteReadAnswer` releasing a queued
   *  follow-up. */
  private emitRead(modelId: string, path: string, offset?: number): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // Superseded, not merely un-awaited: the previous read's deadline is
    // cleared here, because it is about a screen the operator has left. A
    // queued follow-up goes with it — it was queued behind whatever is being
    // superseded now, and a tap on a different file leaves it answering a
    // window nobody is looking at any more.
    for (const p of this.pendingReads.values()) clearTimeout(p.timer);
    this.queuedRead = null;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'read', content_type: 'application/json',
      body: {
        model_id: modelId, path, nonce,
        ...(offset !== undefined ? { offset } : {}),
      },
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireRead(nonce); }, this.readAnswerTimeoutMs);
    this.pendingReads = new Map([[nonce, { modelId, path, timer }]]);
    return nonce;
  }

  /** Handles a direct answer to a `read`, and says whether the frame was one.
   *
   *  `true` means the caller must stop here. That holds even for an answer this
   *  device cannot attribute: a superseded read's window is not something to
   *  put on the control channel merely because nothing is waiting for it.
   *
   *  The correlation is mandatory here, unlike a `listing`'s, and the
   *  difference is not an inconsistency. A browse with no token is applied
   *  because a control plane predating the echo would otherwise leave the
   *  browse screen blank; no such server exists for `read`, whose kind was
   *  born with the echo. And a read carries a deadline, so an answer that
   *  cannot be matched cannot retire one — applying it would leave the timer
   *  running to announce, later, that a screen full of answered content was
   *  never answered. */
  private noteReadAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control') return false;
    if (frame.type !== 'file_listing' && frame.type !== 'file_window') return false;
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce !== 'string') return true;
    const r = correlate(this.pendingReads, nonce);
    if (!r.entry) return true;
    this.pendingReads = r.pending as typeof this.pendingReads;
    clearTimeout(r.entry.timer);
    // The session this device asked about, never the one the answer names: the
    // control plane leaves the echoed id out where a device sent one too wide
    // to stamp on a measured frame, and an answer naming no session would be
    // applied to whichever explorer happens to be open.
    const modelId = r.entry.modelId;
    if (frame.type === 'file_listing') {
      const parsed = parseFileListing(frame.body);
      if (!parsed.ok) {
        // An answer that arrived and would not parse, said as that rather than
        // as silence: the deadline above has already been cleared, so nothing
        // else will speak for this read.
        this.emit({ kind: 'error', message: `a file listing could not be read: ${parsed.reason}`, about: 'files' });
        this.releaseQueuedRead();
        return true;
      }
      const b = parsed.value;
      this.emit({
        kind: 'file-listing', modelId, path: b.path, entries: b.entries,
        ...(b.truncated !== undefined ? { truncated: b.truncated } : {}),
        ...(b.error !== undefined ? { error: b.error } : {}),
      });
      this.releaseQueuedRead();
      return true;
    }
    const parsed = parseFileWindow(frame.body);
    if (!parsed.ok) {
      this.emit({ kind: 'error', message: `a file window could not be read: ${parsed.reason}`, about: 'files' });
      this.releaseQueuedRead();
      return true;
    }
    const b = parsed.value;
    this.emit({
      kind: 'file-window', modelId, path: b.path,
      total: b.total, offset: b.offset, length: b.length, text: b.text,
      ...(b.first_line !== undefined ? { first_line: b.first_line } : {}),
      ...(b.refused !== undefined ? { refused: b.refused } : {}),
    });
    this.releaseQueuedRead();
    return true;
  }

  /** Asks for one page of a found Claude Code conversation. Unsigned, like a
   *  `read`: it reads a file a session of the operator's own wrote, and the
   *  answer goes to this device alone. The envelope names no session: a found
   *  id carries a `/`, which the envelope's own check refuses.
   *
   *  Returns the nonce, or `null` when there is no link to send it on. */
  askFoundTranscript(foundId: string, cursor: FoundCursor): string | null {
    if (!this.transport || !this.session) return null;
    for (const p of this.pendingFound.values()) clearTimeout(p.timer);
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const kind: FoundCursorKind = cursor === undefined ? 'tail' : 'before' in cursor ? 'before' : 'after';
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'found_transcript', content_type: 'application/json',
      body: { model_id: foundId, nonce, ...(cursor ?? {}) },
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireFoundTranscript(nonce); }, this.foundTranscriptTimeoutMs);
    this.pendingFound = new Map([[nonce, { foundId, cursor: kind, timer }]]);
    return nonce;
  }

  /** Handles a direct `found_transcript` answer, and says whether the frame
   *  was one. `true` even for an answer nothing is waiting for: a superseded
   *  page is not something to put on the control channel either. A body that
   *  will not parse still retires the ask it answers, as the `unreadable`
   *  refusal it amounts to, so the screen is not left waiting out a deadline
   *  that has already been cleared. */
  private noteFoundTranscript(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'found_transcript') return false;
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce !== 'string') return true;
    const r = correlate(this.pendingFound, nonce);
    if (!r.entry) return true;
    this.pendingFound = r.pending as typeof this.pendingFound;
    clearTimeout(r.entry.timer);
    const { foundId, cursor } = r.entry;
    const parsed = parseFoundTranscript(frame.body);
    const page: FoundTranscript = parsed.ok ? parsed.value
      : { model_id: foundId, records: [], from: 0, end: 0, size: 0, refused: 'unreadable', nonce };
    this.emit({ kind: 'found-transcript', foundId, nonce, cursor, page });
    return true;
  }

  /** Asks which models one harness row offers at launch, with the ones used
   *  recently and the harness default. Signed: answering it may start a Codex
   *  process under the operator's credentials, as `usage_limits` does, so a
   *  captured frame must not replay. A new ask supersedes the one before it.
   *
   *  Returns the nonce, or `null` when there is no link to send it on. */
  askLaunchModels(row: LaunchRow): string | null {
    if (!this.transport || !this.session) return null;
    for (const p of this.pendingLaunchModels.values()) clearTimeout(p.timer);
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'launch_models', harness: row.harness,
      // Absent rather than empty: the server refuses unknown and blank words.
      ...(row.provider !== undefined ? { provider: row.provider } : {}),
      nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'launch_models', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireLaunchModels(nonce); }, this.launchModelsAnswerTimeoutMs);
    this.pendingLaunchModels = new Map([[nonce, { timer }]]);
    return nonce;
  }

  /** Handles a direct `launch_models_answer`, and says whether the frame was
   *  one. `true` even for an answer nothing waits for, which is never put on
   *  the control channel either. A body that will not parse retires its ask
   *  as unreachable: nothing usable came back. */
  private noteLaunchModels(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'launch_models_answer') return false;
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce !== 'string') return true;
    const r = correlate(this.pendingLaunchModels, nonce);
    if (!r.entry) return true;
    this.pendingLaunchModels = r.pending as typeof this.pendingLaunchModels;
    clearTimeout(r.entry.timer);
    const parsed = parseLaunchModelsAnswer(frame.body);
    this.emit({
      kind: 'launch-models', nonce,
      answer: parsed.ok ? parsed.value : { nonce, models: [], recent: [], unreachable: true },
    });
    return true;
  }

  /** A homeless refusal naming `launch_models` settles the ask whose nonce it
   *  carries, and only that one. A refusal naming no nonce (an older server)
   *  or another ask's settles nothing: the deadline still covers the ask. */
  private noteLaunchModelsRefusal(f: Frame): void {
    if (f.channel !== 'control' || f.type !== 'refused') return;
    const parsed = parseRefused(f.body);
    if (!parsed.ok || parsed.value.command !== 'launch_models') return;
    const nonce = parsed.value.nonce;
    if (nonce === undefined) return;
    const r = correlate(this.pendingLaunchModels, nonce);
    if (!r.entry) return;
    this.pendingLaunchModels = r.pending as typeof this.pendingLaunchModels;
    clearTimeout(r.entry.timer);
    this.emit({ kind: 'launch-models-refused', nonce, because: parsed.value.because });
  }

  /** Sends the window queued behind the read this answer just resolved, if
   *  there is one — after the answer above has already been dispatched, so a
   *  screen that reads events in order sees what it asked for before this
   *  device reaches for the next window of it. A read whose deadline fired
   *  first already dropped the queue itself; there is nothing here to find in
   *  that case. */
  private releaseQueuedRead(): void {
    const queued = this.queuedRead;
    this.queuedRead = null;
    if (!queued) return;
    this.emitRead(queued.modelId, queued.path, queued.offset);
    // Raised only here — the one dispatch that skips the `send-read` effect
    // a screen's loading state is normally armed from. See `read-queue-released`'s
    // own doc comment for why silence here is not an option.
    this.emit({
      kind: 'read-queue-released', modelId: queued.modelId, path: queued.path,
      ...(queued.offset !== undefined ? { offset: queued.offset } : {}),
    });
  }

  /** Asks for a preview of one file in a resident's working directory, and
   *  answers with the nonce the ask went out under — the token the answer is
   *  correlated on, the job a nonce does for a read.
   *
   *  **Signed, where a read is not**, though both only look at a file. A
   *  read's answer comes back inside this device's Noise session; a preview's
   *  answer is a URL, and whoever holds that URL reads the file with no
   *  session at all. So the path travels inside the bytes the signature
   *  covers, beside the action word, as it does for every other command that
   *  creates authority. The frame kind is `preview` and the action inside the
   *  payload is `preview`: the server reads the action out of the signed bytes
   *  and compares it against the kind the frame arrived under, so a payload
   *  signed for one action cannot be re-kinded into another in transit — which
   *  means the two words here have to agree.
   *
   *  The frame's own `model_id` is routing and logging along the way; the copy
   *  inside the payload is the one the server acts on, and it is the only one
   *  a signature covers.
   *
   *  Returns the nonce rather than a promise of one, like every other send on
   *  this class: signing is synchronous, so there is nothing here to await,
   *  and a promise would only invite a caller to sequence two asks around it
   *  when what orders them is the order the frames went out. */
  sendPreview(modelId: string, path: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // Superseded, not merely un-awaited: the previous ask's deadline is
    // cleared here because it is about a screen the operator has left. The new
    // ask arms its own below, so superseding never leaves this device with a
    // preview outstanding and nothing to say when it goes unanswered.
    for (const p of this.pendingPreviews.values()) clearTimeout(p.timer);
    const body = signedBody(this.keys, {
      action: 'preview', model_id: modelId, path, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'preview', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expirePreview(nonce); }, this.previewAnswerTimeoutMs);
    this.pendingPreviews = new Map([[nonce, { modelId, path, timer }]]);
    return nonce;
  }

  /** Handles a direct answer to a `preview`, and says whether the frame was
   *  one. `true` means the caller must stop here — `noteReadAnswer`'s
   *  contract, for its reason: this frame carries `seq: 0` on a channel whose
   *  sequences mean something, so every step below would measure it against
   *  positions it has nothing to do with.
   *
   *  Checked on `channel` as well as `type`, `noteFingerprintAnswer`'s reason:
   *  a fence on the server's own links is not something this app may assume
   *  gates a kind everywhere, and an answer arriving on any other channel
   *  answers nothing asked here.
   *
   *  **An answer this device cannot use leaves the deadline running.** That is
   *  the opposite of what `noteReadAnswer` does with an unparseable body, and
   *  the difference is the wire's: a read is refused with a frame, so an
   *  unreadable one is the last word and is reported as an error, while a
   *  preview has no refusal shape at all. A body naming no token, or a kind
   *  other than `pdf`, is not a smaller answer, it is one nothing here can
   *  open — leaving the timer to fire
   *  turns it into the one outcome this path can express, instead of retiring
   *  the ask with nothing to show for it. */
  private notePreviewAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'preview_ready') return false;
    const parsed = parsePreviewReady(frame.body);
    if (!parsed.ok) return true; // consumed; the deadline is what speaks for it
    const { nonce, token, kind } = parsed.value;
    if (nonce === undefined) return true;
    const r = correlate(this.pendingPreviews, nonce);
    // Answers no ask this device is still waiting on: swallowed rather than
    // shown, since the token opens a file the operator is no longer looking
    // at, and applying it would retire nothing — the ask actually outstanding
    // keeps its own deadline.
    if (!r.entry) return true;
    this.pendingPreviews = r.pending as typeof this.pendingPreviews;
    clearTimeout(r.entry.timer);
    // The session this device asked about, never the one the answer names —
    // `noteReadAnswer`'s reason.
    this.emit({ kind: 'preview-ready', modelId: r.entry.modelId, token, previewKind: kind });
    return true;
  }

  /** Asks `tunel-cp` to open one folder of a resident's as an app, for the
   *  app screen `screen`, and returns the nonce the ask went out under.
   *
   *  **Signed**, because it starts a process with write authority over a
   *  folder. Supersedes an open still outstanding — a reopen of the same
   *  screen replaces the one before it — and arms `appOpenTimeoutMs`, which
   *  raises `app-unanswered` if nothing comes back.
   *
   *  With no link it sends nothing and does not throw — `sendCloseApp`'s
   *  guard — but still arms the deadline, so a screen waiting on an open
   *  that never left is told so rather than left waiting. */
  sendOpenApp(modelId: string, path: string, screen: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    for (const p of this.pendingApps.values()) clearTimeout(p.timer);
    if (this.transport && this.session) {
      const body = signedBody(this.keys, {
        action: 'open_app', model_id: modelId, path, screen, nonce, issued_at: Date.now(),
      });
      const frame: Frame = {
        v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
        type: 'open_app', content_type: 'application/json', body,
      };
      this.txSend({ op: 'send_frame', frame });
    }
    const timer = setTimeout(() => { this.expireAppOpen(nonce); }, this.appOpenTimeoutMs);
    this.pendingApps = new Map([[nonce, { modelId, path, timer }]]);
    return nonce;
  }

  /** Leaves the app screen `screen`: cancels its pending open and stops its
   *  app. Unsigned — it only takes away what this device's own signed open
   *  started — and unanswered. The open's own deadline is dropped with it,
   *  since the screen that would have shown the silence is gone. */
  sendCloseApp(modelId: string, path: string, screen: string): void {
    for (const p of this.pendingApps.values()) clearTimeout(p.timer);
    this.pendingApps.clear();
    if (!this.transport || !this.session) return;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'close_app', content_type: 'application/json', body: { model_id: modelId, path, screen },
    };
    this.txSend({ op: 'send_frame', frame });
  }

  /** Handles a direct answer to an `open_app` — `app_ready` or `app_refused` —
   *  and says whether the frame was one, `notePreviewAnswer`'s contract. An
   *  answer for an open this device is no longer waiting on is consumed and
   *  dropped; an unreadable one leaves the deadline to speak for it. */
  private noteAppAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control') return false;
    if (frame.type !== 'app_ready' && frame.type !== 'app_refused') return false;
    const parsed = frame.type === 'app_ready' ? parseAppReady(frame.body) : parseAppRefused(frame.body);
    if (!parsed.ok) return true;
    const nonce = parsed.value.nonce;
    if (nonce === undefined) return true;
    const r = correlate(this.pendingApps, nonce);
    if (!r.entry) return true;
    this.pendingApps = r.pending as typeof this.pendingApps;
    clearTimeout(r.entry.timer);
    const { modelId, path } = r.entry;
    if ('origin' in parsed.value) {
      const { name, origin, started } = parsed.value;
      this.emit({ kind: 'app-ready', modelId, path, nonce, name, origin, started });
    } else {
      const { reason, detail } = parsed.value;
      this.emit({
        kind: 'app-refused', modelId, path, nonce, reason, ...(detail !== undefined ? { detail } : {}),
      });
    }
    return true;
  }

  /** Ends the open in flight when the boundary refused it. The refusal is a
   *  record, not an answer: on `control` when it named no session the
   *  registry holds, and otherwise a `refused` mark in that session's trace.
   *  It carries no nonce, so it ends whichever open is outstanding — there is
   *  at most one — and only when it names `open_app` and, in a trace, the
   *  session that open was for. The frame goes on to wherever else it is
   *  drawn; this only stops the wait. */
  private noteAppBoundary(f: Frame): void {
    const first = this.pendingApps.entries().next();
    if (first.done) return;
    const [nonce, entry] = first.value;
    if (typeof f.body !== 'object' || f.body === null) return;
    const body = f.body as { type?: unknown; subtype?: unknown; command?: unknown; because?: unknown };
    const homeless = f.channel === 'control' && f.type === 'refused';
    const marked = f.channel === `trace/${entry.modelId}` && body.type === 'tunel' && body.subtype === 'refused';
    if (!homeless && !marked) return;
    if (body.command !== 'open_app') return;
    if (typeof body.because !== 'string' || !(REFUSAL_REASONS as readonly string[]).includes(body.because)) return;
    clearTimeout(entry.timer);
    this.pendingApps = new Map();
    this.emit({
      kind: 'app-refused-boundary', modelId: entry.modelId, path: entry.path, nonce,
      reason: body.because as RefusalReason,
    });
  }

  /** Handles a direct answer to a `deploy_enroll`, and says whether the frame
   *  was one. `true` means the caller must stop here — the same contract
   *  `noteReadAnswer` holds, and for the identical reason: this frame carries
   *  `seq: 0` on `channel: "update"`, a position no log gave it, and every
   *  step below reads a sequence.
   *
   *  **Checked on `channel` as well as `type`, not on `type` alone.** The
   *  control-plane link that forges `chat`/`browse`/`notify` cannot put a
   *  frame on `update` — `tunneld`'s fence is channel-scoped — but that fence
   *  guards the server side only; this app must not assume a `deploy_card`
   *  gate on the wire also gates `deploy_fingerprint` by kind. A forged
   *  `Direct { channel: "control", type: "deploy_fingerprint" }` — or any
   *  other channel this device happens to be subscribed to — matching on
   *  `type` alone would hand a resident-forgeable frame the same trust a
   *  real ceremony answer gets.
   *
   *  Correlation is mandatory, `noteReadAnswer`'s `read`/`browse` distinction:
   *  a `deploy_fingerprint` was born with the nonce echo (`crates/tunneld/src/
   *  cardlink.rs`'s own module doc: "correlating on the `nonce` this frame
   *  carries … never on sequence or on frame identity"), so there is no older
   *  server predating it to stay lenient for, and an uncorrelatable answer is
   *  swallowed rather than applied to whichever ceremony happens to be
   *  showing. */
  private noteFingerprintAnswer(frame: Frame): boolean {
    if (frame.channel !== 'update' || frame.type !== 'deploy_fingerprint') return false;
    const parsed = parseDeployFingerprint(frame.body);
    if (!parsed.ok) return true; // consumed; nothing readable to correlate or show
    const r = correlate(this.pendingDeployEnrolls, parsed.value.nonce);
    if (!r.entry) return true; // answers no enroll this device is still waiting on
    this.pendingDeployEnrolls = r.pending as typeof this.pendingDeployEnrolls;
    this.emit({ kind: 'deploy-fingerprint', fingerprint: parsed.value.fingerprint, nonce: parsed.value.nonce });
    return true;
  }

  /** Remembers a staged build's own identifying facts off a `deploy_card`
   *  frame — never anything else about it. See `currentDeployCard`'s own
   *  comment for why `sendDeployResponse` reads from here rather than from a
   *  caller-supplied hash and serial. A card that fails to parse leaves
   *  whatever was held before untouched, the same posture `noteListing` and
   *  every other side-channel note-taker in this class takes toward a body it
   *  cannot read. */
  private noteDeployCard(frame: Frame): void {
    const parsed = parseDeployCard(frame.body);
    if (!parsed.ok) return;
    this.currentDeployCard = {
      requestId: parsed.value.request_id, bundleSha256: parsed.value.bundle_sha256, serial: parsed.value.serial,
    };
  }

  /** Remembers the root card's own command and folder. A card that does not
   *  parse leaves whatever was held. A second card under a request id already
   *  held, with a different command or folder, is never a thing the updater
   *  does: the held card is dropped and the id refused for good, so neither
   *  version can be signed. The model takes the same view and clears the
   *  card from the screen. */
  private noteRootCard(frame: Frame): void {
    const parsed = parseRootCard(frame.body);
    if (!parsed.ok) return;
    const card = rootCommandOf(parsed.value);
    if (card.request_id === this.distrustedRootId) return;
    const held = this.currentRootCard;
    if (held && held.request_id === card.request_id && !sameRootCommand(held, card)) {
      this.currentRootCard = null;
      this.distrustedRootId = card.request_id;
      return;
    }
    this.currentRootCard = card;
  }

  /** Whether `command` is exactly the root card this connection holds now. */
  private holdsRootCommand(command: RootCommand): boolean {
    const held = this.currentRootCard;
    return held !== null && command.request_id !== this.distrustedRootId && sameRootCommand(held, command);
  }

  /** A result settles this device's outstanding answer for that request. */
  private noteRootResult(frame: Frame): void {
    const parsed = parseRootResult(frame.body);
    if (!parsed.ok) return;
    if (this.pendingRootResponse?.requestId === parsed.value.request_id) this.settleRootResponse();
  }

  /** This device's outstanding root answer is settled, one way or another. */
  private settleRootResponse(): void {
    this.pendingRootResponse = null;
    if (this.rootResponseTimer !== null) clearTimeout(this.rootResponseTimer);
    this.rootResponseTimer = null;
  }

  private noteDirectRootResult(frame: Frame): boolean {
    if (frame.channel !== 'update' || frame.type !== 'root_result' || frame.seq !== 0) return false;
    this.noteRootResult(frame);
    this.emit({ kind: 'frame', frame });
    return true;
  }

  /** `tunneld` turned this device's own `root_response` away: a homeless
   *  refusal on `control` naming that command, while one is outstanding. */
  private noteRootRefusal(f: Frame): void {
    const pending = this.pendingRootResponse;
    if (!pending) return;
    if (f.channel !== 'control' || f.type !== 'refused') return;
    if (typeof f.body !== 'object' || f.body === null) return;
    if ((f.body as { command?: unknown }).command !== 'root_response') return;
    this.settleRootResponse();
    this.emit({ kind: 'root-not-sent', requestId: pending.requestId, nonce: pending.nonce });
  }

  /** Answers the root card this device is showing. `command` is the snapshot
   *  the card on screen was drawn from, and it is what is signed: an approval
   *  unwraps the deploy key under the operator's PIN and signs
   *  `rootInnerString` over that snapshot's request, command and folder. A
   *  decline needs no PIN and carries no inner signature. Both ride the
   *  ordinary outer envelope signed with the enrolment key.
   *
   *  Nothing is signed unless the snapshot is exactly the card this
   *  connection holds, checked before the PIN is unwrapped and again after,
   *  because the unwrap is slow and a different card may arrive meanwhile.
   *
   *  Returns the nonce the frame went out under, or `null` when nothing was
   *  sent: the card held is not the snapshot, no deploy key is enrolled on
   *  this device, or the PIN did not unwrap it. `answerRoot` says which. */
  async sendRootResponse(
    command: RootCommand, decision: 'approve' | 'decline', pin?: string,
  ): Promise<string | null> {
    const sent = await this.answerRoot(command, decision, pin);
    return 'nonce' in sent ? sent.nonce : null;
  }

  /** `sendRootResponse`, saying why nothing was sent when nothing was:
   *  `changed` (the card held is not the snapshot), `no-key` (no deploy key
   *  on this device) or `wrong-pin`. Only the last is the operator's PIN. */
  async answerRoot(
    command: RootCommand, decision: 'approve' | 'decline', pin?: string,
  ): Promise<{ nonce: string } | { notSent: 'changed' | 'no-key' | 'wrong-pin' }> {
    if (!this.holdsRootCommand(command)) return { notSent: 'changed' };
    const requestId = command.request_id;
    let rootSig: string | undefined;
    if (decision === 'approve') {
      if (pin === undefined) return { notSent: 'wrong-pin' };
      const wrapped = await loadDeployKey();
      if (!wrapped) return { notSent: 'no-key' };
      const deployPriv = await unwrapDeployKey(wrapped, pin);
      if (!deployPriv) return { notSent: 'wrong-pin' };
      if (!this.holdsRootCommand(command)) return { notSent: 'changed' };
      rootSig = deploySign(deployPriv, rootInnerString(command.request_id, [...command.argv], command.cwd));
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'root_response',
      request_id: requestId,
      decision,
      ...(rootSig !== undefined ? { root_sig: rootSig } : {}),
      nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.now(),
      type: 'root_response', content_type: 'application/json', body,
    };
    this.settleRootResponse();
    this.pendingRootResponse = { requestId, nonce };
    // Only a decline is given up on. An approval may have started a command
    // that runs for many minutes, and the updater always publishes how it
    // ended; unlocking the card meanwhile would offer a second answer to a
    // command that is running.
    if (decision === 'decline') {
      this.rootResponseTimer = setTimeout(() => { this.expireRootResponse(nonce); }, this.approvalAckTimeoutMs);
    }
    this.txSend({ op: 'send_frame', frame });
    return { nonce };
  }

  /** Registers this device's deploy-signing public key with the updater, so a
   *  later `sendDeployResponse`'s inner signature has a key pinned to verify
   *  against. Signed with the ordinary enrolment key, the same as every other
   *  authority-bearing action here — `crates/proto/src/action.rs`'s
   *  `DeployEnroll` is verified at the identical boundary a `stop` or a
   *  `launch` is.
   *
   *  Superseding, not merely un-awaited: a second enroll tap replaces the
   *  first as the one this device is waiting a fingerprint for, the same way
   *  `sendBrowse` supersedes an outstanding browse.
   *
   *  Returns the nonce the frame went out under, echoed back on the
   *  fingerprint that answers it. */
  sendDeployEnroll(deployPub: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    this.pendingDeployEnrolls = new Map([[nonce, true]]);
    const body = signedBody(this.keys, {
      action: 'deploy_enroll', deploy_pub: deployPub, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.now(),
      type: 'deploy_enroll', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    return nonce;
  }

  /** Approves the staged build this device is currently showing: unwraps this
   *  device's deploy-signing key under the operator's PIN, signs the inner
   *  commitment `deployInnerString` defines with it, then wraps that in the
   *  ordinary outer envelope every other authority-bearing action here signs
   *  with the enrolment key — `proto::action::Deploy`'s own doc comment
   *  states why the two signatures are wholly separate layers.
   *
   *  Returns the nonce the frame went out under, or `null` when nothing was
   *  sent at all: no card is currently held, the card held answers a
   *  different `request_id` than the one being approved (the operator is
   *  acting on a card already superseded by a newer one), no deploy key has
   *  ever been enrolled on this device, or the PIN failed to unwrap it. A
   *  wrong PIN is therefore indistinguishable from "nothing to approve" at
   *  this layer — the caller already knows which one it is, since it is the
   *  one holding the card the PIN was typed under.
   *
   *  `bundle_sha256` and `serial` are never taken from a caller and never
   *  recomputed here: they are exactly what the most recently observed
   *  `deploy_card` frame said, held in `currentDeployCard` by
   *  `noteDeployCard` — the same fact the operator is looking at on screen. */
  async sendDeployResponse(requestId: string, pin: string): Promise<string | null> {
    const card = this.currentDeployCard;
    if (!card || card.requestId !== requestId) return null;
    const wrapped = await loadDeployKey();
    if (!wrapped) return null;
    const deployPriv = await unwrapDeployKey(wrapped, pin);
    if (!deployPriv) return null;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const inner = deployInnerString(requestId, card.bundleSha256, card.serial);
    const deploySig = deploySign(deployPriv, inner);
    const body = signedBody(this.keys, {
      action: 'deploy',
      request_id: requestId,
      bundle_sha256: card.bundleSha256,
      serial: card.serial,
      deploy_sig: deploySig,
      nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.now(),
      type: 'deploy_response', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    return nonce;
  }

  /** Asks for a named resident in `path`, creating it when `create`. Signed:
   *  this starts a process with write authority over that directory, so the
   *  action, path, creation flag, harness, name and coordinator choice all sit
   *  inside the signature. `can_spawn` is deliberately not part of a phone
   *  launch: coordinator capability does not authorize ordinary delegation.
   *
   *  `harness` goes in the payload beside them rather than on the frame around
   *  it. Nothing signs the frame, so a harness read from there would be a
   *  harness anything that can reach the link may choose — for a message whose
   *  whole purpose is to start a process with write authority. */
  sendLaunch(
    path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn,
  ): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // A blank name is no name: left out, the server names the launch after
    // its folder, where an empty string would be refused as an empty name.
    const named = name.trim();
    const body = signedBody(this.keys, {
      action: 'launch', path, create, harness, ...(named !== '' ? { name: named } : {}),
      // Who serves the model and which one, inside the signature for the
      // harness's reason: they decide what the started process runs.
      ...(on?.provider !== undefined ? { provider: on.provider } : {}),
      ...(on ? { harness_model: on.harnessModel } : {}),
      coordinator, nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.now(),
      type: 'launch', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireLaunch(nonce); }, this.launchAckTimeoutMs);
    this.pendingLaunches.arm(nonce, true, timer);
    this.emit({ kind: 'launch', nonce, state: 'pending' });
    return nonce;
  }

  private noteListing(frame: Frame): void {
    // Which browse this answers, decided before the body is validated: a
    // listing this app cannot read is still a listing about *some* folder, and
    // the sentence it produces would otherwise be captioned on whichever
    // folder the screen is on — the same defect as applying a stale listing
    // there.
    //
    // A nonce that is not the outstanding one answers a folder nobody is
    // looking at any more: a tap the operator has moved on from, or another
    // enrolled device's browse, since the control channel carries every
    // device's listings.
    //
    // No nonce at all is applied rather than dropped. That is a control plane
    // predating this correlation, and refusing it would leave the browse
    // screen blank against one. The echo is pinned on the server instead,
    // where a test can actually fail if it stops happening.
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce === 'string') {
      const r = correlate(this.pendingBrowse, nonce);
      if (!r.entry) return;
      this.pendingBrowse = r.pending as typeof this.pendingBrowse;
    }
    const parsed = parseListing(frame.body);
    if (!parsed.ok) {
      // Ignored rather than partly applied: half a listing is worse than
      // none, and the old `?? []` default let a wrong-typed `entries` sail
      // through into code that expected an array.
      this.emit({ kind: 'error', message: `a listing could not be read: ${parsed.reason}`, about: 'listing' });
      return;
    }
    const b = parsed.value;
    this.emit({
      kind: 'listing',
      path: b.path,
      parent: b.parent,
      entries: b.entries,
      ...(b.root !== undefined ? { root: b.root } : {}),
      ...(b.here_sessions !== undefined ? { here_sessions: b.here_sessions } : {}),
      ...(b.error !== undefined ? { error: b.error } : {}),
    });
  }

  /** Matches a `launch_ack` to the launch that asked for it. An ack for a
   *  nonce this device did not send is ignored rather than shown. */
  private noteLaunchAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    if (!parsed.ok) return; // same silent drop as an ack for a nonce nobody sent
    const { nonce, result, model_id } = parsed.value;
    if (this.pendingLaunches.take(nonce) === undefined) return;
    // `reason` is free text for display only — not part of the shared ack
    // shape `parseAck` checks — so it is read permissively here, the one
    // field this handler still trusts rather than validates.
    const reason = (frame.body as { reason?: unknown } | undefined)?.reason;
    this.emit({
      kind: 'launch', nonce, state: 'acknowledged',
      result: result as 'started' | 'refused' | undefined,
      ...(model_id !== undefined ? { modelId: model_id } : {}),
      ...(typeof reason === 'string' ? { reason } : {}),
    });
  }

  /** Asks for a stopped resident to be brought back on its own session,
   *  optionally carrying a first message. Signed for the same reason a launch
   *  is: it starts a process with write authority over a directory, and the
   *  model id and prompt sit inside the signature so neither can be changed
   *  in transit. Modelled on `sendLaunch`: nonce, signed body, an optimistic
   *  `pending` event, and an unacknowledged timeout so a resume the server
   *  never answers is reported as its own outcome. */
  sendResume(modelId: string, prompt?: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'resume', model_id: modelId, prompt, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'resume', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    // Starting a resident back up takes the same shape as a launch — a
    // systemd unit coming up and a harness process starting before the
    // control plane can answer — so this reuses the launch deadline rather
    // than the shorter one a stop gets.
    const timer = setTimeout(() => { this.expireResume(nonce); }, this.launchAckTimeoutMs);
    this.pendingResumes.arm(nonce, { modelId }, timer);
    this.emit({ kind: 'resume', modelId, nonce, state: 'pending' });
    return nonce;
  }

  /** Matches a `resume_ack` to the resume that asked for it. An ack for a
   *  nonce this device did not send resolves nothing, same as a stop_ack. */
  private noteResumeAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    if (!parsed.ok) return; // same silent drop as an ack for a nonce nobody sent
    const { nonce, result } = parsed.value;
    const entry = this.pendingResumes.take(nonce);
    if (!entry) return;
    this.emit({
      kind: 'resume', modelId: entry.modelId, nonce,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  sendStop(modelId: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // The mode is inside the signed payload so it cannot be downgraded or
    // escalated in transit. The app only ever asks for 'stop' now —
    // Interrupt stays in the wire protocol for the CLI — so it is not a
    // parameter here, but the control plane still expects the field.
    const mode: StopMode = 'stop';
    const body = signedBody(this.keys, {
      action: 'stop', model_id: modelId, mode, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'stop', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    // Tracked from the moment it goes out. An ack that never arrives is the
    // signal the server side is built around — it never drops one — so its
    // absence is reported as its own outcome rather than left as a request the
    // user has no answer to.
    const timer = setTimeout(() => { this.expireStop(nonce); }, this.stopAckTimeoutMs);
    this.pendingStops.arm(nonce, { modelId, mode }, timer);
    this.emit({ kind: 'stop', modelId, nonce, mode, state: 'pending' });
    return nonce;
  }
  /** Asks for a stopped session to be removed from the registry. Signed for
   *  the same reason a stop is: the action and model id sit inside the
   *  signature so neither can be changed in transit. Modelled on `sendStop`:
   *  nonce, an optimistic `pending` event, and the same ack-timeout deadline,
   *  since a forget that is never answered must not sit as a spinner over a
   *  session the user already believes is gone. */
  sendForget(modelId: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'forget', model_id: modelId, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'forget', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireForget(nonce); }, this.stopAckTimeoutMs);
    this.pendingForgets.arm(nonce, { modelId }, timer);
    this.emit({ kind: 'forget', modelId, nonce, state: 'pending' });
    return nonce;
  }

  /** Asks the control plane to retire a selection of any size. Duplicate ids
   *  are removed in first-seen order. A selection larger than one signed
   *  request (`MAX_IDS_PER_REQUEST`) is cut, in the order given, into batches
   *  sent one at a time: the next goes only once the server has answered the
   *  last, so a parent in a later batch is reached after the children an
   *  earlier one removed. The caller orders the ids deepest first for that.
   *  The app sees one removal throughout — one pending event under the first
   *  batch's nonce, then one answer carrying every batch's results, or one
   *  silence if any batch goes unanswered, after which nothing more is sent. */
  sendForgetMany(modelIds: readonly string[]): string {
    const ids = [...new Set(modelIds)];
    if (ids.length === 0) return '';
    const batches: string[][] = [];
    for (let at = 0; at < ids.length; at += MAX_IDS_PER_REQUEST) {
      batches.push(ids.slice(at, at + MAX_IDS_PER_REQUEST));
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const operation = { nonce, modelIds: ids, batches };
    if (this.pendingForgetMany.size === 0 && this.forgetManyQueue.length === 0) {
      this.startForgetManyOperation(operation);
    } else {
      this.forgetManyQueue.push(operation);
    }
    this.emit({ kind: 'forget-many', modelIds: ids, nonce, state: 'pending' });
    return nonce;
  }

  private startForgetManyOperation(operation: {
    readonly nonce: string; readonly modelIds: readonly string[];
    readonly batches: readonly (readonly string[])[];
  }): void {
    const [first, ...next] = operation.batches;
    if (!first) return;
    this.sendForgetManyBatch(first, operation, next, [], operation.nonce);
  }

  private startNextForgetManyOperation(): void {
    if (this.pendingForgetMany.size !== 0) return;
    if (this.forgetManyQueue.length === 0) return;
    if (!this.transport || !this.session) {
      this.settleQueuedForgetManyUnacknowledged();
      return;
    }
    const next = this.forgetManyQueue[0]!;
    try {
      this.startForgetManyOperation(next);
      this.forgetManyQueue.shift();
    } catch {
      // The operation was accepted and reported pending while it waited
      // behind another one. It must therefore settle through an event, not
      // escape as an asynchronous throw from the previous operation's timer.
      this.settleQueuedForgetManyUnacknowledged();
    }
  }

  private settleQueuedForgetManyUnacknowledged(): void {
    const queued = this.forgetManyQueue;
    this.forgetManyQueue = [];
    for (const operation of queued) {
      this.emit({ kind: 'forget-many', modelIds: operation.modelIds,
        nonce: operation.nonce, state: 'unacknowledged' });
    }
  }

  private sendForgetManyBatch(
    batch: readonly string[],
    operation: { readonly nonce: string; readonly modelIds: readonly string[] } | undefined,
    next: readonly (readonly string[])[],
    results: readonly { model_id: string; result: string }[],
    chosenNonce?: string,
  ): string {
    const nonce = chosenNonce ?? hex(crypto.getRandomValues(new Uint8Array(8)));
    const op = operation ?? { nonce, modelIds: [batch, ...next].flat() };
    const body = signedBody(this.keys, {
      action: 'forget_many', model_ids: batch, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: '', seq: 0, ts: this.now(),
      type: 'forget_many', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireForgetMany(nonce); }, this.stopAckTimeoutMs);
    this.pendingForgetMany.set(nonce, { modelIds: batch, timer, operation: op, next, results });
    return nonce;
  }

  /** Whether a forget this device sent for `modelId` is still unanswered.
   *
   *  The caller cannot work this out for itself: what the app remembers about
   *  an outcome is tied to the screen that asked for it and is dropped when
   *  that screen closes, while the ask itself stays out on the wire until it
   *  is acked or times out. Asking again in that window sends a second signed
   *  forget for a session the first one is very likely removing, and the
   *  daemon — correctly — answers the loser of that race `not-found`. */
  hasPendingForget(modelId: string): boolean {
    for (const [, p] of this.pendingForgets.entries()) if (p.modelId === modelId) return true;
    return false;
  }

  /** Matches a `forget_ack` to the forget that asked for it. An ack for a
   *  nonce this device did not send resolves nothing, same as a stop_ack. */
  private noteForgetAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    if (!parsed.ok) return; // same silent drop as an ack for a nonce nobody sent
    const { nonce, result } = parsed.value;
    const entry = this.pendingForgets.take(nonce);
    if (!entry) return;
    this.emit({
      kind: 'forget', modelId: entry.modelId, nonce,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  /** Correlates a bulk acknowledgement before the raw frame is published to
   *  app state. Foreign/duplicate result ids are ignored; only the first
   *  result for an id actually requested may settle this operation. */
  private noteForgetManyAck(frame: Frame): void {
    const parsed = parseForgetManyAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, results } = parsed.value;
    const r = correlate(this.pendingForgetMany, nonce);
    if (!r.entry) return;
    this.pendingForgetMany = r.pending as typeof this.pendingForgetMany;
    clearTimeout(r.entry.timer);
    const requested = new Set(r.entry.modelIds);
    const seen = new Set<string>();
    const ordered = results.filter((result) => {
      if (!requested.has(result.model_id) || seen.has(result.model_id)) return false;
      seen.add(result.model_id);
      return true;
    });
    const { operation, next } = r.entry;
    const gathered = [...r.entry.results, ...ordered];
    if (next.length > 0) {
      const [batch, ...rest] = next;
      this.sendForgetManyBatch(batch!, operation, rest, gathered);
      return;
    }
    this.emit({
      kind: 'forget-many', modelIds: operation.modelIds, nonce: operation.nonce,
      state: 'acknowledged', results: gathered,
    });
    this.startNextForgetManyOperation();
  }

  /** Requests one measured native adapter cancellation for the exact
   *  activation the activity row exposed. Duplicate pending requests for the
   *  same native id and generation are not emitted; a new activation is a
   *  separate cancellation target even while an old acknowledgement is owed. */
  sendCancelNative(modelId: string, nativeGeneration: number): string | null {
    for (const [, pending] of this.pendingNativeCancels.entries()) {
      if (pending.modelId === modelId && pending.nativeGeneration === nativeGeneration) return null;
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'cancel_native', model_id: modelId, native_generation: nativeGeneration,
      nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'cancel_native', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireNativeCancel(nonce); }, this.stopAckTimeoutMs);
    this.pendingNativeCancels.arm(nonce, { modelId, nativeGeneration }, timer);
    this.emit({ kind: 'native-cancel', modelId, nativeGeneration, nonce, state: 'pending' });
    return nonce;
  }

  private noteCancelNativeAck(frame: Frame): void {
    const parsed = parseCancelNativeAck(frame.body);
    if (!parsed.ok) return;
    const ack = parsed.value;
    const entry = this.pendingNativeCancels.take(ack.nonce, (pending) =>
      pending.modelId === ack.model_id && pending.nativeGeneration === ack.native_generation);
    if (!entry) return;
    this.emit({
      kind: 'native-cancel', modelId: entry.modelId,
      nativeGeneration: entry.nativeGeneration, nonce: ack.nonce,
      state: 'acknowledged', result: ack.result,
    });
  }

  /** Answers one request a resident is blocked on.
   *
   *  Signed, and built the same way a stop is: the action is read from inside
   *  the signature, so a payload signed for one action cannot be re-kinded
   *  into another — a stop's payload delivered as an `approval_response` is
   *  refused, and answered with nothing at all. That silence is why this
   *  tracks a deadline rather than only an ack.
   *
   *  `suggestion` is put on the wire exactly as it was received. The control
   *  plane forwards only an offer equal to one the request itself made, so
   *  anything reshaped here becomes an allow that carries no rule — a "don't
   *  ask again" that keeps asking. */
  sendApproval(modelId: string, requestId: string, decision: ApprovalDecision, targetKind?: 'write_grant'): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.keys, {
      action: 'approval_response',
      model_id: modelId,
      request_id: requestId,
      decision: decision.decision,
      ...(targetKind === 'write_grant' ? { target_kind: 'write_grant' } : {}),
      // Absent rather than empty where they do not apply: the control plane
      // reads `reply` only on an answer and `suggestion` only on an allow. A
      // reply that is blank *and* carries no note is refused rather than
      // reinterpreted — the ack says `invalid`, the card stays pending and the
      // model is told nothing, because an answer with nothing in it at all is a
      // malfunction and not a decision. A blank reply *with* a note is a
      // decision: the operator declined every option in their own words. The
      // card's Send is what keeps the empty case off the wire.
      ...(decision.reply !== undefined ? { reply: decision.reply } : {}),
      // Its own field, never folded into `reply`. The server hands it to the
      // harness adapters still apart, which is the whole point: `reply` is
      // split at `", "` to decide which tapped label answered which question,
      // and a note in there becomes fragments, one of which may equal an
      // option's label.
      ...(decision.note !== undefined ? { note: decision.note } : {}),
      ...(decision.suggestion !== undefined ? { suggestion: decision.suggestion } : {}),
      nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'approval_response', content_type: 'application/json', body,
    };
    this.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireApproval(nonce); }, this.approvalAckTimeoutMs);
    this.pendingApprovals.arm(nonce, { modelId, requestId }, timer);
    this.emit({ kind: 'approval', modelId, requestId, nonce, state: 'pending' });
    return nonce;
  }

  /** Matches an `approval_ack` to the decision that asked for it. An ack for a
   *  nonce this device did not send resolves nothing: another phone answering
   *  the same card must not settle this one's request, and must not take the
   *  buttons off a card whose own decision is still out on the wire. */
  private noteApprovalAck(frame: Frame): void {
    const parsed = parseApprovalAck(frame.body);
    if (!parsed.ok) return; // same silent drop as an ack for a nonce nobody sent
    const { nonce, request_id, result } = parsed.value;
    // The nonce is unique to one decision, so an ack naming a different
    // request under it is not an answer to anything this device asked. Left
    // pending rather than attributed to the card it names: the deadline will
    // report it honestly as unanswered.
    const entry = this.pendingApprovals.take(nonce, (p) => p.requestId === request_id);
    if (!entry) return;
    this.emit({
      kind: 'approval', modelId: entry.modelId, requestId: entry.requestId, nonce,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  /** Says whether this device wants to be woken for a session.
   *
   *  Unsigned, in the same class as `chat`: it is self-affecting — it changes
   *  only where this device's own alerts go, creating nothing and destroying
   *  nothing — and the daemon takes the device from the Noise session rather
   *  than from the body, so this frame cannot speak for anybody else.
   *
   *  No ack tracking, unlike a stop or a forget. The server answers every
   *  write with the set it actually stored, as a `notify_state` frame, and the
   *  bell is drawn from that: a write that did not land shows as a bell that
   *  did not move, rather than as an outcome to correlate by nonce. */
  sendNotify(modelId: string, on: boolean): void {
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.now(),
      type: 'notify', content_type: 'application/json', body: { model_id: modelId, on },
    };
    this.txSend({ op: 'send_frame', frame });
  }

  /** Sends a chat, and returns the nonce it went out under — the
   *  correlation a `chat_ack` needs to be attributed to this send rather
   *  than to whichever chat the app last has in mind, the same way a
   *  `stop`'s nonce works. Not itself tracked here (unlike `sendStop`'s
   *  `pendingStops`): a chat is unsigned, and its receipt is timed by the
   *  app rather than here, so there is nothing for this connection to hold
   *  open. The app keeps the nonce, alongside what it sent, until an ack
   *  answers it or `CHAT_RECEIPT_TIMEOUT_MS` (`model/chat.ts`) passes.
   *
   *  Returns `null` when there is no link to send it on — down, or
   *  reconnecting. Nothing is held for later: a message the operator slid
   *  Send on with no link is reported as not delivered, never sent on its own
   *  once the link returns. */
  sendChat(modelId: string, text: string, nativeGeneration?: number): string | null {
    if (!this.transport || !this.session) return null;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const frame: Frame = {
      v: PROTO_V, channel: `chat/${modelId}`, model_id: modelId, seq: 0, ts: this.now(),
      type: 'chat', content_type: 'text/plain', body: {
        text, nonce,
        ...(nativeGeneration !== undefined ? { native_generation: nativeGeneration } : {}),
      },
    };
    this.txSend({ op: 'send_frame', frame });
    return nonce;
  }

  noteHeartbeat(): void {
    if (this.hbTimer) clearTimeout(this.hbTimer);
    if (this.hbLost) { this.hbLost = false; this.emit({ kind: 'heartbeat-ok' }); }
    this.hbTimer = setTimeout(() => { this.hbLost = true; this.emit({ kind: 'heartbeat-lost' }); }, this.heartbeatTimeoutMs);
  }
  /** A `request_refused`: the server could not carry out a command this
   *  device sent, and had no answer of that command's own kind to give.
   *  `true` for every frame of the kind, so none reaches the rejoin, the cache
   *  or the model: it carries `seq: 0` on `control`, a position no log gave
   *  it. One that will not parse ends nothing, and the deadline speaks. */
  private noteRequestRefused(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'request_refused') return false;
    const parsed = parseRequestRefused(frame.body);
    if (parsed.ok) this.expireNow(parsed.value.nonce);
    return true;
  }

  /** Ends whichever pending request holds `nonce`, with the outcome that
   *  request's own deadline gives, and says whether one did. Each family
   *  answers only for a nonce it holds, so at most one acts. A refusal is
   *  this device learning early what its deadline would have told it later,
   *  which is why no family has an outcome of its own for it. */
  private expireNow(nonce: string): boolean {
    return this.expireStop(nonce)
      || this.expireCompact(nonce)
      || this.expireHarnessModel(nonce)
      || this.expireLaunch(nonce)
      || this.expireResume(nonce)
      || this.expireForget(nonce)
      || this.expireForgetMany(nonce)
      || this.expireApproval(nonce)
      || this.expireNativeCancel(nonce)
      || this.expireRevoke(nonce)
      || this.expireFinishedChildren(nonce)
      || this.expireResolvePaths(nonce)
      || this.expireRead(nonce)
      || this.expirePreview(nonce)
      || this.expireFoundTranscript(nonce)
      || this.expireLaunchModels(nonce)
      || this.expireAppOpen(nonce)
      || this.expireRootResponse(nonce)
      || this.expireDeployEnroll(nonce);
  }

  // Each of these is one family's deadline: what its timer does when it fires,
  // and what a refusal naming its nonce does at once. Each returns false when
  // the family does not hold `nonce`.

  private expireStop(nonce: string): boolean {
    const entry = this.pendingStops.take(nonce);
    if (!entry) return false;
    this.emit({ kind: 'stop', modelId: entry.modelId, nonce, mode: entry.mode, state: 'unacknowledged' });
    return true;
  }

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

  private expireLaunch(nonce: string): boolean {
    if (this.pendingLaunches.take(nonce) === undefined) return false;
    this.emit({ kind: 'launch', nonce, state: 'unacknowledged' });
    return true;
  }

  private expireResume(nonce: string): boolean {
    const entry = this.pendingResumes.take(nonce);
    if (!entry) return false;
    this.emit({ kind: 'resume', modelId: entry.modelId, nonce, state: 'unacknowledged' });
    return true;
  }

  private expireForget(nonce: string): boolean {
    const entry = this.pendingForgets.take(nonce);
    if (!entry) return false;
    this.emit({ kind: 'forget', modelId: entry.modelId, nonce, state: 'unacknowledged' });
    return true;
  }

  /** `nonce` is the batch's, as it went on the wire. The removal it belongs
   *  to ends under the operation's own nonce, as its deadline ends it, and
   *  the next queued removal starts. */
  private expireForgetMany(nonce: string): boolean {
    const entry = this.pendingForgetMany.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingForgetMany.delete(nonce);
    this.emit({
      kind: 'forget-many', modelIds: entry.operation.modelIds, nonce: entry.operation.nonce,
      state: 'unacknowledged',
    });
    this.startNextForgetManyOperation();
    return true;
  }

  private expireApproval(nonce: string): boolean {
    const entry = this.pendingApprovals.take(nonce);
    if (!entry) return false;
    this.emit({
      kind: 'approval', modelId: entry.modelId, requestId: entry.requestId, nonce, state: 'unacknowledged',
    });
    return true;
  }

  private expireNativeCancel(nonce: string): boolean {
    const entry = this.pendingNativeCancels.take(nonce);
    if (!entry) return false;
    this.emit({
      kind: 'native-cancel', modelId: entry.modelId, nativeGeneration: entry.nativeGeneration, nonce,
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

  private expireRead(nonce: string): boolean {
    const entry = this.pendingReads.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingReads.delete(nonce);
    // Dropped, not sent: a follow-up going out the moment this device learns
    // the server has gone silent would re-arm a spinner over a screen that was
    // just told the read failed.
    this.queuedRead = null;
    this.emit({ kind: 'read-unanswered', modelId: entry.modelId, path: entry.path });
    return true;
  }

  private expirePreview(nonce: string): boolean {
    const entry = this.pendingPreviews.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingPreviews.delete(nonce);
    this.emit({ kind: 'preview-unanswered', modelId: entry.modelId, path: entry.path });
    return true;
  }

  private expireFoundTranscript(nonce: string): boolean {
    const entry = this.pendingFound.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingFound.delete(nonce);
    this.emit({ kind: 'found-transcript-unanswered', foundId: entry.foundId, nonce });
    return true;
  }

  private expireLaunchModels(nonce: string): boolean {
    const entry = this.pendingLaunchModels.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingLaunchModels.delete(nonce);
    this.emit({ kind: 'launch-models-unanswered', nonce });
    return true;
  }

  private expireAppOpen(nonce: string): boolean {
    const entry = this.pendingApps.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingApps.delete(nonce);
    this.emit({ kind: 'app-unanswered', modelId: entry.modelId, path: entry.path, nonce });
    return true;
  }

  /** Only a decline has a deadline, and only a decline is ended here. An
   *  approval may have started a command that runs for many minutes, and the
   *  updater always publishes how it ended, so a refusal naming one is
   *  consumed and the card goes on waiting for that result. */
  private expireRootResponse(nonce: string): boolean {
    const pending = this.pendingRootResponse;
    if (pending?.nonce !== nonce) return false;
    if (this.rootResponseTimer === null) return true;
    this.settleRootResponse();
    this.emit({ kind: 'root-unanswered', requestId: pending.requestId, nonce });
    return true;
  }

  /** The enrolment's deadline is the app's, not this connection's, so this
   *  only says which ceremony ended; the app gives it that deadline's
   *  outcome. */
  private expireDeployEnroll(nonce: string): boolean {
    if (!this.pendingDeployEnrolls.has(nonce)) return false;
    this.pendingDeployEnrolls.delete(nonce);
    this.emit({ kind: 'deploy-enroll-unanswered', nonce });
    return true;
  }

  dispose(): void {
    this.disposed = true;
    this.settleRootResponse();
    for (const owner of this.requestLifetimeOwners) owner.cancelAll();
    for (const { timer } of this.pendingFinished.values()) clearTimeout(timer);
    this.pendingFinished.clear();
    for (const { timer } of this.pendingForgetMany.values()) clearTimeout(timer);
    this.pendingForgetMany.clear();
    this.forgetManyQueue = [];
    for (const { timer } of this.pendingLaunchModels.values()) clearTimeout(timer);
    this.pendingLaunchModels.clear();
    for (const { timer } of this.pendingReads.values()) clearTimeout(timer);
    this.pendingReads.clear();
    for (const { timer } of this.pendingPreviews.values()) clearTimeout(timer);
    this.pendingPreviews.clear();
    for (const { timer } of this.pendingApps.values()) clearTimeout(timer);
    this.pendingApps.clear();
    for (const { timer } of this.pendingFound.values()) clearTimeout(timer);
    this.pendingFound.clear();
    if (this.usageTimer) { clearTimeout(this.usageTimer); this.usageTimer = null; }
    this.pendingDictations.clear();
    this.pendingDeployEnrolls.clear();
    if (this.hbTimer) clearTimeout(this.hbTimer);
    if (this.reconnectTimer) { clearTimeout(this.reconnectTimer); this.reconnectTimer = null; }
    this.pairingTransport?.close();
    this.pairingTransport = null;
    this.transport?.close();
  }
}
