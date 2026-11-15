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

/** Everything the tail draws, reduced to a value two renders can be compared
 *  on.
 *
 *  A rebuild replaces every row, which is not free: a row destroyed between a
 *  finger going down and the click firing takes the tap with it, silently. A
 *  single-question, single-select approval card submits on the tap itself —
 *  there is no select-then-confirm step to retry from — and an activity map is
 *  published every few seconds while any resident is working. So the tail is
 *  drawn only when something it draws has actually moved.
 *
 *  Every input `refreshTail` reads is one of these, and nothing else:
 *
 *  - `modelId` and `h`, which the gap button and every row's handlers close
 *    over.
 *  - `frames`, compared by object identity in order. A frame is immutable once
 *    it reaches the cache — `TraceCache.append` returns early on a sequence it
 *    already holds rather than replacing it, and a multi-part record is joined
 *    into a new object before it gets there — so identical objects in identical
 *    order mean identical rows. Length and last sequence would not: a backfilled
 *    record can be spliced into the middle of a full ring, evicting the oldest
 *    and moving neither.
 *  - `gapCount`, the marker's own text, and `null` for no marker.
 *  - `stateWord`, which every approval card reads to decide whether it can be
 *    answered and what to say when it cannot.
 *  - `approvals`, flattened to a string: what the server said about each
 *    decision this device sent.
 *  - `chat`, the undelivered-message row.
 *  - `divider`, the "stopped here" line as rendered — which folds in the mode
 *    and the clock, the only two things it varies with.
 *  - `harness`, which decides how every frame's body is read at all.
 *
 *  The set of options chosen on a multi-select card is deliberately *not* here,
 *  and neither is what has been typed into a question's answer field. Both
 *  live on the nodes they were made on and are updated in place, so a skipped
 *  rebuild preserves them exactly; putting either in the signature would
 *  rebuild the card on every tap and on every keystroke, which is the defect
 *  this exists to prevent. */
interface TailSignature {
  modelId: string;
  h: Handlers;
  frames: readonly Frame[];
  gapCount: number | null;
  stateWord: string;
  approvals: string;
  chat: string | null;
  divider: string | null;
  /** Which harness's records these rows were read with.
   *
   *  A resident's harness never changes, but the app's knowledge of it does: a
   *  freshly launched session emits trace frames before its activity-map row
   *  arrives, and the tail is drawn from `undefined` first and from the real
   *  answer afterwards — on the very same frame objects. Without this the
   *  second draw is skipped as "nothing moved" and those first records stay
   *  drawn as unrecognised for as long as the session stays open. */
  harness: Harness;
  /** Folded coordinator outcomes can change while the stored frame list stays
   *  the same. Include their stable message/stage pairs so the tail redraws
   *  delivery truth without introducing a second state owner. */
  coordinatorMessages: string;
  /** The names a typed child link is drawn with. A child's row usually lands
   *  after the record that links to it, so the tail redraws when a name it
   *  shows arrives. */
  childNames: string;
  /** Whether the session is a native child's — the one pane that draws the
   *  control plane's child receipts. The row saying so can land after the
   *  receipts, which were drawn as nothing until it did. */
  nativeChild: boolean;
  /** The two Conversation switches. Each changes rows already on screen —
   *  every model bubble, and whether a Codex reasoning item draws a row — so
   *  a flip with the same frames would otherwise be skipped as "nothing
   *  moved" and leave the screen half one way and half the other. */
  formatMessages: boolean;
  thinkingAnimation: boolean;
}

/** Names of this session's immediate children, off the activity map the
 *  caller holds. Only immediate children: those are the only rows a typed
 *  link in this conversation can open. */
function childNamesOf(modelId: string, state: SessionState): Map<string, string> {
  const names = new Map<string, string>();
  for (const row of state.allModels ?? []) if (row.parent_id === modelId) names.set(row.id, row.name);
  return names;
}

