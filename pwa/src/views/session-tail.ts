import { el, dismissible } from './parts.js';
import type { Handlers, Harness, ApprovalStatus } from './types.js';
import type { Frame } from '../wire.js';
import { isNativeReceipt, toTraceItems, type ApprovalOutcome, type TraceItem } from '../trace.js';
import { stoppedDivider } from './session-status.js';
import { conversationChannel } from '../model/workspaces.js';
import { noteMessage } from '../model/path-links.js';
import {
  GAP_PAGE, traceRow, chatFailureRow, restageCoordinatorRow, notePathMessages, refreshPathBubbles, type TraceContext, type SessionState,
} from './session-parts.js';
import { preserveCoordinatorStage } from '../model/trace.js';
import { DEFAULT_DISPLAY_PREFS, type DisplayPrefs } from '../store.js';

/** The signature holds every input the tail renders. A comparison in
 * `refreshTail` skips row replacement when none changed. Destroying a node
 * between pointer-down and click loses the tap, especially on single-select
 * approval cards that submit immediately. Activity maps must not trigger
 * that replacement unless a rendered input changed.
 *
 * Compare handlers by identity because row and gap listeners capture them.
 * The cache rejects duplicate sequences instead of replacing frames and
 * joins multipart records into new objects before insertion. Compare these
 * immutable frames by identity and order: backfilling a full ring can change
 * its middle without changing its length or last sequence. Approval cards
 * read lifecycle state to determine whether they can be answered and why
 * they cannot. Compare that state and the decision statuses, flattened to
 * a string. Include gap text, chat failures, the rendered stopped divider
 * (which depends on mode and the render clock), harness, coordinator stages,
 * child names, native-child status and display preferences.
 *
 * Keep unsubmitted choices and typed answers on their existing nodes.
 * Including them in the signature would rebuild cards on every selection or
 * keystroke. */
interface TailSignature {
  modelId: string;
  h: Handlers;
  frames: readonly Frame[];
  gapCount: number | null;
  stateWord: string;
  approvals: string;
  chat: string | null;
  divider: string | null;
  /** Trace frames can precede the activity row that identifies their harness.
   * Include the harness so receiving that row reparses the same frame
   * objects instead of leaving their initial unrecognised rendering on
   * screen. */
  harness: Harness;
  /** Coordinator stages can change without replacing frames. Include stable
   * message/stage pairs so the tail redraws from the existing projection. Do
   * not introduce another owner for delivery state. */
  coordinatorMessages: string;
  /** Child names may arrive after their links. Redraw links when the
   * corresponding activity rows supply names. */
  childNames: string;
  /** Only native-child panes draw child receipts. Their activity rows can
   * arrive after receipts that initially rendered nothing. */
  nativeChild: boolean;
  /** Both preferences change existing rows: message formatting changes model
   * bubbles, and thinking animation controls Codex reasoning rows. Compare
   * them even when the frames are unchanged. */
  formatMessages: boolean;
  thinkingAnimation: boolean;
}

/** Only immediate children can be opened by typed links in this conversation. */
function childNamesOf(modelId: string, state: SessionState): Map<string, string> {
  const names = new Map<string, string>();
  for (const row of state.allModels ?? []) if (row.parent_id === modelId) names.set(row.id, row.name);
  return names;
}

