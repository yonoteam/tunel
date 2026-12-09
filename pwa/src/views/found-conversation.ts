import { HistoryDiagnostics } from '../diagnostics/history.js';
import { conversationLinkIndicator, type ConversationLink } from './link-indicator.js';
// Show a shell-started Claude Code conversation read-only, with session-style
// messages and tool calls, updating while open as requested by the operator.
// Keep page following and shell rendering together because they share state.
import { backLabel, el, dismissible, clockTime, withToneIcon } from './parts.js';
import { traceRow, type TraceContext } from './session-parts.js';
import { drawnEntries, EDGE_PX } from './session-tail.js';
import { foldCompactionSummaries, toTraceItems, type TraceItem } from '../trace.js';
import { FOUND_LABEL, FOUND_READ_ONLY, FOUND_REFUSAL, FOUND_TOO_LARGE } from '../model/found-words.js';
import {
  FOUND_TRANSCRIPT_REFUSALS, type FoundTranscript, type FoundTranscriptRefusal,
} from '../model/types.js';
import { DEFAULT_DISPLAY_PREFS, type DisplayPrefs } from '../store.js';
import type { Handlers, ModelRow } from './types.js';
import type { FoundCursor, FoundCursorKind } from '../conn.js';
import {
  historyEdge, historyBatch, trimHistoryWindow, type HistoryDirection, type HistoryGeometry, type HistoryRow,
} from '../model/history.js';
import { HistoryDriver } from '../model/history-driver.js';
import { FoundHistorySource } from '../model/found-history-source.js';
import { readHistoryBatch } from '../model/history-read.js';
import { historyReserveNeedsPaint, pinHistoryNewest, observeHistoryWindow, paintHistoryStatus, preservesVisibleHistory, renderHistoryWindow, scheduleHistoryRetry, visibleHistoryKeys, type HistoryPaint } from './history-window.js';
import type { FoundAnswer, FoundAskState } from '../model/found-follow.js';

/** Poll often enough to show replies promptly, using one brief worker read per
 *  tick. Five seconds keeps replies visible soon after they are written.
 *  The heartbeat belongs to the link and usage limits refresh once a minute,
 *  so neither interval serves transcript polling. Units: ms. */
export const FOUND_REFRESH_MS = 5000;

export interface FoundConversationState {
  link?: ConversationLink;
  foundId: string;
  ownerId: string;
  row?: ModelRow;
  /** Retained pages, oldest first, each contiguous with the next. */
  pages: FoundTranscript[];
  /** Narrow refusals to reasons with display sentences. */
  refused?: FoundTranscriptRefusal;
  /** Key by row and reason so repeated refusals stay dismissed across requests. */
  refusalKey?: string;
  inFlight?: FoundCursorKind;
  unanswered: boolean;
  /** The follow cursor tracks the newest answer's `end` even when its page is not retained. */
  followEnd: number;
  /** Follow only while the newest end remains in the window. */
  live: boolean;
  /** The too-large count records transcript lines skipped for exceeding one frame. */
  tooLarge: number;
  /** Omission uses default display preferences. */
  display?: DisplayPrefs;
  window?: readonly FoundRow[];
  historyLine?: string | null;
}

export type { FoundAnswer } from '../model/found-follow.js';

/** Missing session ids and inaccessible saved transcripts persist for the
 *  process lifetime, so stop polling. Other refusals or unanswered requests
 *  can recover, except `gone`, which stops following separately. */
const PERMANENT_REFUSALS: ReadonlySet<FoundTranscriptRefusal> = new Set(['no_session_id', 'not_saved']);

/** The refusal-word mapping uses the unreadable sentence for unknown refusal reasons. */
export function foundRefusalWord(word: string): FoundTranscriptRefusal {
  return (FOUND_TRANSCRIPT_REFUSALS as readonly string[]).includes(word)
    ? word as FoundTranscriptRefusal : 'unreadable';
}

export type FoundFollowEvent =
  | { kind: 'found-opened'; foundId: string };

export interface FoundFollowDeps {
  /** Return the sent nonce or null. The shell records it with `found-asked`. */
  ask(foundId: string, kind: FoundCursorKind, cursor: FoundCursor): string | null;
  /** The model's ask state (`AppState.foundAsk`). */
  askState(): FoundAskState | null;
  dispatch(e: FoundFollowEvent): void;
  /** Notify after changes initiated by a tick or reader request. */
  changed?(): void;
  /** Return a cancellation callback. Omission uses `setInterval`. */
  every?(ms: number, fn: () => void): () => void;
  later?(ms: number, fn: () => void): () => void;
}