function childNamesKey(names: ReadonlyMap<string, string>): string {
  return JSON.stringify([...names].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
}

/** The one child-link row a run of consecutive delegation links folds into.
 *  Rows are folded on the exact child they open, never on the generic
 *  "open the list" link, whose meaning is different and whose repeats are
 *  left alone. The newest item's status wins and the count says how many
 *  stood here. */
interface TailRow {
  item: TraceItem; ts: number; key: string; seqs?: number[];
  /** The records a coordinator message row stands for, by sequence, first
   *  one first. See `foldCoordinatorMessages`. */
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

/** One row per coordinator message, however many of its records are held.
 *
 *  The control plane stores a record for every delivery stage a message
 *  reaches — waiting, sent, then received or delivered — each under the same
 *  `message_id`, on the trace of every participant. Drawn one row per record,
 *  the sender read the same message three times over, each copy carrying the
 *  final label. So the row stands at the *first* of a message's records that
 *  is held, and says the latest stage any of them reached, folded by the same
 *  forward-only rule the app's own projection uses. The projection's stage,
 *  where there is one, is already on every item (`applyCoordinatorProjection`)
 *  and so is what the fold arrives at.
 *
 *  The splice path keeps the same rule by hand (`spliceRows`): a later stage
 *  arriving for a message already on screen updates that row in place and
 *  adds none. The sequences a row stands for are recorded on it
 *  (`MESSAGE_SEQS`) so an eviction that takes the first of them, and would
 *  move the row, is known to need a full draw. */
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

/** Which records a coordinator message row stands for, by sequence. */
const MESSAGE_SEQS = 'data-message-seqs';

function messageSeqsOf(row: Element): number[] {
  const absorbed = row.getAttribute(MESSAGE_SEQS);
  if (absorbed !== null) return absorbed.split(',').map(Number);
  return [seqOf(row.getAttribute('data-key') ?? '0:0')];
}

/** Which records a folded row stands for, by sequence, so the splice path
 *  can trim it when the ring evicts some of them and draw exactly what a
 *  fresh draw of the surviving frames would. */
const DELEGATION_SEQS = 'data-delegation-seqs';

function drawRow(row: TailRow, ctx: TraceContext): HTMLElement {
  const node = traceRow(row.item, row.ts, { ...ctx, seq: seqOf(row.key) });
  node.setAttribute('data-key', row.key);
  if (row.seqs && row.seqs.length > 1) node.setAttribute(DELEGATION_SEQS, row.seqs.join(','));
  if (row.messageSeqs && row.messageSeqs.length > 1) node.setAttribute(MESSAGE_SEQS, row.messageSeqs.join(','));
  return node;
}

/** The rows one frame draws. `at` is the frame's position in `state.frames`,
 *  which the callers already hold; it is how a record reaches its neighbours. */
function conversationItems(frame: Frame, at: number, modelId: string, state: SessionState): TraceItem[] {
  const traceChannel = `trace/${modelId}`;
  // What an older server stored on an owner's unidentified channel, drawn in
  // the Unidentified sub-agent view (the only place that channel is read):
  // the record it held, and its own notes as notes.
  if (frame.type === 'native_unattributed' || frame.type === 'native_attribution_diagnostic') {
    if (!frame.channel.startsWith('native-unattributed/')) return [];
    const body = frame.body as Record<string, unknown> | null;
    if (frame.type === 'native_attribution_diagnostic') {
      return typeof body?.diagnostic === 'string' ? [{ kind: 'note', text: body.diagnostic }] : [];
    }
    return toTraceItems(body?.raw ?? frame.body, harnessOf(state));
  }
  if (frame.type === 'native_resolution') {
    // Only a resolution published on the child's own trace carries the one
    // raw attributed record, and only a native child's pane draws it. The
    // owner-side marker is a different record: it names `resolved_to` and
    // carries no raw, and never draws anywhere. The child-side body is the
    // control plane's envelope — `event_id`, `raw`, `folds_fallback`,
    // `diagnostic` — handed to the parser intact, so a folded
    // `native/delegation-detail` draws exactly as a direct one does.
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
  // A native child's receipts — its transcript, its inter-agent messages, the
  // detail of its delegation, the notifications routed to it — are drawn in
  // the child's own pane and nowhere else. The rule reads the envelope, not
  // the method or the channel: a parent conversation (any resident that is
  // not itself a native child) draws no receipt at all, and a frame from
  // another channel draws none in any pane. Operator, verbatim: "the
  // sub-agent messages still flood the main conversation. They shouldn't."
  if (isNativeReceipt(frame.body) && (state.native === undefined || frame.channel !== traceChannel)) return [];
  if (repeatsLastMessage(frame, at, state)) return [];
  return applyCoordinatorProjection(toTraceItems(frame.body, harnessOf(state)), state);
}

/** The rows one frame draws on this phone: what it says, with each thinking
 *  signal resolved by the Thinking animation switch. */
function drawnFrameItems(frame: Frame, at: number, modelId: string, state: SessionState): TraceItem[] {
  return drawnItems(conversationItems(frame, at, modelId, state), displayOf(state).thinkingAnimation);
}

/** What the conversation draws of a record's items, once the Thinking
 *  animation switch has been read. The only place the switch is read for
 *  thinking: the reader names a thinking signal and decides nothing about it.
 *
 *  - A Claude signal never draws a row, on or off — it did not before the
 *    switch existed either.
 *  - A Codex reasoning item draws no row while the gears are on. Off, it draws
 *    as it always did, the unrecognised row: one per item, so the record of it
 *    starting (which the shim now keeps too) draws nothing and the finished one
 *    draws the row. One with neither stamp is drawn, as every stored one was.
 *  - A wrapper (an imported record, a child's transcript, a parent's turn in a
 *    child's pane) is resolved inside, and is dropped when everything it
 *    wrapped was; one that wrapped nothing to begin with is left as it was. */
export function drawnItems(items: readonly TraceItem[], thinkingAnimation: boolean): TraceItem[] {
  const out: TraceItem[] = [];
  for (const item of items) {
    const drawn = drawnItem(item, thinkingAnimation);
    if (drawn !== null) { out.push(drawn); continue; }
    // An imported record marks its last item "never answered". Where that item
    // is a signal that draws nothing, the mark moves to the last one drawn, so
    // the record still says it.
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

/** Whether the model is thinking right now: the gears' one question.
 *
 *  The session is running, and the newest record that draws something or is a
 *  thinking signal is a thinking signal. Records that draw nothing are walked
 *  past — a Codex rate-limit update mid-thought, a child's receipt in the
 *  parent's pane, a repeated `result` — through the same projection the tail
 *  draws from, so the gears and the screen cannot disagree about what is
 *  there. A signal inside a wrapper is history, not now, and is walked past
 *  too.
 *
 *  One drawable record is ordered after what caused it: the control plane
 *  writes an operator message only after its write to the shim succeeds. The
 *  Codex shim can consume that write and trace the new turn's reasoning before
 *  the control-plane thread appends the successful-delivery echo. In that
 *  order, the echo is walked past to the nearest meaningful record. Reasoning
 *  starting *or completing* still means the turn may be working; the shim's
 *  ordered `codex_turn_completed` marker is the authoritative boundary that
 *  stops the look-back from reaching reasoning in an earlier turn.
 *
 *  A `result` is the end of a turn and stops the gears however it draws, which
 *  is asked before anything is walked past: a `result` repeating the reply
 *  draws nothing, and walking past it would find the thinking before it.
 *  Codex instead sends an ordered turn-completed event whose hidden marker
 *  stops the gears even when no visible record follows the reasoning. Stored
 *  traces from before that marker existed acquire no boundary retroactively;
 *  those histories can keep the gears until a later record arrives or the
 *  session stops. */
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

/** Whether a Claude `result` only says again what the assistant's last message
 *  already said, in which case it draws nothing. Claude closes every turn with
 *  one, and its text is nearly always that message word for word.
 *
 *  Decided here because this is where a record's neighbours are in reach: the
 *  frames are whole records by now, rejoined below the cache, so the look-back
 *  reads records and never pieces. It walks back no further than the previous
 *  `result` or `user` record — the turn this one closes — and compares with the
 *  nearest assistant text in it, trimmed. A record held without the one it
 *  repeats (a history page that begins at it) draws it; when the earlier page
 *  lands the frames are replaced, the tail is drawn in full, and this is asked
 *  again. Anything other than a successful result with text draws as before. */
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

/** A coordinator message's durable delivery projection is monotonic across
 *  replay. The trace frame remains the raw envelope and supplies its content;
 *  this only substitutes the folded stage, so an older frame cannot move a
 *  message backwards from harness acceptance to transport acceptance. */
function applyCoordinatorProjection(items: TraceItem[], state: SessionState): TraceItem[] {
  if (!state.coordinatorMessages?.size) return items;
  return items.map((item) => {
    if (item.kind !== 'coordinatorMessage') return item;
    const projection = state.coordinatorMessages!.get(item.messageId);
    return projection ? { ...item, stage: projection.stage } : item;
  });
}

/** What the tail currently on screen was drawn from, plus the one derived
 *  value the splice path below cannot afford to recompute.
 *
 *  `settled` is what the trace already records as the outcome of each request,
 *  and it is the only thing either path derives from the trace as a *whole*
 *  rather than from one record — which is what makes `spliceRows`' refusal of
 *  an arriving outcome a complete guard rather than a partial one.
 *  Recomputing it means walking every frame's body through `toTraceItems`,
 *  which is the per-record cost of the whole conversation that splicing
 *  exists to stop paying.
 *
 *  Carried across a splice rather than recomputed, which also means it keeps
 *  request ids whose records have since been evicted from the front. That
 *  over-approximates in the only harmless direction: the request card those
 *  ids belong to was drawn before its outcome and so was evicted first, and a
 *  card that is no longer on screen cannot offer a button — nor say anything
 *  about the outcome held against it.
 *
 *  Carried rather than left empty for the splice path, for a reason today's
 *  fixtures do not produce. A card built by a splice is normally a request
 *  that has only just arrived, and an outcome cannot precede the request it
 *  resolves — so an empty map would usually do. But `TraceCache.append` dedups
 *  by sequence, so a request *re-emitted at a new sequence* after its outcome
 *  is a new frame, not a duplicate, and it appends. That is the replay path
 *  this project already supports for a request held across a link that drops.
 *  With an empty map, the redrawn card would offer buttons for a request the
 *  harness has already resolved.
 *
 *  What is carried for such a request is the last outcome the rebuild saw,
 *  which is the right one for exactly the reason the request was redrawn: the
 *  rows are walked in trace order, so that is the most recent thing the trace
 *  says became of it, and a card asking again about a resolved request has to
 *  report where the request stands now rather than where it first stood. */
interface DrawnTail {
  signature: TailSignature;
  settled: Map<string, ApprovalOutcome>;
}

/** What the tail currently on screen was drawn from. Held against the tail
 *  node rather than in the module's own state, so two sessions rendered into
 *  two roots cannot read each other's. */
const drawnTail = new WeakMap<HTMLElement, DrawnTail>();

/** Statuses flattened by request id, sorted so a map rebuilt in a different
 *  insertion order does not read as a change. Only what the card draws: the
 *  key it is looked up by, the state, and the server's own result word.
 *
 *  Flattened through JSON rather than joined on a separator character: every
 *  field here is server-supplied text, and two different maps flattening onto
 *  one string is a change this would then not be able to see. */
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

/** The harness whose records this tail is reading. Absent means Claude — the
 *  wire omits the field for the default, and a session whose activity-map row
 *  has not arrived yet has nothing to read it from. Written once so the
 *  signature and both mapper calls cannot answer it differently. */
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

/** How this phone draws a conversation. Absent reads as the defaults. */
function displayOf(state: SessionState): DisplayPrefs {
  return state.display ?? DEFAULT_DISPLAY_PREFS;
}

/** Which of the drawn inputs differs between two signatures: one word per
 *  field of `TailSignature`, with `records` standing for `frames` however they
 *  differ. Reported rather than reduced to a boolean because it is the whole
 *  of what a rebuild can say about itself — see `TailRebuildReason`. */
type TailChange =
  | 'model-id' | 'handlers' | 'gap' | 'state-word'
  | 'approvals' | 'chat' | 'divider' | 'harness' | 'coordinator-projection' | 'child-names'
  | 'native-child' | 'format-messages' | 'thinking-animation' | 'records';

/** Why the tail was drawn in full rather than left alone or spliced.
 *
 *  Several unrelated changes reach the same rebuild, and a rebuild replaces
 *  every row — so a test that finds a node it expected to survive can say only
 *  that two identical-looking rows are different objects. Recorded on the tail
 *  (`data-tail-rebuild`) so that failure names its own cause instead of
 *  leaving three candidates to be told apart after the fact.
 *
 *  The word names the *first* thing that made a splice impossible, in the
 *  order `tailPlan` asks: a frame list the splice cannot express, then the
 *  drawn input that moved, then a record `spliceRows` refuses. Where two
 *  things changed at once, the earlier question is the one answered — the
 *  reason describes the decision taken, not everything that was true when it
 *  was taken. */
export type TailRebuildReason =
  // Every drawn input but `frames`, which never reaches the tail under its own
  // word: a frame list that differs is always described by one of the shape
  // reasons below, through `CHANGE_REASON`.
  | Exclude<TailChange, 'records'>
  // Nothing is drawn against this tail node: a session just opened, or a
  // shell rebuilt around a new tail.
  | 'first-draw'
  // A tail drawn with no records at all, saying its first word.
  | 'first-record'
  // Every record gone.
  | 'no-records'
  // The oldest record wanted is not one of the records drawn.
  | 'records-replaced'
  // Fewer records wanted than are on screen, which no front-drop expresses.
  | 'records-shrank'
  // A record backfilled into the middle: the surviving rows are no longer in
  // the order they were drawn.
  | 'records-diverged'
  // An arriving outcome closes an approval card further up the tail, which
  // the splice path never revisits.
  | 'approval-outcome'
  // The ring evicted the first record of a coordinator message whose later
  // records are still held, so its one row moves down to the first of those.
  | 'message-row-moved';

/** What a difference in each drawn input means for the rebuild that follows.
 *  A `Record` over `TailChange` rather than a cast, so a field added to
 *  `TailSignature` and compared in `tailChange` cannot reach the tail as a
 *  reason nobody chose a word for. */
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

/** Stamped by the full draw on the rows that close the tail below every
 *  record — the stopped-here divider and the undelivered-message row — so the
 *  splice path can find where the records end without counting from either
 *  end. See `spliceRows` for why it is read rather than calculated. */
const TAIL_END = 'data-tail-end';

/** Where a full draw says why it happened, and how many times this tail's rows
 *  have been destroyed and redrawn. On the tail node, which no rebuild
 *  replaces, so both survive the rows they describe — and readable from a test
 *  without a log.
 *
 *  The count is of *rebuilds*, so a tail that has only ever been drawn once
 *  reads `0` beside a reason of `first-draw`: nothing was destroyed, and a
 *  count that included the first draw would make `1` ambiguous between one
 *  rebuild and none. */
const TAIL_REBUILD = 'data-tail-rebuild';
const TAIL_REBUILDS = 'data-tail-rebuilds';

/** How the frames now wanted differ from the frames drawn, when the only
 *  difference is that the two ends moved: `dropped` fell off the front and
 *  `added` arrived at the back, with everything between them untouched. */
interface TailDelta {
  dropped: readonly Frame[];
  added: readonly Frame[];
}

/** What a refresh is about to do to a tail already on screen: move its two
 *  ends, or draw it in full for the named reason. A union rather than
 *  `TailDelta | null`, so the answer that cannot splice carries why — the
 *  refusals are spread through the walk below and each one is the only place
 *  that knows what it just found. */
type TailPlan = { splice: TailDelta } | { rebuild: TailRebuildReason };

/** The delta between the tail on screen and the tail now wanted, when it is
 *  one this splice can perform; otherwise the reason it has to be drawn in
 *  full.
 *
 *  **Both ends move, and the front end is not the rare one.** The trace cache
 *  is bounded per channel and evicts from the front, so once a live session
 *  has filled it every arriving record also drops the oldest one — the frame
 *  list stops growing and starts sliding. A test that asked only "is what is
 *  drawn a prefix of what is wanted" answers no to every single record from
 *  that point on, which is not a rare fallback: it is the steady state of any
 *  conversation long enough to be worth scrolling back through, and it made
 *  one arriving record cost a thousand nodes destroyed and rebuilt. The
 *  earlier shape of this function said as much in one line — it returned early
 *  unless `next.frames` was strictly *longer* than what was drawn, and at a
 *  full cache the length never changes again.
 *
 *  Everything outside `frames` has to be identical, because each of those
 *  inputs is drawn by a row this path never revisits: the gap marker leads the
 *  tail, the divider and the undelivered-message row close it, and `stateWord`
 *  and `approvals` are read by every approval card in between. A change to any
 *  of them is a change to rows already on screen.
 *
 *  "Identical" is asked of `sameTail` rather than restated here, and that is
 *  structural rather than tidiness. Two lists of the same comparisons drift the
 *  moment a field is added to `TailSignature` and wired into only one of them,
 *  and the compiler cannot see it: an object literal satisfies the type whether
 *  or not anything reads the new field. The two directions of that drift are
 *  not equally bad — the redraw path would merely rebuild when it could have
 *  spliced, while this one would *splice where it should rebuild*, leaving a
 *  row on screen that no longer says what it should. So the question asked is
 *  the whole of `sameTail`, over the frames both sides still hold: everything
 *  but `frames` compared as-is, and the surviving frames compared in order,
 *  through the same loop.
 *
 *  Frames are compared by object identity, which is what makes this sound
 *  rather than a guess: a frame is immutable once it reaches the cache, so the
 *  same objects in the same order would rebuild to exactly the rows already
 *  drawn. Length and last sequence would not be sound — and neither would
 *  "the first frame differs, therefore everything moved", which is what
 *  eviction looks like from the outside and is precisely the case this exists
 *  to handle cheaply.
 *
 *  A record backfilled into the *middle* still draws in full, and still
 *  should: the surviving frames would then not sit in the order they were
 *  drawn, so the rows on screen are no longer the rows wanted. That case fails
 *  the identity walk below and falls through to a rebuild. */
function tailPlan(drawn: TailSignature, next: TailSignature): TailPlan {
  const oldest = next.frames[0];
  if (!oldest) return { rebuild: 'no-records' };
  // Where what is still wanted begins in what was drawn. Identity, not
  // sequence: the cache hands out the same objects, and a sequence match would
  // accept a re-emitted record as the one already on screen.
  let from = 0;
  while (from < drawn.frames.length && drawn.frames[from] !== oldest) from += 1;
  if (from === drawn.frames.length) {
    // Nothing drawn to keep, told apart from records that moved: a tail that
    // held no records at all is a session saying its first word, and reading
    // that as a trace replaced wholesale sends the next reader looking for a
    // replacement that never happened.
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

/** Drops the rows of `delta.dropped` off the front of a tail already on screen
 *  and draws `delta.added` onto its end, touching no node between them.
 *
 *  Not touching them is the point, not an optimisation detail. Every row the
 *  reader has invested something in lives on the node itself: an expanded
 *  disclosure's `open`, the options chosen on a multi-select card, the words
 *  typed into a question's answer field, and a finger already down on a
 *  control whose row is about to be destroyed underneath it. The full path
 *  rescues the first three by hand and cannot rescue the last at all; this path has nothing to rescue in the span it
 *  keeps, so the restore logic there is deliberately absent here rather than
 *  reproduced — running it would mean reading state off rows this function
 *  never rebuilt.
 *
 *  Returns `true` when the splice happened, and otherwise the reason it
 *  refused — **having touched nothing**. `approval-outcome` is the only
 *  refusal today: an approval card must stop offering its buttons once the
 *  outcome for that request arrives, and that card sits further up a tail this
 *  path does not revisit, so an outcome is a change to rows already drawn and
 *  the caller falls back to the full rebuild. The reason is returned rather
 *  than left for the caller to infer from a bare `false`, because this
 *  function is the only place that knows what it found — a second refusal
 *  added here would otherwise be reported under the first one's word, with
 *  nothing failing to compile.
 *
 *  Every refusal is decided before the first node is removed, because a splice
 *  half-performed and then refused would leave the caller rebuilding from a
 *  tail that no longer matches any signature. */
function spliceRows(
  tail: HTMLElement, delta: TailDelta, drawn: DrawnTail,
  modelId: string, state: SessionState, h: Handlers,
): true | TailRebuildReason {
  const rows: TailRow[] = [];
  // What arrived is the end of `state.frames` (`tailPlan` cut it from there),
  // so each added frame's position counts back from the end.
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
    // Empty, and never read on this path. Only an `approvalResolved` row
    // consults it, and this function returns above without touching a node the
    // moment one of those is among the arriving records — an outcome changes a
    // card further up the tail, so it is always a full rebuild. Carrying a
    // stale copy across the splice would be a set nothing reads that could
    // nonetheless disagree with the trace.
    offeredRule: new Set<string>(),
    ...(state.approvals ? { approvals: state.approvals } : {}),
    // Empty rather than read back off the tail. What `chosen` carries is the
    // taps a rebuild would have destroyed, and this path destroys nothing —
    // every card already on screen keeps its own choices on its own buttons.
    // A card built here is a request that has only just arrived, so there is
    // no earlier tap on it to carry across.
    chosen: new Map(),
    // Empty for the same reason, and load-bearing in the same way: a field the
    // operator is typing into belongs to a card this path does not rebuild, so
    // its words are still on their own input node. Harvesting them here would
    // be reading state off rows this function never touched.
    typed: new Map(),
    display: displayOf(state),
  };
  // The evicted end. Rows are removed by the sequence their key names rather
  // than by counting from the front: one frame can draw several rows and can
  // draw none at all, so a count would be an arithmetic claim about a DOM this
  // function did not build, and would fail by removing a row that is still
  // wanted — silently, since every row looks alike to a counter. The walk
  // stops at the first row belonging to a frame that survives, so it costs the
  // number evicted and not the length of the tail. It steps over a child with
  // no key, which is the gap marker leading the tail; the rows that close it
  // have no key either and are never reached, because the walk stops long
  // before them.
  //
  // Nothing here touches the reader's scroll offset to make up for the height
  // that just left from above them, and that is a measurement rather than an
  // omission: in WebKit at iPhone metrics, removing rows above the scroll
  // position moves the offset by exactly their height on its own, and the row
  // the reader was looking at does not move. A correction written by hand on
  // top of that is a second scroll write per record, aimed at a position the
  // engine has already reached — and a programmatic scroll write is the one
  // thing on this path that can interrupt a gesture in progress.
  //
  // What the engine cannot preserve is a row it never kept: the full rebuild
  // below empties the container and refills it, destroying the node any such
  // adjustment would be measured against. That is why the reader's place used
  // to slide upward by a record per arrival with `scrollTop` unchanged
  // throughout, and why keeping the surviving rows is the fix rather than
  // arithmetic on the offset.
  const gone = new Set(delta.dropped.map((f) => f.seq));
  // A coordinator message row stands at its first record. Refused here,
  // before anything is removed, when the eviction takes that record but not
  // the message's later ones: a full draw would put the row lower down.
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
      // A folded delegation row stands for several records. When the ring
      // evicts some of them it is trimmed to the survivors — redrawn from the
      // newest surviving frame with the count a fresh draw would give —
      // rather than kept whole or dropped whole. It is the boundary either
      // way, so the walk stops at it.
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
  // The stopped-here divider and the undelivered-message row close the tail,
  // and neither has changed on this path — so new records belong in front of
  // them, not after. Getting that wrong is silent: rows landing below the
  // undelivered-message row make the trace read as though the resident
  // answered a message it never received, and nothing throws.
  //
  // So the insertion point is read off the tail itself, through the marker the
  // full path stamps on exactly those rows (`TAIL_END`), rather than computed
  // as an offset from `tail.children.length`. Arithmetic here would have to
  // trust that the DOM still matches the signature it was drawn from, and
  // would fail by *silently returning null* — appending after the closing rows,
  // the one outcome that must not happen. A query cannot: it finds the closing
  // rows if they are there and appends at the end if they are not, which is
  // right either way. An attribute and not a class, because `gapmark` is worn
  // by the divider and by the gap marker that *leads* the tail, and a class
  // match could not tell the two ends apart.
  // One row per coordinator message, on this path as on the full draw
  // (`foldCoordinatorMessages`). A record for a message whose row is already
  // on screen — or already among this batch — adds no row: it moves that
  // row's stage forward in place and is recorded as one of the records the
  // row stands for. Looked up after the evicted rows are gone, so a message
  // whose every earlier record was evicted is drawn afresh here, at the record
  // that is now its first.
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
  // One insertion rather than one per row: a fragment costs the observer the
  // same node count either way, and costs the engine a single layout instead
  // of one per record in a burst.
  const batch = document.createDocumentFragment();
  // The row a delegation link would fold into: the last record on screen
  // before the closing rows, or the last row of this batch. Folding here
  // keeps the splice path drawing exactly what the full draw would.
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

/** Writes a new count into a marker `gapMarkerRow` built for a count on the
 *  same side of `GAP_PAGE`, touching only the count's own text. The words are
 *  the ones `gapMarkerRow` writes; the controls and their listeners stay. */
function patchGapMarker(marker: Element, count: number): void {
  marker.setAttribute('data-missing', String(count));
  const all = marker.querySelector('[data-expand-all]');
  if (all) all.textContent = count > GAP_PAGE ? `Load all ${count}` : `Show ${count} earlier`;
}

/** The gap marker: the first row of the tail whenever records are missing
 *  above it. Built on its own so that a change to the count alone can patch
 *  this one node rather than rebuild the whole tail (`refreshTail`). */
function gapMarkerRow(count: number, modelId: string, h: Handlers): HTMLElement {
  const marker = el('div', { className: 'gapmark' });
  // How many stored records are missing, for the tests that follow a walk.
  marker.setAttribute('data-missing', String(count));
  marker.appendChild(el('span', { className: 'rule' }));
  // What the marker means, in words true of both ways a gap appears: records
  // this app does not have. It said "while disconnected", which was the only
  // cause until opening a session began asking for the end of a conversation
  // rather than all of it — the rest of an overnight trace is not an outage,
  // and saying so would have made the marker a lie on the commonest path it
  // now appears on.
  //
  // Past a page there are two things a reader can want, and one control
  // could only ever mean one of them: another screenful, or the whole
  // conversation. Both counts are the real ones — how many the first tap
  // brings, and how many there are — so neither tap is a guess about how
  // much is about to come down the tunnel.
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
    // Below a page the two choices are the same choice, so the marker states
    // what is missing and offers the one thing there is to do with it.
    const gapBtn = el('button', {}, `Show ${count} earlier`);
    gapBtn.setAttribute('data-expand-all', '');
    gapBtn.addEventListener('click', () => h.onExpandGap(conversationChannel(modelId)));
    marker.appendChild(gapBtn);
  }
  marker.appendChild(el('span', { className: 'rule' }));
  return marker;
}

/** The trace tail, and its leading gap marker. Kept pinned to the bottom if it
 *  already was — scrolling back through a trace must not be interrupted by
 *  unrelated control traffic (a heartbeat, say) re-rendering this view.
 *
 *  Returns without touching a node when nothing it draws has changed; see
 *  `TailSignature` for what that decision is made of. An activity map moves the
 *  state pill and the action bar and nothing in here, so it now leaves the
 *  trace — and any tap in flight over it — alone.
 *
 *  Three outcomes, in the order they are tried: nothing changed and nothing is
 *  touched; the rows on screen are the rows now wanted with something gone
 *  from the front, something arrived at the back, or both, so only those two
 *  ends are touched (`tailPlan` and `spliceRows` above); or the tail is drawn
 *  in full. The last is for the changes that genuinely move every row, and is
 *  where the work of rescuing what a rebuild destroys lives. */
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
      // The existing tail snapshot also knows retained non-message frames.
      // Reconsider them only when the interpretation or formatting changes.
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
  // The common case, and until now the expensive one: a resident spoke, and
  // every row already on screen is a row still wanted. Rebuilding for it costs
  // a node destroyed and a node created per record in the conversation, paid
  // again on the next record — so a phone got slower the longer the operator
  // talked to it, which is the opposite of what a long conversation should
  // cost. Splicing costs the rows that actually moved.
  //
  // Only `atBottom` can decide the pin here, and that is enough: `fresh` means
  // a session was just opened, and `renderSession` builds a new tail node for
  // that, so `drawnTail` has nothing for it and this branch is unreachable
  // with `fresh` set. Reading it here would be a condition that never fires,
  // which is worse than an absent one — the next reader takes it for a case
  // that has been thought about. A reader at the bottom follows the
  // conversation; one scrolled back keeps their place, and a reader whose rows
  // survive keeps it without anything here writing an offset at all — see
  // `spliceRows` for what was measured about that. `atBottom` is read before
  // anything moves either way.

  // Why the tail is about to be drawn in full. `first-draw` until something
  // says otherwise: with nothing drawn against this node there is no splice to
  // consider and no signature to compare, which is a state of the world rather
  // than a decision either of them took. Every other word comes from the one
  // place that found the thing it names.
  let reason: TailRebuildReason = 'first-draw';
  if (drawn) {
    // The count alone moving is a change to one row, the marker, and on a
    // full cache it moves with every live record (`Conn.noteEvicted`):
    // rebuilding the whole tail for it would make each record cost the
    // conversation again. Replaced in place, and the rest planned as usual.
    let base = drawn.signature;
    const marker = tail.firstElementChild;
    if (base.gapCount !== null && signature.gapCount !== null && base.gapCount !== signature.gapCount
      && marker !== null && marker.classList.contains('gapmark') && !marker.hasAttribute(TAIL_END)) {
      // The same controls are patched rather than replaced: on a busy session
      // this runs with every live record, and a tap whose finger went down on
      // a button that is then swapped for a new one lands on nothing. Only
      // crossing a page, where one control becomes two or two become one,
      // builds the marker again.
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
  // Written where it survives the destruction it describes: `replaceChildren()`
  // empties this node rather than replacing it, so the attribute outlives the
  // rows it explains.
  //
  // The count is what makes the reason readable as a claim about a particular
  // moment. Read either side of an event, it says whether a rebuild happened
  // in between and therefore whether the word belongs to that event, rather
  // than to some earlier one a splice has since drawn over. A first draw is
  // not counted: it destroys nothing, and counting it would make `1` mean
  // either one rebuild or none — an ambiguity that has already cost one
  // detour, on the single live capture this instrumentation has.
  tail.setAttribute(TAIL_REBUILD, reason);
  if (drawn) tail.setAttribute(TAIL_REBUILDS, String(Number(tail.getAttribute(TAIL_REBUILDS) ?? 0) + 1));
  else if (!tail.hasAttribute(TAIL_REBUILDS)) tail.setAttribute(TAIL_REBUILDS, '0');
  // A tool disclosure the reader expanded lives on that <details> node's own
  // `open` property, which replaceChildren() below is about to destroy along
  // with every other row — on a live session records arrive continuously, so
  // without this a disclosure could never be held open long enough to read.
  // Position is not identity: the gap marker is prepended to this same tail,
  // so a marker appearing or closing shifts every index by one and would
  // reopen whichever row inherited the index. The frame's own seq does not
  // move, so rows are keyed on it (plus the item's index within that frame)
  // and carried by that key instead.
  const openByKey = new Map<string, boolean>();
  for (const child of Array.from(tail.children)) {
    const key = child.getAttribute('data-key');
    if (key && child.tagName === 'DETAILS') openByKey.set(key, (child as HTMLDetailsElement).open);
  }
  // The same rescue, for the other thing a rebuild destroys: options chosen on
  // a multi-select approval card that has not been sent yet. Still needed once
  // the tail stops rebuilding for frames it does not draw: choosing several
  // options takes several taps over several seconds, and any record the
  // resident emits in that time is a real change to the trace and a real
  // rebuild. Keyed on the request id rather than the frame's seq — that is the
  // identity the choice belongs to, and the card is answering a request, not
  // describing a frame.
  //
  // Read back by `data-option-key` and not by the visible label: one card can
  // ask two questions offering the same words, and rescuing by label would put
  // a choice back under a question nobody answered.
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
  // The third thing a rebuild destroys, and the one with nothing to recover
  // it from: words half-typed into a question that offers no options. A
  // chosen option can be tapped again from what is on the screen; a pasted
  // token is gone, and the operator has to go and find it a second time.
  //
  // Read off `data-answer-text`, which carries the question's position, so a
  // card asking two questions puts each answer back under the question it was
  // written for. The same shape as `chosen` above, one level deeper: request
  // id, then question position.
  //
  // A field's value is carried whether or not the question asked for a secret
  // answer. It travels no further than this map, which lives as long as this
  // rebuild and is written to no attribute and no store, so a secret is
  // nowhere it was not already — and dropping it would lose exactly the paste
  // this rescue exists for.
  const typed = new Map<string, Map<number, string>>();
  for (const card of Array.from(tail.querySelectorAll('[data-approval]'))) {
    const id = card.getAttribute('data-approval');
    if (!id) continue;
    const words = new Map<number, string>();
    for (const field of Array.from(card.querySelectorAll('input[data-answer-text]'))) {
      const at = field.getAttribute('data-answer-text');
      if (at === null) continue;
      const value = (field as HTMLInputElement).value;
      // An empty field has nothing to rescue, and carrying it would be a
      // claim about a question the operator has not answered.
      if (value !== '') words.set(Number(at), value);
    }
    if (words.size > 0) typed.set(id, words);
  }
  // The fourth thing, and the same loss as the third: the one box at the bottom
  // of a card that asked more than one question, where the operator writes what
  // the options cannot say. One box per card, so one string rather than a map,
  // read off its own attribute — `data-answer-note` and not `data-answer-text`,
  // because a note belongs to no question and must not be put back under one.
  //
  // Put back onto the rebuilt node below rather than handed to the card as it
  // is built, which is what `chosen` and `typed` need. Those two decide whether
  // Send is offered at all — a card with nothing chosen and nothing typed
  // cannot be answered — so they have to be in hand before the button is made.
  // A note does not make a card answerable, so it can be restored afterwards,
  // the same way a reader's fold is.
  const notes = new Map<string, string>();
  for (const card of Array.from(tail.querySelectorAll('[data-approval]'))) {
    const id = card.getAttribute('data-approval');
    if (!id) continue;
    const field = card.querySelector('input[data-answer-note]');
    if (field === null) continue;
    // An empty box has nothing to rescue, and carrying it would be a claim
    // about a card the operator has not written on.
    const value = (field as HTMLInputElement).value;
    if (value !== '') notes.set(id, value);
  }
  tail.replaceChildren();
  // The gap marker lives inside the tail, as the first row — a cut in the
  // historical record reads as part of the trace's flow, not as a banner
  // sitting apart from it.
  if (state.gap) tail.appendChild(gapMarkerRow(state.gap.count, modelId, h));
  // Built in full before anything is drawn, because one row can depend on a
  // later one: an approval card must stop offering its buttons once the
  // outcome record for that request has arrived, and that record is further
  // down the same trace.
  const rows: TailRow[] = [];
  for (const [at, f] of state.frames.entries()) {
    drawnFrameItems(f, at, modelId, state)
      .forEach((item, i) => rows.push({ item, ts: f.ts, key: `${f.seq}:${i}` }));
  }
  const folded = coalesceDelegations(foldCoordinatorMessages(rows));
  const settled = new Map<string, ApprovalOutcome>();
  // Which requests put a rule in front of the operator. Read off the *request*
  // because the resolution cannot say it: an allow that carried no rule and an
  // allow whose rule the server dropped are the same bytes, and only the card
  // above knows whether there was ever a rule to save. Gathered here, with
  // `settled`, for the same reason — it is a fact about the trace as a whole
  // and not about the record being drawn.
  const offeredRule = new Set<string>();
  for (const r of rows) {
    // Last write wins, since the rows are walked in trace order: where a
    // request carries more than one outcome record, the card reports the most
    // recent one rather than the first.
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
    // The row's own state word, the same source the action slot reads, rather
    // than `mode` — which collapses `starting`, `handing-off` and
    // `unreachable` into one value and cannot tell `stopped` from
    // `handed-off` at all.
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
    // Carried in both directions, not only open: the approval card starts
    // open — a resident blocked on a question is not something to go looking
    // for — so a fold the reader made would spring back open on the next
    // record if this only ever re-opened.
    const wasOpen = openByKey.get(key);
    if (row.tagName === 'DETAILS' && wasOpen !== undefined) (row as HTMLDetailsElement).open = wasOpen;
    // The card-level note, back into the box this rebuild just made. Read off
    // the row rather than the tail, so a card drawn twice in one trace cannot
    // take another card's note.
    const requestId = row.getAttribute('data-approval');
    const wasWritten = requestId === null ? undefined : notes.get(requestId);
    if (wasWritten !== undefined) {
      const field = row.querySelector('input[data-answer-note]');
      if (field !== null) (field as HTMLInputElement).value = wasWritten;
    }
    tail.appendChild(row);
  }
  // Where a stopped session's trace ends, worded by `stoppedDivider` above so
  // the same string decides whether this rebuild was needed at all.
  //
  // This row and the one below it are the two that close the tail underneath
  // every record, and each is stamped `TAIL_END` as it is built: that mark is
  // where the splice path inserts, so it has to be put on here, where the rows
  // are made, rather than inferred there from a count.
  if (divider !== null) {
    const row = el('div', { className: 'gapmark' });
    row.setAttribute(TAIL_END, '');
    row.appendChild(el('span', { className: 'rule' }));
    row.appendChild(el('span', { className: 'eyebrow' }, divider));
    row.appendChild(el('span', { className: 'rule' }));
    tail.appendChild(row);
  }
  // Last, chronologically: the one message that never joined the trace above
  // at all, because the resident never received it to echo back. Appended
  // after everything real rather than woven in by timestamp — there is none
  // to sort it by, only "this is the most recent thing this device sent".
  //
  // Dismissible for this send only, by its nonce and its state. For a refusal
  // the control sits in the red line under the bubble, but a tap takes the
  // whole row: a bubble left behind without its mark would read as a message
  // that arrived. The grey "Delivery unknown" row is one line already, so its
  // control stays where `dismissible` puts it, at the row's end.
  // A late receipt keeps the send's nonce, so the state is in the key too:
  // putting away "Delivery unknown" must not put away the refusal that
  // later answers it.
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
  // Recorded last, once the tail on screen is the one this signature
  // describes. Written before the draw it would be a claim about a screen that
  // does not exist yet, and anything that threw part-way through would leave
  // the next render skipping over a half-built tail.
  drawnTail.set(tail, { signature, settled });
}
