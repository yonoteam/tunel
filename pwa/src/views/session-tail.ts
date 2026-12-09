import { HistoryDiagnostics } from '../diagnostics/history.js';
import { dismissible } from './parts.js';
import type { Handlers, Harness, ApprovalStatus } from './types.js';
import type { Frame } from '../wire.js';
import { foldCompactionSummaries, isNativeReceipt, toTraceItems, type ApprovalOutcome, type TraceItem } from '../trace.js';
import { resolvedRepeatsCard } from './approval.js';
import { noteMessage } from '../model/path-links.js';
import {
  traceRow, chatFailureRow, restageCoordinatorRow, notePathMessages, refreshPathBubbles, type TraceContext, type SessionState,
} from './session-parts.js';
import {
  historyBatch, matchHistoryRows, trimHistoryWindow, type HistoryDirection, type HistoryRow,
} from '../model/history.js';
import { HistoryDriver } from '../model/history-driver.js';
import { readHistoryBatch } from '../model/history-read.js';
import { ResidentHistorySource } from '../model/resident-history-source.js';
import { historyReserveNeedsPaint, pinHistoryNewest, observeHistoryWindow, paintHistoryStatus, preservesVisibleHistory, renderHistoryWindow, scheduleHistoryRetry, type HistoryPaint } from './history-window.js';
import type { Conn } from '../conn.js';
import { preserveCoordinatorStage } from '../model/trace.js';
import { DEFAULT_DISPLAY_PREFS, type DisplayPrefs } from '../store.js';

/** A tail scrolled to within this many pixels of its end counts as pinned. */
export const EDGE_PX = 8;