/** Request kind belongs to `FoundAskState.inFlight`, not the page-follow state. */
type FollowState = Omit<FoundConversationState, 'inFlight'>;

/** The model owns request correlation: allow one outstanding nonce and reject
 *  answers invalidated by reset, close or reopen. This class owns pages, the
 *  timer and row presence, applying only answers the shell accepted. */
export class FoundFollow {
  readonly foundId: string;
  readonly ownerId: string;
  private own: FollowState;
  private stopped = false;
  /** A permanent refusal cancels polling without disabling row-presence updates. */
  private parked = false;
  private closed = false;
  /** The left-map flag requires observed map absence before treating presence as a return.
   *  A live process check can answer `gone` before the next map scan removes it. */
  private leftMap = false;
  private cancelTimer: () => void;
  private readonly every: (ms: number, fn: () => void) => () => void;
  private readonly source: FoundHistorySource;
  private readonly history: HistoryDriver;
  readonly diagnostics: HistoryDiagnostics;
  private display = DEFAULT_DISPLAY_PREFS;
  private olderAt = 0;
  private newerAt = 0;
  private active: AbortController | null = null;
  private deferred: { direction: HistoryDirection; reader: boolean } | null = null;
  private view: {
    tail: HTMLElement;
    observer: ReturnType<typeof observeHistoryWindow>;
    paint?: (state: FoundConversationState, floor: boolean, observe: (paint: HistoryPaint) => void) => boolean;
  } | null = null;

  constructor(foundId: string, ownerId: string, private readonly deps: FoundFollowDeps) {
    this.foundId = foundId;
    this.ownerId = ownerId;
    this.own = {
      foundId, ownerId, pages: [], unanswered: false, followEnd: 0, live: false, tooLarge: 0,
    };
    this.every = deps.every ?? ((ms: number, fn: () => void) => {
      const t = setInterval(fn, ms);
      return () => clearInterval(t);
    });
    this.diagnostics = new HistoryDiagnostics(() => this.view?.tail ?? null, foundId);
    this.history = new HistoryDriver({
      observe: (note) => this.diagnostics.note(note),
      changed: () => this.notify(),
      read: (direction) => { void this.load(direction); },
      cancelRead: () => {
        this.active?.abort();
        this.active = null;
      },
      later: deps.later ?? scheduleHistoryRetry,
    });
    this.source = new FoundHistorySource(
      (kind, cursor) => this.deps.ask(this.foundId, kind, cursor), () => this.pending(),
    );
    this.send('tail', undefined);
    this.cancelTimer = this.every(FOUND_REFRESH_MS, () => this.tick());
  }

  /** The state getter omits an outstanding request once following stops. */
  get state(): FoundConversationState {
    const inFlight = this.stopped ? undefined : this.ask()?.inFlight;
    const state = { ...this.own, historyLine: this.history.status };
    return inFlight === undefined ? state : { ...state, inFlight };
  }

  /** Following has stopped. A returned row may restart it unless explicitly closed. */
  get ended(): boolean { return this.stopped; }

  private ask(): FoundAskState | null {
    const a = this.deps.askState();
    return a !== null && a.foundId === this.foundId ? a : null;
  }

  private pending(): boolean { return (this.ask()?.nonce ?? null) !== null; }

  private tailLanded(): boolean { return this.ask()?.tailLanded ?? false; }

  private send(kind: FoundCursorKind, cursor: FoundCursor): boolean {
    return this.deps.ask(this.foundId, kind, cursor) !== null;
  }

  private notify(): void { this.deps.changed?.(); }

  /** Retry the tail until a first page arrives, including for initially empty
   *  transcripts or lost answers. Never overlap requests. */
  tick(): void {
    if (this.stopped || this.parked || this.pending() || (this.history.state.demand && this.history.state.demand.phase !== 'parked')) return;
    if (!this.tailLanded()) { if (this.send('tail', undefined)) this.notify(); return; }
    if (!this.own.live) return;
    this.send('after', { after: this.own.followEnd });
  }