function childNamesKey(names: ReadonlyMap<string, string>): string {
  return JSON.stringify([...names].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
}

/** A rendered item and the source sequences combined into it. Delegation
 * folding combines only consecutive links to one exact child, never generic
 * list links. The newest item supplies the status and the count records
 * repeats. */
interface TailRow {
  item: TraceItem; ts: number; key: string; seqs?: number[];
  /** Source sequences for a coordinator message, oldest first. See
   * `foldCoordinatorMessages`. */
  messageSeqs?: number[];
}

function seqOf(key: string): number {
  return Number(key.slice(0, key.indexOf(':')));
}

function coalesceDelegations(rows: TailRow[]): TailRow[] {
  const out: TailRow[] = [];
  for (const row of rows) {
    const last = out[out.length - 1];
    if (row.item.kind === 'nativeDelegation' && row.item.childIds.length === 1
      && last?.item.kind === 'nativeDelegation' && last.item.childIds.length === 1
      && last.item.childIds[0] === row.item.childIds[0]) {
      const seqs = [...(last.seqs ?? [seqOf(last.key)]), seqOf(row.key)];
      out[out.length - 1] = {
        ...row, seqs, item: { ...row.item, coalesced: seqs.length - 1 },
      };
      continue;
    }
    out.push(row);
  }
  return out;
}

/** Delivery-stage records share a `message_id` on every participant's trace.
 * Render one row at the first retained record, with the latest stage under
 * the projection's forward-only rule. Rendering each record would repeat the
 * same message and final label several times.
 *
 * The splice path updates that row in place. Record its source sequences in
 * `MESSAGE_SEQS` so eviction of the first source, while later sources
 * remain, forces a full draw at the new first source's position. */
function foldCoordinatorMessages(rows: TailRow[]): TailRow[] {
  const out: TailRow[] = [];
  const at = new Map<string, number>();
  for (const row of rows) {
    if (row.item.kind !== 'coordinatorMessage') { out.push(row); continue; }
    const index = at.get(row.item.messageId);
    if (index === undefined) {
      at.set(row.item.messageId, out.length);
      out.push({ ...row, messageSeqs: [seqOf(row.key)] });
      continue;
    }
    const first = out[index]!;
    if (first.item.kind !== 'coordinatorMessage') continue;
    const stage = preserveCoordinatorStage(first.item.stage, row.item.stage) ? first.item.stage : row.item.stage;
    out[index] = {
      ...first, item: { ...first.item, stage }, messageSeqs: [...first.messageSeqs!, seqOf(row.key)],
    };
  }
  return out;
}

const MESSAGE_SEQS = 'data-message-seqs';

function messageSeqsOf(row: Element): number[] {
  const absorbed = row.getAttribute(MESSAGE_SEQS);
  if (absorbed !== null) return absorbed.split(',').map(Number);
  return [seqOf(row.getAttribute('data-key') ?? '0:0')];
}

/** The attribute records the sequences combined into a delegation row so
 * eviction can trim it to the same result as a full draw of the retained
 * frames. */
const DELEGATION_SEQS = 'data-delegation-seqs';

function drawRow(row: TailRow, ctx: TraceContext): HTMLElement {
  const node = traceRow(row.item, row.ts, { ...ctx, seq: seqOf(row.key) });
  node.setAttribute('data-key', row.key);
  if (row.seqs && row.seqs.length > 1) node.setAttribute(DELEGATION_SEQS, row.seqs.join(','));
  if (row.messageSeqs && row.messageSeqs.length > 1) node.setAttribute(MESSAGE_SEQS, row.messageSeqs.join(','));
  return node;
}

/** The index `at` locates the complete record within `state.frames` for
 * comparisons with neighbouring records. */
function conversationItems(frame: Frame, at: number, modelId: string, state: SessionState): TraceItem[] {
  const traceChannel = `trace/${modelId}`;
  // Older servers stored unidentified records and attribution diagnostics on
  // the owner's unidentified channel. Render them only in that channel's
  // Unidentified sub-agent view, preserving diagnostics as notes.
  if (frame.type === 'native_unattributed' || frame.type === 'native_attribution_diagnostic') {
    if (!frame.channel.startsWith('native-unattributed/')) return [];
    const body = frame.body as Record<string, unknown> | null;
    if (frame.type === 'native_attribution_diagnostic') {
      return typeof body?.diagnostic === 'string' ? [{ kind: 'note', text: body.diagnostic }] : [];
    }
    return toTraceItems(body?.raw ?? frame.body, harnessOf(state));
  }
  if (frame.type === 'native_resolution') {
    // Only the child's own trace resolution contains an attributed raw
    // record, and only a native-child pane renders it. The owner's
    // `resolved_to` marker contains no raw record and renders nothing.
    // Preserve the envelope fields `event_id`, `raw`, `folds_fallback` and
    // `diagnostic` so a folded `native/delegation-detail` parses like a
    // direct receipt.
    if (frame.channel !== traceChannel || state.native === undefined
      || frame.body === null || typeof frame.body !== 'object') return [];
    const body = frame.body as Record<string, unknown>;
    if (typeof body.event_id !== 'string' || body.resolved_to !== undefined
      || typeof body.folds_fallback !== 'boolean' || body.raw === undefined || body.raw === null) return [];
    const receipt = {
      event_id: body.event_id, raw: body.raw, folds_fallback: body.folds_fallback,
      diagnostic: body.diagnostic ?? null,
    };
    return toTraceItems(isNativeReceipt(receipt) ? receipt : body.raw, harnessOf(state));
  }
  if (frame.type === 'native_source_unverified') {
    if (frame.channel !== traceChannel || frame.body === null || typeof frame.body !== 'object') return [];
    const body = frame.body as Record<string, unknown>;
    if (typeof body.event_id !== 'string' || typeof body.diagnostic !== 'string') {
      return toTraceItems(frame.body, harnessOf(state));
    }
    return [{
      kind: 'nativeSourceUnverified', eventId: body.event_id,
      diagnostic: body.diagnostic, ...(body.raw !== undefined ? { raw: body.raw } : {}),
    }];
  }
  // Sub-agent messages flooded the main conversation. Render native receipts
  // (transcript, inter-agent messages, delegation details and routed
  // notifications) only in the native child's own trace
  // pane. Check the envelope, not the method: displaying them in a parent's
  // conversation would duplicate child traffic there. Reject other channels
  // in every pane.
  if (isNativeReceipt(frame.body) && (state.native === undefined || frame.channel !== traceChannel)) return [];
  if (repeatsLastMessage(frame, at, state)) return [];
  return applyCoordinatorProjection(toTraceItems(frame.body, harnessOf(state)), state);
}

function drawnFrameItems(frame: Frame, at: number, modelId: string, state: SessionState): TraceItem[] {
  return drawnItems(conversationItems(frame, at, modelId, state), displayOf(state).thinkingAnimation);
}

/** Resolve thinking signals here, separately from parsing. Claude signals
 * never render rows. With animation on, Codex reasoning also renders
 * nothing. With animation off, render raw Codex reasoning except its
 * `started` phase, so a completed item produces only one row. Unstamped
 * stored items still render.
 *
 * Apply the rule recursively to imported records, child transcripts and peer
 * turns. Drop wrappers whose contents all disappear, but retain wrappers
 * that were already empty. */
export function drawnItems(items: readonly TraceItem[], thinkingAnimation: boolean): TraceItem[] {
  const out: TraceItem[] = [];
  for (const item of items) {
    const drawn = drawnItem(item, thinkingAnimation);
    if (drawn !== null) { out.push(drawn); continue; }
    // If the imported record's final item is hidden, transfer its unanswered
    // mark to the last rendered imported item.
    const last = out[out.length - 1];
    if (item.kind === 'imported' && item.unanswered && last?.kind === 'imported') {
      out[out.length - 1] = { ...last, unanswered: true };
    }
  }
  return out;
}

function drawnItem(item: TraceItem, thinkingAnimation: boolean): TraceItem | null {
  switch (item.kind) {
    case 'thinkingSignal':
      if (item.source !== 'codex-reasoning' || thinkingAnimation || item.phase === 'started') return null;
      return { kind: 'raw', text: JSON.stringify(item.raw) };
    case 'imported': {
      const inner = drawnItem(item.item, thinkingAnimation);
      if (inner === null) return null;
      return inner === item.item ? item : { ...item, item: inner };
    }
    case 'nativeClaudeHistory':
    case 'nativePeerTurn': {
      if (item.items.length === 0) return item;
      const inner = drawnItems(item.items, thinkingAnimation);
      return inner.length === 0 ? null : { ...item, items: inner };
    }
    default:
      return item;
  }
}

/** Gears appear only for a running session whose newest relevant record
 * contains only thinking signals. Skip records hidden by the conversation
 * projection, including rate-limit updates, child receipts in the parent
 * pane and wrapped historical signals.
 *
 * A Codex operator echo is stored after the write to the shim succeeds. The
 * shim may trace reasoning before that echo is appended, so skip one such
 * echo and inspect the nearest relevant record. Both started and completed
 * reasoning can indicate work until the ordered `codex_turn_completed`
 * marker arrives.
 *
 * Check turn boundaries before skipping hidden records: even a duplicate
 * Claude `result` stops the gears. The hidden Codex completion marker also
 * stops them without a visible reply. Older stored traces have no
 * retroactive boundary and may retain gears until a later record arrives or
 * the session stops. */
export function isThinkingNow(modelId: string, state: SessionState): boolean {
  if (state.stateWord !== 'running') return false;
  let behindCodexOperatorEcho = false;
  for (let at = state.frames.length - 1; at >= 0; at -= 1) {
    const frame = state.frames[at]!;
    const body = frame.body as Record<string, unknown> | null;
    if (body !== null && typeof body === 'object' && body.type === 'result') return false;
    if (body !== null && typeof body === 'object'
      && body.type === 'tunel' && body.subtype === 'codex_turn_completed'
      && typeof body.turn_id === 'string') return false;
    const items = conversationItems(frame, at, modelId, state)
      .filter((item) => item.kind === 'thinkingSignal' || drawnItem(item, true) !== null);
    if (items.length === 0) continue;
    if (!behindCodexOperatorEcho && state.harness === 'codex'
      && body?.type === 'user' && body.tunel_origin === 'operator') {
      behindCodexOperatorEcho = true;
      continue;
    }
    if (behindCodexOperatorEcho) {
      return items.every((item) => item.kind === 'thinkingSignal'
        && item.source === 'codex-reasoning');
    }
    return items.every((item) => item.kind === 'thinkingSignal');
  }
  return false;
}

/** Claude success results commonly repeat the final assistant text. Compare
 * trimmed text with the nearest assistant text before the preceding `result`
 * or `user` boundary. These frames are complete records, rejoined before
 * caching.
 *
 * A result loaded without its earlier message still renders. Loading the
 * earlier page replaces the frames and rechecks the duplicate on a full
 * redraw. Other result types and results without text remain visible. */
function repeatsLastMessage(frame: Frame, at: number, state: SessionState): boolean {
  const body = frame.body as Record<string, unknown> | null;
  if (body === null || typeof body !== 'object' || body.type !== 'result'
    || body.subtype !== 'success' || typeof body.result !== 'string') return false;
  const said = body.result.trim();
  for (let i = at - 1; i >= 0; i -= 1) {
    const earlier = state.frames[i]!.body as Record<string, unknown> | null;
    if (earlier === null || typeof earlier !== 'object') continue;
    if (earlier.type === 'result' || earlier.type === 'user') return false;
    if (earlier.type !== 'assistant') continue;
    const items = toTraceItems(earlier, harnessOf(state));
    for (let j = items.length - 1; j >= 0; j -= 1) {
      const item = items[j]!;
      if (item.kind === 'text' && item.role === 'assistant') return item.text.trim() === said;
    }
  }
  return false;
}

/** Substitute only the folded delivery stage, preserving raw frame content.
 * The projection is monotonic across replay, so an older frame cannot
 * regress harness acceptance to transport acceptance. */
function applyCoordinatorProjection(items: TraceItem[], state: SessionState): TraceItem[] {
  if (!state.coordinatorMessages?.size) return items;
  return items.map((item) => {
    if (item.kind !== 'coordinatorMessage') return item;
    const projection = state.coordinatorMessages!.get(item.messageId);
    return projection ? { ...item, stage: projection.stage } : item;
  });
}

/** Cache the drawn signature and approval outcomes. Outcomes require parsing
 * the entire trace, whereas splicing must cost only the changed records. An
 * arriving outcome forces a rebuild because it changes an earlier card.
 *
 * Retain `settled` across splices, including evicted request ids. Their
 * cards precede their outcomes and were evicted first, so the extra entries
 * cannot enable controls on those removed cards.
 *
 * Do not replace the map with an empty one. A request re-emitted at a new
 * sequence after its outcome is appended by `TraceCache.append`, which
 * dedups by sequence. Its newly spliced card must remain resolved. Full
 * draws collect outcomes in trace order, retaining the latest outcome for
 * each request. */
interface DrawnTail {
  signature: TailSignature;
  settled: Map<string, ApprovalOutcome>;
}

/** Associate cached render state with the tail node so sessions rendered into
 * different roots cannot reuse each other's state. */
const drawnTail = new WeakMap<HTMLElement, DrawnTail>();

/** Sort by request id so map insertion order does not trigger a redraw.
 * Encode the id, state and result with JSON: separator joins could collide
 * when server-supplied text contains the separator. */
function approvalsKey(approvals: Map<string, ApprovalStatus> | undefined): string {
  if (!approvals) return '';
  const rows = Array.from(approvals.entries()).map(([id, s]) => [id, s.state, s.result ?? '']);
  rows.sort();
  return JSON.stringify(rows);
}

function coordinatorMessagesKey(messages: SessionState['coordinatorMessages']): string {
  if (!messages) return '';
  const rows = Array.from(messages, ([messageId, projection]) => ({ messageId, stage: projection.stage }));
  rows.sort((a, b) => a.messageId.localeCompare(b.messageId));
  return JSON.stringify(rows);
}

/** An absent harness means Claude on the wire, including before the activity
 * row arrives. Share the fallback between signature and record parsing. */
function harnessOf(state: SessionState): Harness {
  return state.harness ?? 'claude-code';
}

function tailSignature(
  modelId: string, state: SessionState, h: Handlers, divider: string | null,
): TailSignature {
  return {
    modelId,
    h,
    frames: state.frames,
    gapCount: state.gap ? state.gap.count : null,
    stateWord: state.stateWord,
    approvals: approvalsKey(state.approvals),
    chat: state.chat
      ? JSON.stringify([state.chat.nonce, state.chat.text, state.chat.reason, state.chat.unknown === true]) : null,
    divider,
    harness: harnessOf(state),
    coordinatorMessages: coordinatorMessagesKey(state.coordinatorMessages),
    childNames: childNamesKey(childNamesOf(modelId, state)),
    nativeChild: state.native !== undefined,
    formatMessages: displayOf(state).formatMessages,
    thinkingAnimation: displayOf(state).thinkingAnimation,
  };
}

function displayOf(state: SessionState): DisplayPrefs {
  return state.display ?? DEFAULT_DISPLAY_PREFS;
}

/** A tail change identifies the changed rendered input by field name rather
 * than a boolean. The word `records` stands for any frame-list change. */
type TailChange =
  | 'model-id' | 'handlers' | 'gap' | 'state-word'
  | 'approvals' | 'chat' | 'divider' | 'harness' | 'coordinator-projection' | 'child-names'
  | 'native-child' | 'format-messages' | 'thinking-animation' | 'records';

/** The full-draw reason is recorded in `data-tail-rebuild` so a failed
 * DOM-identity assertion identifies why the rows were replaced.
 *
 * Report the first condition that prevents splicing, in evaluation order:
 * unsupported frame-list shape, changed rendered input, then `spliceRows`
 * fallback. Concurrent changes may have other causes, but the reason names
 * the branch that selected the rebuild. */
export type TailRebuildReason =
  // Frame changes map to a frame-list shape reason through `CHANGE_REASON`,
  // never directly to `records`.
  | Exclude<TailChange, 'records'>
  // No signature exists for this tail node, including after a shell
  // replacement.
  | 'first-draw'
  // The first record arrived after an empty draw.
  | 'first-record'
  | 'no-records'
  // The oldest requested frame is absent from the drawn frame list.
  | 'records-replaced'
  // Removing a suffix cannot be expressed as dropping frames from the front.
  | 'records-shrank'
  // Backfill changed the retained frame order.
  | 'records-diverged'
  // An arriving outcome changes an earlier approval card that splicing does
  // not revisit.
  | 'approval-outcome'
  // Evicting the first of several message records moves the row to the first
  // retained record.
  | 'message-row-moved';

/** The mapping requires an explicit rebuild reason for every `TailChange`.
 * A typed `Record` catches a new compared field without a diagnostic mapping. */
const CHANGE_REASON: Record<TailChange, TailRebuildReason> = {
  'model-id': 'model-id',
  handlers: 'handlers',
  gap: 'gap',
  'state-word': 'state-word',
  approvals: 'approvals',
  chat: 'chat',
  divider: 'divider',
  harness: 'harness',
  'coordinator-projection': 'coordinator-projection',
  'child-names': 'child-names',
  'native-child': 'native-child',
  'format-messages': 'format-messages',
  'thinking-animation': 'thinking-animation',
  records: 'records-diverged',
};

function tailChange(a: TailSignature, b: TailSignature): TailChange | null {
  if (a.modelId !== b.modelId) return 'model-id';
  if (a.h !== b.h) return 'handlers';
  if (a.gapCount !== b.gapCount) return 'gap';
  if (a.stateWord !== b.stateWord) return 'state-word';
  if (a.approvals !== b.approvals) return 'approvals';
  if (a.chat !== b.chat) return 'chat';
  if (a.divider !== b.divider) return 'divider';
  if (a.harness !== b.harness) return 'harness';
  if (a.coordinatorMessages !== b.coordinatorMessages) return 'coordinator-projection';
  if (a.childNames !== b.childNames) return 'child-names';
  if (a.nativeChild !== b.nativeChild) return 'native-child';
  if (a.formatMessages !== b.formatMessages) return 'format-messages';
  if (a.thinkingAnimation !== b.thinkingAnimation) return 'thinking-animation';
  if (a.frames.length !== b.frames.length) return 'records';
  for (let i = 0; i < a.frames.length; i += 1) if (a.frames[i] !== b.frames[i]) return 'records';
  return null;
}

function sameTail(a: TailSignature, b: TailSignature): boolean {
  return tailChange(a, b) === null;
}

/** The attribute marks the stopped divider and chat failure row so splicing
 * can find the end of the records without calculating child offsets. */
const TAIL_END = 'data-tail-end';

/** Diagnostics remain on the persistent tail node so tests can read them after
 * row replacement. Count rebuilds, excluding the first draw: `0` with
 * `first-draw` means no rows have yet been destroyed. */
const TAIL_REBUILD = 'data-tail-rebuild';
const TAIL_REBUILDS = 'data-tail-rebuilds';

/** Only front eviction and end append are representable. Retained frames must
 * be unchanged and in the same order. */
interface TailDelta {
  dropped: readonly Frame[];
  added: readonly Frame[];
}

/** Carry the rebuild reason explicitly. Each fallback branch has the
 * information needed to distinguish its cause. */
type TailPlan = { splice: TailDelta } | { rebuild: TailRebuildReason };

/** A full cache evicts from the front on every append, so splicing must
 * support front removal and end addition even when the frame count is
 * unchanged. A prefix-only check rebuilt a thousand nodes for one arriving
 * record in a long session.
 *
 * All other rendered inputs must match: gap, divider and chat rows are
 * outside the changed ends, and approval cards depend on lifecycle and
 * decision status. Use the shared signature comparison on the retained
 * frames to avoid diverging comparison lists that could splice while leaving
 * outdated rows on screen.
 *
 * Compare immutable cached frames by identity and order. Length, last
 * sequence, or a changed first frame cannot distinguish eviction from
 * backfill. A record inserted into the middle changes retained order and
 * requires a full draw. */
function tailPlan(drawn: TailSignature, next: TailSignature): TailPlan {
  const oldest = next.frames[0];
  if (!oldest) return { rebuild: 'no-records' };
  // Find the retained prefix by identity. Matching sequence alone could
  // accept a replacement frame as the object already rendered.
  let from = 0;
  while (from < drawn.frames.length && drawn.frames[from] !== oldest) from += 1;
  if (from === drawn.frames.length) {
    // Distinguish the first record after an empty draw from replacement of
    // an existing record list, so diagnostics do not imply a replacement
    // that did not occur.
    return { rebuild: drawn.frames.length === 0 ? 'first-record' : 'records-replaced' };
  }
  const kept = drawn.frames.slice(from);
  if (next.frames.length < kept.length) return { rebuild: 'records-shrank' };
  const change = tailChange(
    { ...drawn, frames: kept }, { ...next, frames: next.frames.slice(0, kept.length) },
  );
  if (change) return { rebuild: CHANGE_REASON[change] };
  return { splice: { dropped: drawn.frames.slice(0, from), added: next.frames.slice(kept.length) } };
}

/** Splicing preserves retained row nodes while removing evicted rows and
 * appending new ones. Their disclosure state, selected options, typed answers
 * and active taps belong to those nodes. Full draws can restore values but cannot
 * restore a tap.
 *
 * Return `true` on success or the rebuild reason on fallback. Check approval
 * outcomes and message-row movement before changing nodes: either changes an
 * earlier row that appending cannot update correctly. A missing source for a
 * partly evicted delegation returns `records-diverged` during trimming, so
 * that fallback may follow earlier row removals. The caller must then
 * rebuild. */
function spliceRows(
  tail: HTMLElement, delta: TailDelta, drawn: DrawnTail,
  modelId: string, state: SessionState, h: Handlers,
): true | TailRebuildReason {
  const rows: TailRow[] = [];
  // Added frames are a suffix of `state.frames`, so derive their indices
  // from the suffix length.
  const firstAdded = state.frames.length - delta.added.length;
  for (const [n, f] of delta.added.entries()) {
    const items = drawnFrameItems(f, firstAdded + n, modelId, state);
    for (let i = 0; i < items.length; i += 1) {
      const item = items[i]!;
      if (item.kind === 'approvalResolved') return 'approval-outcome';
      rows.push({ item, ts: f.ts, key: `${f.seq}:${i}` });
    }
  }
  const ctx: TraceContext = {
    modelId,
    h,
    ...(state.pathMessages ? { pathMessages: state.pathMessages } : {}),
    childNames: childNamesOf(modelId, state),
    stateWord: state.stateWord,
    settled: drawn.settled,
    // Only `approvalResolved` rows consult offered rules. Those rows force a
    // rebuild before mutation, so this path needs no potentially stale copy.
    offeredRule: new Set<string>(),
    ...(state.approvals ? { approvals: state.approvals } : {}),
    // Retained cards keep choices on their nodes. New cards have no earlier
    // choices to restore, so no DOM selection snapshot is needed.
    chosen: new Map(),
    // Retained answer fields keep their values on their nodes. New cards
    // need no typed-answer snapshot.
    typed: new Map(),
    display: displayOf(state),
  };
  // Remove rows by source sequence, not child count: one frame can render
  // several rows or none. Stop at the first retained row so removal costs
  // only the evicted prefix. Skip the unkeyed leading gap marker.
  //
  // WebKit at iPhone metrics adjusted the scroll offset by exactly the
  // height of removed rows above the viewport, keeping the retained row
  // stationary. An extra scroll write would duplicate that adjustment and
  // can interrupt a gesture. A full rebuild destroys those anchor nodes and
  // cannot rely on the same adjustment, even if `scrollTop` stays unchanged.
  const gone = new Set(delta.dropped.map((f) => f.seq));
  // Check before removal: evicting a message's first record while retaining
  // later records moves its row downward in a full draw.
  if (gone.size > 0) {
    for (const child of Array.from(tail.querySelectorAll(`:scope > [${MESSAGE_SEQS}]`))) {
      const seqs = messageSeqsOf(child);
      if (gone.has(seqs[0]!) && seqs.some((seq) => !gone.has(seq))) return 'message-row-moved';
    }
  }
  if (delta.dropped.length > 0) {
    for (const child of Array.from(tail.children)) {
      const key = child.getAttribute('data-key');
      if (key === null) continue;
      // Trim a partly evicted delegation to the newest retained frame and
      // count that a full draw would produce. Stop at this retained boundary
      // row rather than dropping or preserving the whole folded group.
      const absorbed = child.getAttribute(DELEGATION_SEQS);
      if (absorbed !== null) {
        const seqs = absorbed.split(',').map(Number);
        const kept = seqs.filter((seq) => !gone.has(seq));
        if (kept.length === seqs.length) break;
        if (kept.length === 0) { child.remove(); continue; }
        const newest = kept[kept.length - 1]!;
        const fAt = state.frames.findIndex((candidate) => candidate.seq === newest);
        const f = fAt < 0 ? undefined : state.frames[fAt];
        const items = f ? drawnFrameItems(f, fAt, modelId, state) : [];
        const at = items.findIndex((item) => item.kind === 'nativeDelegation');
        if (!f || at < 0) return 'records-diverged';
        const item = items[at]!;
        const trimmed: TailRow = {
          item: { ...item, coalesced: kept.length - 1 } as TraceItem, ts: f.ts, key: `${newest}:${at}`,
          ...(kept.length > 1 ? { seqs: kept } : {}),
        };
        child.replaceWith(drawRow(trimmed, ctx));
        break;
      }
      if (!gone.has(seqOf(key))) break;
      child.remove();
    }
  }
  // Insert before the stopped divider and chat status. Appending after a
  // refusal could make a later record look like a reply to an undelivered
  // message. Query `TAIL_END` instead of calculating child offsets: an
  // incorrect offset can silently return null and append after those rows.
  // The `gapmark` class cannot distinguish a closing divider from the
  // leading gap marker.
  //
  // Combine coordinator stages just as `foldCoordinatorMessages` does.
  // Update an existing or newly batched message row forward in place and
  // record its source sequences. Look up rows after eviction so a message
  // whose earlier sources were all removed starts anew at its first retained
  // record.
  const drawnMessages = new Map<string, Element>();
  for (const child of Array.from(tail.querySelectorAll(':scope > [data-coordinator-message]'))) {
    drawnMessages.set(child.getAttribute('data-coordinator-message')!, child);
  }
  const arriving = new Map<string, number>();
  const kept: TailRow[] = [];
  for (const row of rows) {
    if (row.item.kind !== 'coordinatorMessage') { kept.push(row); continue; }
    const id = row.item.messageId;
    const onScreen = drawnMessages.get(id);
    if (onScreen) {
      const was = onScreen.getAttribute('data-coordinator-stage') ?? '';
      if (!preserveCoordinatorStage(was, row.item.stage)) restageCoordinatorRow(onScreen, row.item.stage);
      onScreen.setAttribute(MESSAGE_SEQS, [...messageSeqsOf(onScreen), seqOf(row.key)].join(','));
      continue;
    }
    const index = arriving.get(id);
    if (index !== undefined) {
      const first = kept[index]!;
      if (first.item.kind !== 'coordinatorMessage') continue;
      const stage = preserveCoordinatorStage(first.item.stage, row.item.stage) ? first.item.stage : row.item.stage;
      kept[index] = { ...first, item: { ...first.item, stage }, messageSeqs: [...first.messageSeqs!, seqOf(row.key)] };
      continue;
    }
    arriving.set(id, kept.length);
    kept.push({ ...row, messageSeqs: [seqOf(row.key)] });
  }
  const before = tail.querySelector(`:scope > [${TAIL_END}]`);
  // Insert a fragment once to batch layout work for a burst of records. The
  // observer still receives the same number of inserted nodes.
  const batch = document.createDocumentFragment();
  // Combine consecutive delegation links with the last retained or batched
  // row so splicing produces the same grouping as a full draw.
  let lastRow: Element | null = before ? before.previousElementSibling : tail.lastElementChild;
  for (const next of kept) {
    let toDraw = next;
    if (next.item.kind === 'nativeDelegation' && next.item.childIds.length === 1 && lastRow !== null
      && lastRow.getAttribute('data-delegation-child') === next.item.childIds[0]) {
      const previous = lastRow.getAttribute(DELEGATION_SEQS)?.split(',').map(Number)
        ?? [seqOf(lastRow.getAttribute('data-key') ?? '0:0')];
      const seqs = [...previous, seqOf(next.key)];
      toDraw = { ...next, seqs, item: { ...next.item, coalesced: seqs.length - 1 } };
      lastRow.remove();
    }
    const row = drawRow(toDraw, ctx);
    batch.appendChild(row);
    lastRow = row;
  }
  tail.insertBefore(batch, before);
  return true;
}

/** Patch only the count while it remains on the same side of `GAP_PAGE`.
 * Retain the controls and listeners built by `gapMarkerRow`. */
function patchGapMarker(marker: Element, count: number): void {
  marker.setAttribute('data-missing', String(count));
  const all = marker.querySelector('[data-expand-all]');
  if (all) all.textContent = count > GAP_PAGE ? `Load all ${count}` : `Show ${count} earlier`;
}

/** Build the leading marker separately so count changes do not require
 * replacing the trace rows. */
function gapMarkerRow(count: number, modelId: string, h: Handlers): HTMLElement {
  const marker = el('div', { className: 'gapmark' });
  // Expose the missing-record count for pagination checks.
  marker.setAttribute('data-missing', String(count));
  marker.appendChild(el('span', { className: 'rule' }));
  // Describe missing records without attributing them to an outage: an
  // initial tail subscription also omits older records. Above one page,
  // offer both another page and the whole gap, labelled with their
  // respective counts.
  if (count > GAP_PAGE) {
    const some = el('button', {}, `Load ${GAP_PAGE} more`);
    some.setAttribute('data-expand-some', '');
    some.addEventListener('click', () => h.onExpandGap(conversationChannel(modelId), GAP_PAGE));
    marker.appendChild(some);
    const all = el('button', {}, `Load all ${count}`);
    all.setAttribute('data-expand-all', '');
    all.addEventListener('click', () => h.onExpandGap(conversationChannel(modelId)));
    marker.appendChild(all);
  } else {
    // At or below one page, both choices fetch the same records.
    const gapBtn = el('button', {}, `Show ${count} earlier`);
    gapBtn.setAttribute('data-expand-all', '');
    gapBtn.addEventListener('click', () => h.onExpandGap(conversationChannel(modelId)));
    marker.appendChild(gapBtn);
  }
  marker.appendChild(el('span', { className: 'rule' }));
  return marker;
}

/** The tail refresh skips unchanged rows, splices changed ends when possible,
 * otherwise rebuilds and restores node-held values. Preserve active taps by
 * avoiding unnecessary replacements. Pin to the newest records only on opening or if already at
 * the bottom, so unrelated traffic does not interrupt reading older records. */
export function refreshTail(
  shell: HTMLElement, modelId: string, state: SessionState, h: Handlers, fresh: boolean, now: number,
): void {
  const tail = shell.querySelector('.trace-tail') as HTMLElement;
  const drawn = drawnTail.get(tail);
  if (state.pathMessages && displayOf(state).formatMessages) {
    for (const [at, frame] of state.frames.entries()) {
      if (state.pathMessages.messages.get(modelId)?.has(frame.seq)) {
        noteMessage(state.pathMessages, modelId, frame.seq, []);
        continue;
      }
      // The snapshot also lists retained non-message frames. Reparse
      // them only if interpretation or formatting changes.
      if (drawn?.signature.formatMessages
        && drawn.signature.harness === harnessOf(state)
        && drawn.signature.nativeChild === (state.native !== undefined)
        && drawn.signature.frames.includes(frame)) continue;
      notePathMessages(drawnFrameItems(frame, at, modelId, state), frame.seq, modelId, state.pathMessages);
    }
    refreshPathBubbles(tail, modelId, state.pathMessages);
  }
  const divider = stoppedDivider(state, now);
  const signature = tailSignature(modelId, state, h, divider);
  if (drawn && sameTail(drawn.signature, signature)) return;
  const atBottom = tail.scrollHeight - tail.scrollTop - tail.clientHeight < 8;
  // Splice unchanged retained rows so arrivals cost only changed rows,
  // rather than the whole conversation.
  //
  // Read `atBottom` before mutations. Only that flag controls pinning after
  // a splice: `fresh` creates a new tail with no `drawnTail` entry and
  // cannot reach this branch. Readers scrolled back retain their place
  // through the engine's adjustment described in `spliceRows`, without an
  // explicit scroll write.

  // Without a drawn signature there is no splice to consider. Other reasons
  // come from the branch that prevents splicing.
  let reason: TailRebuildReason = 'first-draw';
  if (drawn) {
    // A full cache changes the gap count on each eviction. Patch that one
    // row before planning the remaining changes to avoid rebuilding every
    // trace row.
    let base = drawn.signature;
    const marker = tail.firstElementChild;
    if (base.gapCount !== null && signature.gapCount !== null && base.gapCount !== signature.gapCount
      && marker !== null && marker.classList.contains('gapmark') && !marker.hasAttribute(TAIL_END)) {
      // Retain the buttons during count updates so a pointer-down still
      // reaches the same button on release. Rebuild only when crossing
      // `GAP_PAGE` changes one control into two or the reverse.
      if ((base.gapCount > GAP_PAGE) === (signature.gapCount > GAP_PAGE)) patchGapMarker(marker, signature.gapCount);
      else marker.replaceWith(gapMarkerRow(signature.gapCount, modelId, h));
      base = { ...base, gapCount: signature.gapCount };
      drawnTail.set(tail, { ...drawn, signature: base });
      if (sameTail(base, signature)) return;
    }
    const plan = tailPlan(base, signature);
    if ('splice' in plan) {
      const spliced = spliceRows(tail, plan.splice, drawn, modelId, state, h);
      if (spliced === true) {
        if (atBottom) tail.scrollTop = tail.scrollHeight;
        drawnTail.set(tail, { signature, settled: drawn.settled });
        return;
      }
      reason = spliced;
    } else {
      reason = plan.rebuild;
    }
  }
  // Store diagnostics on the tail that `replaceChildren()` preserves. The
  // counter distinguishes a rebuild caused by this event from a reason
  // retained through subsequent splices. Exclude the first draw, which
  // destroys no rows.
  tail.setAttribute(TAIL_REBUILD, reason);
  if (drawn) tail.setAttribute(TAIL_REBUILDS, String(Number(tail.getAttribute(TAIL_REBUILDS) ?? 0) + 1));
  else if (!tail.hasAttribute(TAIL_REBUILDS)) tail.setAttribute(TAIL_REBUILDS, '0');
  // Preserve disclosure state across full draws. Key by frame sequence and
  // item index: a leading gap marker shifts child positions and would
  // restore the open state onto the wrong row if keyed by position.
  const openByKey = new Map<string, boolean>();
  for (const child of Array.from(tail.children)) {
    const key = child.getAttribute('data-key');
    if (key && child.tagName === 'DETAILS') openByKey.set(key, (child as HTMLDetailsElement).open);
  }
  // Preserve unsubmitted selections by request id across a rebuild during
  // multi-tap input. Use `data-option-key`, not visible labels: separate
  // questions can offer identical labels and must not inherit each other's
  // selections.
  const chosen = new Map<string, Set<string>>();
  for (const card of Array.from(tail.querySelectorAll('[data-approval]'))) {
    const id = card.getAttribute('data-approval');
    if (!id) continue;
    const picked = new Set<string>();
    for (const opt of Array.from(card.querySelectorAll('[data-option-key][aria-pressed="true"]'))) {
      const key = opt.getAttribute('data-option-key');
      if (key !== null) picked.add(key);
    }
    if (picked.size > 0) chosen.set(id, picked);
  }
  // Preserve free-text answers by request id and question position. Dropping
  // them would require retyping or finding pasted text again.
  //
  // Include secret fields. This temporary map exists only for the rebuild
  // and writes no attribute or store, so restoration adds no persistent
  // copy.
  const typed = new Map<string, Map<number, string>>();
  for (const card of Array.from(tail.querySelectorAll('[data-approval]'))) {
    const id = card.getAttribute('data-approval');
    if (!id) continue;
    const words = new Map<number, string>();
    for (const field of Array.from(card.querySelectorAll('input[data-answer-text]'))) {
      const at = field.getAttribute('data-answer-text');
      if (at === null) continue;
      const value = (field as HTMLInputElement).value;
      if (value !== '') words.set(Number(at), value);
    }
    if (words.size > 0) typed.set(id, words);
  }
  // Preserve the card-level note separately from per-question answers, keyed
  // by request id and read via `data-answer-note`. Restore it after
  // constructing the card. Choices and per-question text are passed into
  // construction, where they contribute to initial Send availability.
  const notes = new Map<string, string>();
  for (const card of Array.from(tail.querySelectorAll('[data-approval]'))) {
    const id = card.getAttribute('data-approval');
    if (!id) continue;
    const field = card.querySelector('input[data-answer-note]');
    if (field === null) continue;
    const value = (field as HTMLInputElement).value;
    if (value !== '') notes.set(id, value);
  }
  tail.replaceChildren();
  // Keep the missing-history marker in the trace flow as its first row.
  if (state.gap) tail.appendChild(gapMarkerRow(state.gap.count, modelId, h));
  // Collect all rows before drawing: an approval card's available actions
  // depend on an outcome that can occur later in the same trace.
  const rows: TailRow[] = [];
  for (const [at, f] of state.frames.entries()) {
    drawnFrameItems(f, at, modelId, state)
      .forEach((item, i) => rows.push({ item, ts: f.ts, key: `${f.seq}:${i}` }));
  }
  const folded = coalesceDelegations(foldCoordinatorMessages(rows));
  const settled = new Map<string, ApprovalOutcome>();
  // Read offered rules from requests. A resolution with
  // `suggestion_applied: false` cannot distinguish no offered rule from a
  // dropped rule. Like outcomes, this information requires scanning the
  // whole trace.
  const offeredRule = new Set<string>();
  for (const r of rows) {
    // Trace-order assignment retains the latest outcome when a request has
    // multiple resolution records.
    if (r.item.kind === 'approvalResolved') settled.set(r.item.requestId, r.item.outcome);
    if (r.item.kind === 'approval' && r.item.suggestions.length > 0) {
      offeredRule.add(r.item.requestId);
    }
  }
  const ctx: TraceContext = {
    modelId,
    h,
    ...(state.pathMessages ? { pathMessages: state.pathMessages } : {}),
    childNames: childNamesOf(modelId, state),
    // Use the lifecycle state, as the action slot does. The display mode
    // merges `starting`, `handing-off` and `unreachable`, and also merges
    // `stopped` with `handed-off`, losing distinctions approval cards need.
    stateWord: state.stateWord,
    settled,
    offeredRule,
    ...(state.approvals ? { approvals: state.approvals } : {}),
    chosen,
    typed,
    display: displayOf(state),
  };
  for (const tailRow of folded) {
    const { key } = tailRow;
    const row = drawRow(tailRow, ctx);
    // Restore both open and closed states. Approval cards default open so
    // blocked requests are visible, but a reader's collapsed card must stay
    // closed.
    const wasOpen = openByKey.get(key);
    if (row.tagName === 'DETAILS' && wasOpen !== undefined) (row as HTMLDetailsElement).open = wasOpen;
    // Restore the note within this row, avoiding matches against another
    // rendering of a card elsewhere in the tail.
    const requestId = row.getAttribute('data-approval');
    const wasWritten = requestId === null ? undefined : notes.get(requestId);
    if (wasWritten !== undefined) {
      const field = row.querySelector('input[data-answer-note]');
      if (field !== null) (field as HTMLInputElement).value = wasWritten;
    }
    tail.appendChild(row);
  }
  // Reuse `stoppedDivider`'s text in the signature and row. Mark both
  // closing rows with `TAIL_END` at construction so splicing inserts before
  // them without inferring their positions from a child count.
  if (divider !== null) {
    const row = el('div', { className: 'gapmark' });
    row.setAttribute(TAIL_END, '');
    row.appendChild(el('span', { className: 'rule' }));
    row.appendChild(el('span', { className: 'eyebrow' }, divider));
    row.appendChild(el('span', { className: 'rule' }));
    tail.appendChild(row);
  }
  // Append this device's latest undelivered or unknown-delivery send after
  // trace records. It has no timestamp for chronological insertion. Unknown
  // delivery does not establish whether the resident received it.
  //
  // Dismiss the entire failed bubble with its red refusal line, since
  // leaving an unmarked bubble would imply delivery. The grey
  // unknown-delivery row keeps its control at the end. Key by nonce and
  // state so dismissing unknown delivery cannot hide a later refusal for
  // that same send.
  const undelivered = state.chat
    ? dismissible(chatFailureRow(state.chat),
      `chat:${state.chat.nonce}:${state.chat.unknown ? 'unknown' : 'undelivered'}`) : null;
  if (undelivered) {
    const close = undelivered.querySelector(':scope > [data-dismiss]');
    const mark = undelivered.querySelector('.chat-fail');
    if (close && mark) mark.appendChild(close);
    undelivered.setAttribute(TAIL_END, '');
    tail.appendChild(undelivered);
  }
  if (fresh || atBottom) tail.scrollTop = tail.scrollHeight;
  // Record the signature only after the draw succeeds. Recording it earlier
  // could make the next render skip a tail left partially built by an
  // exception.
  drawnTail.set(tail, { signature, settled });
}