interface TailSignature {
  modelId: string;
  h: Handlers;
  frames: readonly Frame[];
  stateWord: string;
  approvals: string;
  chat: string | null;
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
interface TailRow extends HistoryRow {
  item: TraceItem; ts: number;
}

function seqOf(key: string): number {
  return Number(key.slice(0, key.indexOf(':')));
}

function combineDelegation(previous: TailRow | undefined, row: TailRow): TailRow | undefined {
  if (row.item.kind !== 'nativeDelegation' || row.item.childIds.length !== 1
    || previous?.item.kind !== 'nativeDelegation' || previous.item.childIds.length !== 1
    || previous.item.childIds[0] !== row.item.childIds[0]) return undefined;
  const sources = [...previous.sources, ...row.sources];
  return { ...row, sources, item: { ...row.item, coalesced: sources.length - 1 } };
}

function coalesceDelegations(rows: TailRow[]): TailRow[] {
  const out: TailRow[] = [];
  for (const row of rows) {
    const combined = combineDelegation(out.at(-1), row);
    if (combined) out[out.length - 1] = combined;
    else out.push(row);
  }
  return out;
}

function combineCoordinator(first: TailRow, row: TailRow): TailRow {
  if (first.item.kind !== 'coordinatorMessage' || row.item.kind !== 'coordinatorMessage') return first;
  const stage = preserveCoordinatorStage(first.item.stage, row.item.stage) ? first.item.stage : row.item.stage;
  return { ...first, item: { ...first.item, stage }, sources: [...first.sources, ...row.sources] };
}

/** Delivery-stage records share a `message_id` on every participant's trace.
 * Render one row at the first retained record, with the latest stage under
 * the projection's forward-only rule. Rendering each record would repeat the
 * same message and final label several times. */
function foldCoordinatorMessages(rows: TailRow[]): TailRow[] {
  const out: TailRow[] = [];
  const at = new Map<string, number>();
  for (const row of rows) {
    if (row.item.kind !== 'coordinatorMessage') { out.push(row); continue; }
    const index = at.get(row.item.messageId);
    if (index === undefined) {
      at.set(row.item.messageId, out.length);
      out.push(row);
      continue;
    }
    out[index] = combineCoordinator(out[index]!, row);
  }
  return out;
}

function drawRow(row: TailRow, ctx: TraceContext): HTMLElement {
  const node = traceRow(row.item, row.ts, { ...ctx, seq: seqOf(row.key), rowKey: row.key });
  node.setAttribute('data-key', row.key);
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

function drawnFrameItems(frame: Frame, at: number, modelId: string, state: SessionState): DrawnEntry[] {
  return drawnEntries(conversationItems(frame, at, modelId, state), displayOf(state).thinkingAnimation);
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
  return drawnEntries(items, thinkingAnimation).map(({ item }) => item);
}

type DrawnEntry = { item: TraceItem; index: number };

export function drawnEntries(items: readonly TraceItem[], thinkingAnimation: boolean): DrawnEntry[] {
  const out: DrawnEntry[] = [];
  for (const [index, item] of items.entries()) {
    const drawn = drawnItem(item, thinkingAnimation);
    if (drawn !== null) { out.push({ item: drawn, index }); continue; }
    // A hidden final import still marks the last visible import unanswered.
    const last = out.at(-1);
    if (item.kind === 'imported' && item.unanswered && last?.item.kind === 'imported') {
      out[out.length - 1] = { ...last, item: { ...last.item, unanswered: true } };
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

function tailSignature(modelId: string, state: SessionState, h: Handlers): TailSignature {
  return {
    modelId,
    h,
    frames: state.frames,
    stateWord: state.stateWord,
    approvals: approvalsKey(state.approvals),
    chat: state.chat
      ? JSON.stringify([state.chat.nonce, state.chat.text, state.chat.reason, state.chat.unknown === true]) : null,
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

function sameTail(a: TailSignature, b: TailSignature): boolean {
  if (a.modelId !== b.modelId) return false;
  if (a.h !== b.h) return false;
  if (a.stateWord !== b.stateWord) return false;
  if (a.approvals !== b.approvals) return false;
  if (a.chat !== b.chat) return false;
  if (a.harness !== b.harness) return false;
  if (a.coordinatorMessages !== b.coordinatorMessages) return false;
  if (a.childNames !== b.childNames) return false;
  if (a.nativeChild !== b.nativeChild) return false;
  if (a.formatMessages !== b.formatMessages) return false;
  if (a.thinkingAnimation !== b.thinkingAnimation) return false;
  if (a.frames.length !== b.frames.length) return false;
  for (let i = 0; i < a.frames.length; i += 1) if (a.frames[i] !== b.frames[i]) return false;
  return true;
}

function projectedRow(frame: Frame, index: number, item: TraceItem): TailRow {
  const key = `${frame.seq}:${index}`;
  const logicalId = item.kind === 'coordinatorMessage' ? `message:${item.messageId}`
    : item.kind === 'approval' ? `approval:${item.requestId}` : undefined;
  return { item, ts: frame.ts, key, record: `${frame.channel}:${frame.seq}`,
    sources: [`${frame.channel}:${key}`], ...(logicalId === undefined ? {} : { logicalId }) };
}

function rowsFrom(modelId: string, state: SessionState): TailRow[] {
  const rows: TailRow[] = [];
  for (let at = 0; at < state.frames.length; at++) {
    const frame = state.frames[at]!;
    drawnFrameItems(frame, at, modelId, state).forEach(({ item, index }) => {
      rows.push(projectedRow(frame, index, item));
    });
  }
  return rows;
}

function foldSummaries(rows: TailRow[]): TailRow[] {
  return foldCompactionSummaries(rows, (row) => row.item, (row, item, summary) => ({ ...row, item, sources: [...row.sources, ...summary.sources] }));
}

export function projectTailRows(modelId: string, state: SessionState, retained?: ReadonlyMap<string, ApprovalOutcome>) {
  const rows = rowsFrom(modelId, state);
  const settled = new Map(retained);
  const offeredRule = new Set<string>();
  const cards = new Set<string>();
  for (const { item } of rows) {
    if (item.kind === 'approvalResolved') settled.set(item.requestId, item.outcome);
    if (item.kind !== 'approval') continue;
    cards.add(item.requestId);
    if (item.suggestions.length > 0) offeredRule.add(item.requestId);
  }
  return {
    settled, offeredRule, cards,
    rows: coalesceDelegations(foldCoordinatorMessages(foldSummaries(rows))).filter(({ item }) =>
      item.kind !== 'approvalResolved' || !cards.has(item.requestId)
      || !resolvedRepeatsCard(item, offeredRule.has(item.requestId))),
  };
}

function captureApprovalDrafts(tail: HTMLElement) {
  const chosen = new Map<string, Set<string>>();
  const typed = new Map<string, Map<number, string>>();
  const notes = new Map<string, string>();
  // Keep drafts by request and field. Secret text is held only during this draw.
  for (const card of tail.querySelectorAll('[data-approval]')) {
    const id = card.getAttribute('data-approval');
    if (!id) continue;
    const picked = new Set(Array.from(card.querySelectorAll('[data-option-key][aria-pressed="true"]'))
      .map((option) => option.getAttribute('data-option-key')!));
    if (picked.size > 0) chosen.set(id, picked);

    const words = new Map<number, string>();
    for (const field of card.querySelectorAll<HTMLInputElement>('input[data-answer-text]')) {
      if (field.value !== '') words.set(Number(field.getAttribute('data-answer-text')), field.value);
    }
    if (words.size > 0) typed.set(id, words);

    const note = card.querySelector<HTMLInputElement>('input[data-answer-note]')?.value;
    if (note) notes.set(id, note);
  }
  return { chosen, typed, notes };
}

function restoreApprovalNote(row: HTMLElement, notes: ReadonlyMap<string, string>): void {
  const requestId = row.getAttribute('data-approval');
  const value = requestId === null ? undefined : notes.get(requestId);
  if (value === undefined) return;
  const field = row.querySelector<HTMLInputElement>('input[data-answer-note]');
  if (field !== null) field.value = value;
}

function drawUndelivered(state: SessionState): HTMLElement | null {
  const undelivered = state.chat
    ? dismissible(chatFailureRow(state.chat),
      `chat:${state.chat.nonce}:${state.chat.unknown ? 'unknown' : 'undelivered'}`) : null;
  if (undelivered) {
    const close = undelivered.querySelector(':scope > [data-dismiss]');
    const mark = undelivered.querySelector('.chat-fail');
    if (close && mark) mark.appendChild(close);
    undelivered.setAttribute('data-history-end', '');
  }
  return undelivered;
}

function sourceSequence(source: string): number {
  return Number(source.split(':').at(-2));
}

function mergeFrames(held: readonly Frame[], fresh: readonly Frame[]): Frame[] {
  const merged = new Map(held.map((frame) => [frame.seq, frame]));
  for (const frame of fresh) merged.set(frame.seq, frame);
  return [...merged.values()].sort((a, b) => a.seq - b.seq);
}

/** The cache may hold a hole from records produced while the phone was away
 * or across a daemon restart. Older records come from the store instead. */
function newestRun(frames: readonly Frame[]): readonly Frame[] {
  let start = frames.length - 1;
  while (start > 0 && frames[start - 1]!.seq === frames[start]!.seq - 1) start--;
  return start <= 0 ? frames : frames.slice(start);
}

export class ResidentHistoryWindow {
  private readonly driver: HistoryDriver;
  private readonly source: ResidentHistorySource;
  private active: AbortController | null = null;
  private observer: ReturnType<typeof observeHistoryWindow> | null = null;
  private tail: HTMLElement | null = null;
  private input: SessionState | null = null;
  private retained: readonly Frame[] = [];
  private rows: TailRow[] = [];
  private drawn = new Map<string, TailRow>();
  private signature: TailSignature | null = null;
  private drawnSignature: TailSignature | null = null;
  private drawnLine: string | null = null;
  private drawnHasEarlier = false;
  private drawnSettled: ReadonlyMap<string, ApprovalOutcome> = new Map();
  private context: Handlers | null = null;
  private settled = new Map<string, ApprovalOutcome>();
  private olderAt = 0;
  private newerAt = 0;
  private opening = true;
  private bootstrapped = false;
  private jump = false;
  private followingGap = false;
  private readonly diagnostics: HistoryDiagnostics;

  constructor(
    private readonly conn: Pick<Conn, 'readHistoryPage' | 'historyBounds'>,
    private readonly channel: string,
    private readonly modelId: string,
    private readonly changed: () => void,
  ) {
    this.diagnostics = new HistoryDiagnostics(() => this.tail, channel);
    this.source = new ResidentHistorySource(conn, channel, () => conn.historyBounds(channel),
      () => this.input?.frames ?? []);
    this.driver = new HistoryDriver({
      later: scheduleHistoryRetry,
      observe: (note) => this.diagnostics.note(note),
      changed, read: (direction) => { void this.load(direction); },
      cancelRead: () => {
        this.active?.abort();
        this.active = null;
      },
    });
  }

  close(): void {
    this.driver.stop();
    this.observer?.close();
    this.observer = null;
    this.tail = null;
  }

  jumpToNewest(): void {
    this.driver.stop();
    this.observer?.clearIntent();
    if (this.driver.state.newest) return;
    this.bootstrapped = false;
    this.followingGap = false;
    this.jump = true;
  }

  pinNewest(): void {
    if (!this.tail) return;
    pinHistoryNewest(this.tail, true);
    this.observer?.painted();
  }

  private project(frames: readonly Frame[]) {
    return projectTailRows(this.modelId, { ...this.input!, frames }, this.settled);
  }

  private pinned(rows: readonly TailRow[], settled: ReadonlyMap<string, ApprovalOutcome>): Set<string> {
    const held = new Set<string>();
    const open = new Set(Array.from(this.tail?.querySelectorAll('details[open][data-approval]:not([data-approval-settled])') ?? [])
      .filter((node) => !node.querySelector('[data-approval-closed]')).map((node) => node.getAttribute('data-history-row')));
    for (const row of rows) {
      if (row.item.kind !== 'approval' || settled.has(row.item.requestId)) continue;
      if (open.has(row.key)) held.add(row.key);
    }
    return held;
  }

  private keep(frames: readonly Frame[], rows: readonly TailRow[]): Frame[] {
    const seqs = new Set(rows.flatMap((row) => row.sources.map(sourceSequence)));
    return frames.filter((frame) => seqs.has(frame.seq));
  }

  private end(rows: readonly TailRow[], direction: HistoryDirection, fallback: number): number {
    const seqs = rows.flatMap((row) => row.sources.map(sourceSequence));
    if (seqs.length === 0) return fallback;
    return direction === 'older' ? Math.min(...seqs) : Math.max(...seqs) + 1;
  }

  private async load(direction: HistoryDirection): Promise<void> {
    if (!this.input) return;
    const active = new AbortController();
    this.active = active;
    const at = direction === 'older' ? this.olderAt : this.newerAt;
    const previous = this.rows;
    const boundary = direction === 'older' ? previous.at(-1) : previous[0];
    const cut = (rows: TailRow[]) => {
      const index = rows.findIndex((row) => row.key === boundary?.key);
      if (index < 0) return rows;
      return rows.filter((row, i) => (direction === 'older' ? i <= index : i >= index) || this.drawn.has(row.key));
    };
    let receivedThrough = at;
    const noteRead = this.diagnostics.reading();
    const result = await readHistoryBatch({
      source: {
        read: async (ask, signal) => {
          noteRead?.('read-sent');
          const reply = await this.source.read(ask, signal);
          noteRead?.('read-answered');
          if (reply.kind !== 'failed' && reply.records.length > 0) {
            receivedThrough = (reply.records.at(-1)?.seq ?? receivedThrough - 1) + 1;
          }
          return reply;
        },
      },
      ask: { direction, at }, signal: active.signal,
      retained: this.retained, previous,
      project: (frames) => cut(this.project(mergeFrames([], frames)).rows),
      keep: (frame) => rowsFrom(this.modelId, { ...this.input!, frames: [frame] }).length > 0,
    });
    if (this.active !== active) return;
    if (result.kind !== 'batch') {
      this.active = null;
      if (result.kind === 'failed') this.driver.dispatch({ kind: 'failed' });
      return;
    }
    const tail = this.tail;
    if (!tail || !this.observer) { this.driver.stop(); return; }
    this.observer.applyWhenReady(active.signal, () => {
      if (!tail.isConnected || this.tail !== tail) { this.driver.stop(); return true; }
      const records = mergeFrames(this.retained, result.records);
      const { rows: projected, settled } = this.project(records);
      const batch = historyBatch(this.rows, cut(projected), direction);
      const candidates = batch.rows;
      const pins = this.pinned(candidates, settled);
      const rows = trimHistoryWindow(candidates, direction, pins);
      const scrollRows = rows.filter((row) => !pins.has(row.key));
      const dropped = candidates.length > rows.length;
      if (!preservesVisibleHistory(tail, this.drawn.values(), rows)) {
        this.driver.dispatch({ kind: 'reject-window' });
        return true;
      }
      const surplus = batch.surplus;
      const floor = (this.driver.state.floor || result.edge === 'floor') && !(direction === 'newer' && dropped)
        && !(direction === 'older' && surplus.length > 0);
      const newest = (this.driver.state.newest || result.edge === 'newest') && !(direction === 'older' && dropped)
        && !(direction === 'newer' && surplus.length > 0);
      const retained = this.keep(records, [...rows, ...surplus]);
      const signature = tailSignature(this.modelId, { ...this.input!, frames: retained }, this.context!);
      let painted: HistoryPaint | undefined;
      if (!this.paint(tail, this.input!, this.context!, {
        rows, retained, signature, floor, observe: (paint) => { painted = paint; },
      })) return false;

      this.active = null;
      this.settled = settled;
      if (direction === 'older') {
        this.olderAt = result.at;
        if (dropped) this.newerAt = this.end(scrollRows, 'newer', this.newerAt);
      } else {
        this.newerAt = result.edge === 'newest' ? receivedThrough : result.at;
        if (dropped) this.olderAt = this.end(scrollRows, 'older', this.olderAt);
      }
      this.driver.committed(floor, newest, result.edge);
      const boundaryRow = direction === 'older' ? scrollRows[0] : scrollRows.at(-1);
      this.diagnostics.committed({
        floor: this.driver.state.floor, newest: this.driver.state.newest,
        ...(boundaryRow ? { seq: seqOf(boundaryRow.key) } : {}),
      });
      if (this.driver.state.newest) this.followingGap = false;
      this.rows = rows;
      this.retained = retained;
      this.signature = signature;
      if (painted) this.diagnostics.painting(rows.length)?.(painted);
      this.changed();
      return true;
    });
  }

  render(tail: HTMLElement, state: SessionState, h: Handlers): void {
    if (this.tail !== tail) {
      if (this.tail) this.driver.stop();
      this.observer?.close();
      this.tail = tail;
      this.observer = observeHistoryWindow(tail, (geometry, intent, reader) => {
        queueMicrotask(() => {
          if (this.tail === tail && tail.isConnected) {
            if (reader && intent === 'older') this.followingGap = false;
            this.driver.approach(geometry, intent, reader, this.conn.historyBounds(this.channel) !== undefined);
          }
        });
      });
      this.drawn.clear();
      this.drawnSignature = null;
      this.opening = true;
    }
    const wasNewest = this.driver.state.newest || this.jump;
    const atBottom = tail.scrollHeight - tail.scrollTop - tail.clientHeight < EDGE_PX;
    this.input = state;
    this.context = h;
    const bounds = this.conn.historyBounds(this.channel);
    const fresh = state.frames;
    const bootstrap = !this.bootstrapped;
    let liveFrom: number | undefined;
    if (bootstrap) {
      this.retained = newestRun(fresh);
      this.olderAt = this.retained[0]?.seq ?? bounds?.floor ?? 0;
      this.newerAt = (fresh.at(-1)?.seq ?? 0) + 1;
      this.driver.committed(bounds !== undefined && this.olderAt <= bounds.floor, true);
      this.bootstrapped = bounds !== undefined;
    } else if (wasNewest && !this.active) {
      const added: Frame[] = [];
      liveFrom = this.newerAt;
      for (const frame of fresh) {
        if (frame.seq < this.newerAt) continue;
        if (frame.seq !== this.newerAt) {
          this.driver.committed(this.driver.state.floor, false);
          this.followingGap = atBottom;
          break;
        }
        added.push(frame);
        this.newerAt++;
      }
      this.retained = mergeFrames(this.retained, added);
    }
    const held = new Set(this.retained.map((frame) => frame.seq));
    this.retained = mergeFrames(this.retained, fresh.filter((frame) => held.has(frame.seq)));
    const signature = tailSignature(this.modelId, { ...state, frames: this.retained }, h);
    const previous = this.signature;
    const projectionChanged = previous === null || !sameTail(previous, signature);
    if (projectionChanged) {
      const { rows, settled } = this.project(this.retained);
      this.settled = settled;
      const pins = this.pinned(this.rows, settled);
      const matched = matchHistoryRows(this.rows, rows);
      const displayed = new Set(this.rows.flatMap((row) => row.sources));
      const thinkingChanged = previous !== null && previous.thinkingAnimation !== signature.thinkingAnimation;
      const selected = bootstrap ? matched : matched.filter((row) =>
        row.sources.some((source) => {
          const seq = sourceSequence(source);
          return displayed.has(source) || (liveFrom !== undefined && seq >= liveFrom)
            || (thinkingChanged && seq >= this.olderAt && seq < this.newerAt);
        }));
      this.rows = trimHistoryWindow(selected, 'newer', pins);
      if (this.rows.length < selected.length) {
        this.olderAt = this.end(this.rows.filter((row) => !pins.has(row.key)), 'older', this.olderAt);
        this.driver.committed(false, this.driver.state.newest);
      }
      if (!this.active && (bootstrap || liveFrom !== undefined && this.newerAt > liveFrom)) {
        const parkedSurplus = bootstrap ? [] : this.retained.filter((frame) =>
          frame.seq < this.end(this.rows, 'older', this.olderAt) && frame.seq >= this.olderAt);
        this.retained = mergeFrames(this.keep(this.retained, this.rows), parkedSurplus);
      }
      this.signature = { ...signature, frames: this.retained };
    }
    this.observer?.maintain(this.changed);
    if (!this.paint(tail, state, h)) {
      this.observer?.deferPaint(this.changed);
      return;
    }
    if (this.opening || this.jump) pinHistoryNewest(tail, true);
    else if (this.followingGap || (wasNewest && atBottom)) pinHistoryNewest(tail);
    if (this.followingGap && !this.driver.state.newest) queueMicrotask(() => {
      if (this.tail === tail && this.followingGap) {
        this.driver.dispatch({ kind: 'approach', direction: 'newer', rearm: false });
      }
    });
    this.opening = false;
    this.jump = false;
    this.observer?.painted();
  }

  private paint(tail: HTMLElement, state: SessionState, h: Handlers, pending?: {
    rows: TailRow[]; retained: readonly Frame[]; signature: TailSignature; floor: boolean;
    observe(paint: HistoryPaint): void;
  }): boolean {
    const floor = pending?.floor ?? this.driver.state.floor;
    const hasEarlier = !floor && this.bootstrapped && (pending?.rows ?? this.rows).length > 0;
    const line = pending ? (floor ? 'Start of available history.' : null) : this.driver.status;
    const signature = pending?.signature ?? this.signature!;
    const records = pending?.retained ?? this.retained;
    const prior = this.drawnSignature;
    const drawnFrames = new Map(prior?.frames.map((frame) => [frame.seq, frame]));
    const retained = new Map(records.map((frame) => [frame.seq, frame]));
    const sameContext = prior !== null && sameTail({ ...prior, frames: signature.frames }, signature);
    const rows = (pending?.rows ?? this.rows).map((row) => {
      const old = this.drawn.get(row.key);
      const item = row.item;
      if (sameContext && item.kind === 'coordinatorMessage' && old?.item.kind === 'coordinatorMessage'
        && old.ts === row.ts && JSON.stringify({ ...old.item, stage: item.stage }) === JSON.stringify(item)) {
        const node = Array.from(tail.children).find((child) => child.getAttribute('data-history-row') === row.key);
        if (node) {
          if (old.item.stage !== item.stage) restageCoordinatorRow(node, item.stage);
          this.drawn.set(row.key, row);
          return row;
        }
      }
      const sameOutcome = item.kind !== 'approval'
        || this.drawnSettled.get(item.requestId) === this.settled.get(item.requestId);
      return sameContext && sameOutcome && old && old.sources.length === row.sources.length
        && row.sources.every((source, i) => source === old.sources[i] &&
          drawnFrames.get(sourceSequence(source)) === retained.get(sourceSequence(source))) ? old : row;
    });
    const pathMessages = state.pathMessages;
    if (pathMessages) {
      pathMessages.retain(this.modelId, retained.keys());
      if (signature.formatMessages) {
        const items = new Map<number, TraceItem[]>();
        for (const row of rows) {
          const seq = seqOf(row.key);
          const entries = items.get(seq) ?? [];
          entries.push(row.item);
          items.set(seq, entries);
        }
        for (const [seq, entries] of items) {
          if (pathMessages.messages.get(this.modelId)?.has(seq)) noteMessage(pathMessages, this.modelId, seq, []);
          else notePathMessages(entries, seq, this.modelId, pathMessages);
        }
        refreshPathBubbles(tail, this.modelId, pathMessages);
      }
    }
    const notePaint = pending?.observe ?? this.diagnostics.painting(rows.length);
    if (!historyReserveNeedsPaint(tail) && prior?.chat === signature.chat && hasEarlier === this.drawnHasEarlier && line === this.drawnLine && rows.length === this.drawn.size && rows.every((row) => this.drawn.get(row.key) === row)) {
      pending?.observe({ added: 0, removed: 0 });
      return true;
    }
    const { settled, offeredRule, cards } = this.project(records);
    const drafts = cards.size > 0 ? captureApprovalDrafts(tail) : undefined;
    const disclosures = new Map(Array.from(tail.querySelectorAll<HTMLDetailsElement>(':scope > details[data-history-row]'))
      .map((node) => [node.getAttribute('data-history-row'), node.open]));
    const ctx: TraceContext = {
      modelId: this.modelId, h, childNames: childNamesOf(this.modelId, state), stateWord: state.stateWord,
      settled, offeredRule, cards, display: displayOf(state),
      chosen: drafts?.chosen ?? new Map(), typed: drafts?.typed,
      ...(pathMessages ? { pathMessages } : {}),
      ...(state.approvals ? { approvals: state.approvals } : {}),
    };
    const next = renderHistoryWindow(tail, rows, (row) => {
      const node = drawRow(row, ctx);
      if (drafts && row.item.kind === 'approval') restoreApprovalNote(node, drafts.notes);
      const open = disclosures.get(row.key);
      if (open !== undefined && node.tagName === 'DETAILS' && row.item.kind !== 'approval') {
        (node as HTMLDetailsElement).open = open;
      }
      return node;
    }, { hasEarlier }, this.drawn,
      sameContext ? this.pinned(rows, settled) : new Set(), () => {
        paintHistoryStatus(tail, line);
        if (prior?.chat === signature.chat) return;
        tail.querySelector(':scope > [data-history-end]')?.remove();
        const undelivered = drawUndelivered(state);
        if (undelivered) tail.appendChild(undelivered);
      }, notePaint);
    if (next === this.drawn) return false;
    this.drawn = next;
    this.drawnSignature = signature;
    this.drawnLine = line;
    this.drawnHasEarlier = hasEarlier;
    this.drawnSettled = settled;
    return true;
  }
}