  bind(tail: HTMLElement, paint?: NonNullable<FoundFollow['view']>['paint']): void {
    if (this.view?.tail !== tail) {
      if (this.view) {
        this.history.stop();
        this.deferred = null;
        this.view.observer.close();
      }
      this.view = { tail, observer: observeHistoryWindow(tail, (geometry, intent, reader) => {
        queueMicrotask(() => {
          if (this.view?.tail === tail && tail.isConnected) this.approach(geometry, intent, reader);
        });
      }) };
    }
    this.view.paint = paint;
    this.view.observer.maintain(() => this.notify());
    if (!paint) this.painted();
  }

  painted(): void { this.view?.observer.painted(); }

  get floor(): boolean { return this.history.state.floor; }

  deferPaint(paint: () => void): void { this.view?.observer.deferPaint(paint); }

  setDisplay(display: DisplayPrefs): void {
    const changed = display.thinkingAnimation !== this.display.thinkingAnimation;
    this.display = display;
    if (!changed || !this.own.window) return;
    const held = new Set(this.own.window.map((row) => row.record));
    this.own = { ...this.own, window: this.project(this.own.pages).filter((row) => held.has(row.record)) };
  }

  approach(geometry: HistoryGeometry, intent: HistoryDirection | null, reader: boolean): void {
    if (this.stopped || this.parked || !this.tailLanded()) return;
    if (this.pending() && !this.active) {
      const direction = historyEdge(geometry, intent, this.history.state.newest && intent !== 'newer');
      if (direction) this.deferred = { direction, reader };
      return;
    }
    this.history.approach(geometry, intent, reader);
  }

  private resumeHistory(): void {
    this.source.ready();
    const deferred = this.deferred;
    this.deferred = null;
    if (deferred && !this.stopped && !this.parked) {
      this.history.dispatch({ kind: 'approach', direction: deferred.direction, rearm: deferred.reader });
    }
  }

  private project(pages: readonly FoundTranscript[]): FoundRow[] {
    return projectFoundPages(pages, this.display).flat();
  }

  private async load(direction: HistoryDirection): Promise<void> {
    const active = new AbortController();
    this.active = active;
    const at = direction === 'older' ? this.olderAt : this.newerAt;
    let oldest = this.olderAt;
    let newest = this.newerAt;
    let omitted = 0;
    const noteRead = this.diagnostics.reading();
    const source = {
      read: async (ask: Parameters<FoundHistorySource['read']>[0], signal: AbortSignal) => {
        if (ask.direction === 'older' && ask.at === 0) {
          return { kind: 'edge', edge: 'floor', records: [] } as const;
        }
        noteRead?.('read-sent');
        const reply = await this.source.read(ask, signal);
        noteRead?.('read-answered');
        if (reply.kind === 'failed') return reply;
        for (const page of reply.records) {
          omitted += page.too_large ?? 0;
          oldest = Math.min(oldest, page.from);
          newest = Math.max(newest, page.end);
        }
        return reply;
      },
    };
    const previous = this.own.window ?? this.project(this.own.pages);
    const boundary = direction === 'older' ? previous.at(-1) : previous[0];
    const project = (pages: readonly FoundTranscript[]) => {
      const rows = this.project(pages);
      const index = rows.findIndex((row) => row.key === boundary?.key);
      if (index < 0) return rows;
      return direction === 'older' ? rows.slice(0, index + 1) : rows.slice(index);
    };
    const result = await readHistoryBatch({
      source, ask: { direction, at }, signal: active.signal,
      retained: this.own.pages, previous, project, keep: (page) => pageRows(page, this.display).length > 0,
    });
    if (this.active !== active) return;
    if (result.kind !== 'batch') {
      this.active = null;
      if (result.kind === 'failed') this.history.dispatch({ kind: 'failed' });
      return;
    }
    const view = this.view;
    const apply = () => {
      if (view && (!view.tail.isConnected || this.view !== view)) { this.history.stop(); return true; }
      const current = this.own.window ?? this.project(this.own.pages);
      const batch = historyBatch(current, project(result.records), direction);
      const rows = trimHistoryWindow(batch.rows, direction, new Set());
      if (view && !preservesVisibleHistory(view.tail, current, rows)) {
        this.history.dispatch({ kind: 'reject-window' });
        return true;
      }
      const dropped = rows.length < batch.rows.length;
      const live = (this.own.live || (result.edge === 'newest' && batch.surplus.length === 0))
        && !(direction === 'older' && dropped);
      const floor = (this.history.state.floor || result.edge === 'floor')
        && !(direction === 'newer' && dropped) && !(direction === 'older' && batch.surplus.length > 0);
      const pages = this.keepPages(result.records, [...rows, ...batch.surplus]);
      const nextOlder = direction === 'newer' && dropped ? this.outerEdge(pages, rows[0], 'older', oldest) : oldest;
      const nextNewer = direction === 'older' && dropped ? this.outerEdge(pages, rows.at(-1), 'newer', newest) : newest;
      const next = { ...this.own, pages, window: rows, live, followEnd: live ? nextNewer : this.own.followEnd,
        tooLarge: this.own.tooLarge + omitted };
      let painted: HistoryPaint | undefined;
      if (view?.paint && !view.paint({
        ...next, historyLine: floor ? 'Start of available history.' : null,
      }, floor, (paint) => { painted = paint; })) return false;

      this.active = null;
      this.history.committed(floor, live, result.edge);
      this.diagnostics.committed({ floor, newest: live });
      this.olderAt = nextOlder;
      this.newerAt = nextNewer;
      this.own = next;
      if (painted) this.diagnostics.painting(rows.length)?.(painted);
      this.notify();
      return true;
    };
    if (view) view.observer.applyWhenReady(active.signal, apply);
    else apply();
  }

  private keepPages(pages: readonly FoundTranscript[], rows: readonly FoundRow[]): FoundTranscript[] {
    const ids = new Set(rows.flatMap((row) => row.sources.map((source) => source.split(':')[1])));
    return pages.filter((page) => ids.has(pageKey(page)));
  }

  private outerEdge(pages: readonly FoundTranscript[], row: FoundRow | undefined, direction: HistoryDirection, fallback: number): number {
    const page = pages.find((candidate) => pageKey(candidate) === row?.record.split(':')[1]);
    return page ? (direction === 'older' ? page.from : page.end) : fallback;
  }

  page(a: FoundAnswer): void {
    if (this.stopped || a.foundId !== this.foundId) return;
    const { page } = a;
    const range = this.source.answer(a);
    if (page.refused !== undefined) {
      const word = foundRefusalWord(page.refused);
      if (range && word !== 'gone' && !PERMANENT_REFUSALS.has(word)) return;
      this.own = { ...this.own, refused: word, refusalKey: `${this.foundId}:${word}`, unanswered: false };
      if (word === 'gone') this.stop();
      else if (PERMANENT_REFUSALS.has(word)) this.park();
      else this.resumeHistory();
      return;
    }
    if (range) return;
    const s = { ...this.own, refused: undefined, refusalKey: undefined, unanswered: false };
    if (a.cursor === 'tail') {
      this.olderAt = page.from;
      this.newerAt = page.end;
      const projected = this.project([page]);
      const rows = trimHistoryWindow(projected, 'newer', new Set());
      this.history.committed(page.from === 0 && rows.length === projected.length, true);
      this.own = { ...s, pages: [page], window: rows, followEnd: page.end, live: true,
        tooLarge: page.too_large ?? 0 };
    } else if (a.cursor === 'after' && s.live) {
      const candidates = page.records.length > 0 ? [...s.pages, page] : s.pages;
      const projected = this.project(candidates);
      const rows = trimHistoryWindow(projected, 'newer', new Set());
      const pages = this.keepPages(candidates, rows);
      const dropped = rows.length < projected.length;
      const tail = this.view?.tail;
      if (dropped && tail && tail.scrollHeight - tail.scrollTop - tail.clientHeight >= EDGE_PX) {
        const kept = new Set(rows.map((row) => row.key));
        if ([...visibleHistoryKeys(tail)].some((key) => !kept.has(key))) {
          this.history.committed(this.history.state.floor, false);
          this.own = { ...s, live: false };
          this.resumeHistory();
          return;
        }
      }
      this.newerAt = page.end;
      if (dropped) {
        this.olderAt = this.outerEdge(pages, rows[0], 'older', this.olderAt);
        this.history.committed(false, true);
      }
      this.own = { ...s, pages, window: rows, followEnd: page.end, tooLarge: s.tooLarge + (page.too_large ?? 0) };
    }
    this.resumeHistory();
  }

  silence(): void {
    if (this.stopped || this.source.timeout()) return;
    this.own = { ...this.own, unanswered: true };
    this.resumeHistory();
  }

  /** The row-gone method retains displayed text after the row leaves the map and stops polling.
   *  No notification is needed because this runs during rendering. */
  rowGone(): void {
    this.leftMap = true;
    if (this.stopped) return;
    this.own = { ...this.own, refused: 'gone', refusalKey: `gone:${this.foundId}` };
    this.stop();
  }

  /** Resume from a fresh tail only after observed map absence followed by
   *  presence. A stale map row after a `gone` answer is not a return. Never
   *  resume an explicitly closed screen. Rendering already supplies notification. */
  rowBack(): void {
    if (!this.leftMap) return;
    this.leftMap = false;
    if (this.closed || !this.stopped || this.own.refused !== 'gone') return;
    this.stopped = false;
    this.parked = false;
    this.deps.dispatch({ kind: 'found-opened', foundId: this.foundId });
    this.own = { ...this.own, refused: undefined, refusalKey: undefined, pages: [], window: [] };
    this.send('tail', undefined);
    this.cancelTimer = this.every(FOUND_REFRESH_MS, () => this.tick());
  }

  close(): void { this.closed = true; this.view?.observer.close(); this.view = null; this.stop(); }

  private park(): void {
    if (this.parked) return;
    this.parked = true;
    this.cancelHistory();
    this.cancelTimer();
  }

  private stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    this.cancelHistory();
    this.cancelTimer();
  }
  private cancelHistory(): void {
    this.deferred = null;
    this.history.stop();
  }

}


/** These informational states are not dismissible. In particular, the ended
 *  process notice must remain visible with its retained conversation. */
const STATE_REFUSALS: ReadonlySet<FoundTranscriptRefusal> = new Set(['gone', 'busy', 'no_transcript_yet']);

/** Key pages by both byte bounds. Retain unchanged nodes but redraw a page
 *  when rereading its start produces more content, or when the summaries
 *  folded into its bubbles change (`foldSignature`). */
const pageKey = (page: FoundTranscript): string => `${page.from}-${page.end}`;

const isRecord = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);

/** The item parser shows server-marked `typed: true` records as prompts without claiming they
 *  came from the operator. The live reader collapses unmarked user records as
 *  harness context, appropriate for task notifications and command echoes but
 *  not typed prompts. Temporarily apply the operator marker for parsing, then
 *  remove operator styling in `drawPage`. Keep ordinary folding for other records. */
function foundItems(record: unknown, display: DisplayPrefs): { item: TraceItem; prompt: boolean; index: number }[] {
  const typed = isRecord(record) && record.type === 'user' && record.typed === true
    && record.tunel_origin === undefined;
  const read = typed ? { ...record, tunel_origin: 'operator' } : record;
  return drawnEntries(toTraceItems(read, 'claude-code'), display.thinkingAnimation)
    .map(({ item, index }) => ({ item, index, prompt: typed && item.kind === 'text' && item.role === 'user' }));
}

/** Parse the transcript's ISO 8601 timestamp. */
function recordTime(record: unknown): number | undefined {
  if (!isRecord(record) || typeof record.timestamp !== 'string') return undefined;
  const at = Date.parse(record.timestamp);
  return Number.isFinite(at) ? at : undefined;
}

/** One drawn row of a page, keyed by its place in the page so each row's
 *  disclosures keep their state when the page is redrawn: unstamped records
 *  would otherwise share one key and open together after a rebuild. */
interface FoundRow extends HistoryRow { item: TraceItem; prompt: boolean; at: number | undefined; page: number; r: number; i: number }

/** Fold over the loaded pages as one sequence, as the conversation does: a
 *  compaction's summary joins its boundary's bubble even when the two are on
 *  different pages, and a summary whose boundary is not loaded draws nothing. */
export function projectFoundPages(pages: readonly FoundTranscript[], display: DisplayPrefs): FoundRow[][] {
  const rows = pages.flatMap((page, p) => pageRows(page, display).map((row) => ({ ...row, page: p })));
  const out: FoundRow[][] = pages.map(() => []);
  for (const row of foldCompactionSummaries(rows, (row) => row.item, (row, item, summary) => ({ ...row, item, sources: [...row.sources, ...summary.sources] }))) {
    out[row.page]!.push(row);
  }
  return out;
}

/** A page's parsed rows before folding. Pages are immutable once received, so
 *  each is parsed once per thinking setting rather than on every render. */
const parsedRows = new WeakMap<FoundTranscript, { thinking: boolean; rows: Omit<FoundRow, 'page'>[] }>();

function pageRows(page: FoundTranscript, display: DisplayPrefs): Omit<FoundRow, 'page'>[] {
  const cached = parsedRows.get(page);
  if (cached !== undefined && cached.thinking === display.thinkingAnimation) return cached.rows;
  const rows = page.records.flatMap((record, r) => {
    const at = recordTime(record);
    return foundItems(record, display).map(({ item, prompt, index: i }) => {
      const recordKey = `found:${pageKey(page)}:${r}`;
      const key = `${recordKey}:${i}`;
      return { item, prompt, at, r, i, key, record: recordKey, sources: [key] };
    });
  });
  parsedRows.set(page, { thinking: display.thinkingAnimation, rows });
  return rows;
}

function drawFoundRow({ item, prompt, at, key }: FoundRow, ctx: TraceContext): HTMLElement {
  const row = traceRow(item, at ?? 0, { ...ctx, rowKey: key });
  const label = row.querySelector<HTMLElement>(':scope > .tlabel');
  if (prompt) {
    row.classList.replace('is-user', 'is-found-prompt');
    if (label) {
      if (at !== undefined) label.textContent = clockTime(at);
      else label.remove();
    }
  } else if (at === undefined && label) {
    const placeholder = ` · ${clockTime(0)}`;
    const text = label.textContent ?? '';
    if (text.endsWith(placeholder)) label.textContent = text.slice(0, -placeholder.length);
  }
  return row;
}

function statusLine(text: string, tone: 'pending' | 'halt', marker: string): HTMLElement {
  const line = el('div', { className: `statusbanner is-${tone}` });
  withToneIcon(line);
  line.setAttribute(marker, '');
  line.setAttribute('role', 'status');
  line.appendChild(el('div', { className: 's-main' }, text));
  return line;
}

function refreshStatus(shell: HTMLElement, s: FoundConversationState): void {
  const slot = shell.querySelector('[data-found-status]') as HTMLElement;
  slot.replaceChildren();
  if (s.inFlight === 'tail' && s.pages.length === 0 && s.refused === undefined) {
    slot.appendChild(statusLine('Loading…', 'pending', 'data-found-pending'));
  }
  if (s.refused !== undefined) {
    const word = s.refused;
    const text = FOUND_REFUSAL[word] ?? FOUND_REFUSAL.unreadable;
    if (STATE_REFUSALS.has(word)) {
      const line = statusLine(text, 'pending', 'data-found-refusal');
      line.setAttribute('data-found-refusal', word);
      slot.appendChild(line);
    } else {
      const line = statusLine(text, 'halt', 'data-found-refusal');
      line.setAttribute('data-found-refusal', word);
      const kept = dismissible(line, `found:${s.refusalKey ?? word}`);
      if (kept) slot.appendChild(kept);
    }
  } else if (s.unanswered && s.pages.length === 0) {
    // Explain an unanswered first request. Later timeouts retain readable text
    // while polling retries.
    const line = statusLine(FOUND_REFUSAL.unreadable, 'halt', 'data-found-unanswered');
    const kept = dismissible(line, `found-unanswered:${s.foundId}`);
    if (kept) slot.appendChild(kept);
  }
  if (s.tooLarge > 0) {
    slot.appendChild(statusLine(FOUND_TOO_LARGE(s.tooLarge), 'pending', 'data-found-too-large'));
  }
}

const drawnFound = new WeakMap<HTMLElement, {
  rows: Map<string, FoundRow>;
  display: DisplayPrefs;
  window: FoundConversationState['window'];
  line: string | null;
  hasEarlier: boolean;
}>();

function refreshPages(shell: HTMLElement, s: FoundConversationState, h: Handlers, follow?: FoundFollow, candidate?: {
  floor: boolean;
  observe(paint: HistoryPaint): void;
}): boolean {
  const tail = shell.querySelector('[data-found-tail]') as HTMLElement;
  const display = s.display ?? DEFAULT_DISPLAY_PREFS;
  const prior = drawnFound.get(tail);
  const line = s.historyLine ?? null;
  const hasEarlier = s.pages.length > 0 && !(candidate?.floor ?? follow?.floor);
  if (!historyReserveNeedsPaint(tail) && s.window && prior?.window === s.window && prior.line === line && prior.hasEarlier === hasEarlier
    && prior.display.formatMessages === display.formatMessages) return true;
  const atBottom = tail.scrollHeight - tail.scrollTop - tail.clientHeight < EDGE_PX;
  const ctx: TraceContext = {
    modelId: s.foundId,
    h: { ...h, onApproval: () => {}, onOpenSpawnedChild: undefined, onOpenSpawnedPane: undefined },
    stateWord: 'running', settled: new Map(), offeredRule: new Set(), chosen: new Map(), display,
  };
  const formatted = prior?.display.formatMessages === display.formatMessages ? prior.rows : new Map<string, FoundRow>();
  const rows = (s.window ?? projectFoundPages(s.pages, display).flat()).map((row) => {
    const previous = formatted?.get(row.key);
    if (previous?.item === row.item) return previous;
    return row;
  });
  const next = renderHistoryWindow(tail, rows, (row) => drawFoundRow(row, ctx),
    { hasEarlier: hasEarlier && rows.length > 0 }, formatted, undefined,
    () => paintHistoryStatus(tail, line), candidate?.observe ?? follow?.diagnostics.painting(rows.length));
  if (next === formatted) return false;
  drawnFound.set(tail, { rows: next, display, window: s.window, line, hasEarlier });
  if (!candidate && atBottom && s.live) pinHistoryNewest(tail);
  return true;
}

function refreshTitle(shell: HTMLElement, s: FoundConversationState): void {
  const nick = shell.querySelector('[data-found-nickname]') as HTMLElement;
  // Suppress the id fallback when no descriptive row name was supplied.
  const name = s.row?.name !== undefined && s.row.name !== s.row.id ? s.row.name : '';
  if (nick.textContent !== name) nick.textContent = name;
  nick.hidden = name === '';
}

/** The conversation renderer reuses the shell to preserve conversation scroll and node state. */
export function renderFoundConversation(root: HTMLElement, s: FoundConversationState, h: Handlers, follow?: FoundFollow): void {
  let shell = root.firstElementChild as HTMLElement | null;
  if (!shell || shell.getAttribute('data-found') !== s.foundId) {
    root.replaceChildren();
    shell = el('div', { className: 'session-column found-conversation' });
    shell.setAttribute('data-found', s.foundId);
    const top = el('div', { className: 'session-top' });
    top.setAttribute('data-session-top', '');
    const back = el('button', { className: 'back-btn' });
    back.replaceChildren(backLabel('Spawned'));
    back.setAttribute('data-back', '');
    back.addEventListener('click', () => h.onBack());
    top.appendChild(back);
    const title = el('h2');
    title.setAttribute('data-found-title', '');
    title.appendChild(el('span', { className: 'spawned-task-label' }, FOUND_LABEL));
    const nick = el('span', { className: 'spawned-nickname' });
    nick.setAttribute('data-found-nickname', '');
    title.appendChild(nick);
    top.appendChild(title);
    const linkSlot = el('span', { className: 'session-link-slot' });
    linkSlot.setAttribute('data-link-slot', '');
    top.appendChild(linkSlot);
    shell.appendChild(top);
    const readOnly = el('div', { className: 'native-read-only' }, FOUND_READ_ONLY);
    readOnly.setAttribute('data-found-read-only', '');
    shell.appendChild(readOnly);
    const status = el('div', { className: 'found-status' });
    status.setAttribute('data-found-status', '');
    shell.appendChild(status);
    const tail = el('div', { className: 'trace-tail trace' });
    tail.style.overflowY = 'auto';
    tail.setAttribute('data-tail', '');
    tail.setAttribute('data-found-tail', '');
    shell.appendChild(tail);
    root.appendChild(shell);
  }
  conversationLinkIndicator(shell.querySelector<HTMLElement>('[data-link-slot]')!, s.link);
  refreshTitle(shell, s);
  refreshStatus(shell, s);
  const pane = shell;
  follow?.bind(pane.querySelector<HTMLElement>('[data-found-tail]')!, (state, floor, observe) =>
    refreshPages(pane, { ...s, ...state }, h, follow, { floor, observe }));
  if (refreshPages(pane, s, h, follow)) follow?.painted();
  else if (follow) {
    follow.deferPaint(() => {
      if (refreshPages(pane, { ...s, ...follow.state }, h, follow)) follow.painted();
    });
  }
}
