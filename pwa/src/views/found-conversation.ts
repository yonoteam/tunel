// Show a shell-started Claude Code conversation read-only, with session-style
// messages and tool calls, updating while open as requested by the operator.
// Keep page following and shell rendering together because they share state.
import { backLabel, el, dismissible, clockTime } from './parts.js';
import { traceRow, type TraceContext } from './session-parts.js';
import { drawnItems } from './session-tail.js';
import { toTraceItems, type TraceItem } from '../trace.js';
import { FOUND_LABEL, FOUND_READ_ONLY, FOUND_REFUSAL, FOUND_TOO_LARGE } from '../model/found-words.js';
import {
  FOUND_TRANSCRIPT_REFUSALS, type FoundTranscript, type FoundTranscriptRefusal,
} from '../model/types.js';
import { DEFAULT_DISPLAY_PREFS, type DisplayPrefs } from '../store.js';
import type { Handlers, ModelRow } from './types.js';
import type { FoundCursor, FoundCursorKind } from '../conn.js';
import type { FoundAnswer, FoundAskState } from '../model/found-follow.js';

/** Poll often enough to show replies promptly, using one brief worker read per
 *  tick. Five seconds keeps replies visible soon after they are written.
 *  The heartbeat belongs to the link and usage limits refresh once a minute,
 *  so neither interval serves transcript polling. Units: ms. */
export const FOUND_REFRESH_MS = 5000;

/** Each page fits one frame. Bound retained pages to limit memory and DOM size,
 *  evicting from the opposite end and refetching when the reader returns. */
export const FOUND_MAX_PAGES = 8;

export interface FoundConversationState {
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
  /** Pause live polling when history pagination evicts the newest end. */
  live: boolean;
  /** The too-large count records transcript lines skipped for exceeding one frame. */
  tooLarge: number;
  /** Omission uses default display preferences. */
  display?: DisplayPrefs;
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
  | { kind: 'ui-found-earlier'; foundId: string }
  | { kind: 'ui-found-latest'; foundId: string }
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
    this.send('tail', undefined);
    this.cancelTimer = this.every(FOUND_REFRESH_MS, () => this.tick());
  }

  /** The state getter omits an outstanding request once following stops. */
  get state(): FoundConversationState {
    const inFlight = this.stopped ? undefined : this.ask()?.inFlight;
    return inFlight === undefined ? { ...this.own } : { ...this.own, inFlight };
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
    if (this.stopped || this.parked || this.pending()) return;
    if (!this.tailLanded()) { if (this.send('tail', undefined)) this.notify(); return; }
    if (!this.own.live) return;
    this.send('after', { after: this.own.followEnd });
  }

  /** The model queues history intent behind an outstanding request and releases
   *  it through `found-history-wanted` after the answer arrives. */
  earlier(): void {
    if (this.stopped || !this.tailLanded()) return;
    const first = this.own.pages[0];
    if (!first || first.from === 0) return;
    this.deps.dispatch({ kind: 'ui-found-earlier', foundId: this.foundId });
  }

  historyNow(): void {
    if (this.stopped || !this.tailLanded() || this.pending()) return;
    const first = this.own.pages[0];
    if (!first || first.from === 0) return;
    if (this.send('before', { before: first.from })) this.notify();
  }

  /** Returning to an evicted newest end resets pages and invalidates pending
   *  answers through `ui-found-latest` before requesting a fresh tail. */
  latest(): void {
    if (this.stopped || this.own.live || !this.tailLanded()) return;
    this.deps.dispatch({ kind: 'ui-found-latest', foundId: this.foundId });
    this.own = { ...this.own, pages: [] };
    this.send('tail', undefined);
    this.notify();
  }

  /** The page method applies an accepted answer without notification: the shell redraws afterward. */
  page(a: FoundAnswer): void {
    if (this.stopped || a.foundId !== this.foundId) return;
    let s: FollowState = { ...this.own, unanswered: false };
    const page = a.page;
    if (page.refused !== undefined) {
      const word = foundRefusalWord(page.refused);
      this.own = { ...s, refused: word, refusalKey: `${this.foundId}:${word}` };
      if (word === 'gone') this.stop();
      else if (PERMANENT_REFUSALS.has(word)) this.park();
      return;
    }
    s = { ...s, refused: undefined, refusalKey: undefined };
    const tooLarge = page.too_large ?? 0;
    if (a.cursor === 'tail') {
      // Keep empty tails for their history and live-follow cursors.
      s = { ...s, pages: [page], followEnd: page.end, tooLarge, live: true };
    } else if (a.cursor === 'after') {
      // Advance and count skipped oversized lines even without records, so the
      // next tick does not reread them. Empty append pages need not be retained.
      let pages = page.records.length > 0 ? [...s.pages, page] : s.pages;
      if (pages.length > FOUND_MAX_PAGES) pages = pages.slice(pages.length - FOUND_MAX_PAGES);
      s = { ...s, pages, followEnd: page.end, tooLarge: s.tooLarge + tooLarge };
    } else {
      const first = s.pages[0];
      // Keep empty history pages if their cursor advances toward earlier text.
      const moves = first === undefined || page.from < first.from;
      let pages = moves ? [page, ...s.pages] : s.pages;
      let live = s.live;
      if (pages.length > FOUND_MAX_PAGES) {
        pages = pages.slice(0, FOUND_MAX_PAGES);
        // Pause appends after newest-page eviction until a return to the bottom.
        live = false;
      }
      s = { ...s, pages, live, tooLarge: s.tooLarge + tooLarge };
    }
    this.own = s;
  }

  /** The silence method records a request timeout without notification. The shell redraws afterward. */
  silence(): void {
    if (this.stopped) return;
    this.own = { ...this.own, unanswered: true };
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
    this.own = { ...this.own, refused: undefined, refusalKey: undefined, pages: [] };
    this.send('tail', undefined);
    this.cancelTimer = this.every(FOUND_REFRESH_MS, () => this.tick());
  }

  close(): void { this.closed = true; this.stop(); }

  private park(): void {
    if (this.parked) return;
    this.parked = true;
    this.cancelTimer();
  }

  private stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    this.cancelTimer();
  }
}


/** These informational states are not dismissible. In particular, the ended
 *  process notice must remain visible with its retained conversation. */
const STATE_REFUSALS: ReadonlySet<FoundTranscriptRefusal> = new Set(['gone', 'busy', 'no_transcript_yet']);

/** The edge tolerance in pixels matches the session tail's. */
const EDGE_PX = 8;

/** Key pages by both byte bounds. Retain unchanged nodes but redraw a page
 *  when rereading its start produces more content. */
const PAGE_ATTR = 'data-found-page';

const pageKey = (page: FoundTranscript): string => `${page.from}-${page.end}`;

const isRecord = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);

/** The item parser shows server-marked `typed: true` records as prompts without claiming they
 *  came from the operator. The live reader collapses unmarked user records as
 *  harness context, appropriate for task notifications and command echoes but
 *  not typed prompts. Temporarily apply the operator marker for parsing, then
 *  remove operator styling in `drawPage`. Keep ordinary folding for other records. */
function foundItems(record: unknown, display: DisplayPrefs): { item: TraceItem; prompt: boolean }[] {
  const typed = isRecord(record) && record.type === 'user' && record.typed === true
    && record.tunel_origin === undefined;
  const read = typed ? { ...record, tunel_origin: 'operator' } : record;
  return drawnItems(toTraceItems(read, 'claude-code'), display.thinkingAnimation)
    .map((item) => ({ item, prompt: typed && item.kind === 'text' && item.role === 'user' }));
}

/** Parse the transcript's ISO 8601 timestamp. Missing or invalid stamps stay unknown. */
function recordTime(record: unknown): number | undefined {
  if (!isRecord(record) || typeof record.timestamp !== 'string') return undefined;
  const at = Date.parse(record.timestamp);
  return Number.isFinite(at) ? at : undefined;
}

function drawPage(page: FoundTranscript, ctx: TraceContext, display: DisplayPrefs): HTMLElement {
  const box = el('div', { className: 'found-page' });
  box.setAttribute(PAGE_ATTR, pageKey(page));
  for (const record of page.records) {
    const at = recordTime(record);
    for (const { item, prompt } of foundItems(record, display)) {
      const row = traceRow(item, at ?? 0, ctx);
      const label = row.querySelector<HTMLElement>(':scope > .tlabel');
      if (prompt) {
        // Distinguish found prompts from the operator's messages.
        row.classList.replace('is-user', 'is-found-prompt');
        if (label) {
          if (at !== undefined) label.textContent = clockTime(at);
          else label.remove();
        }
      } else if (at === undefined && label) {
        // Remove only the placeholder timestamp suffix for unstamped records.
        const placeholder = ` · ${clockTime(0)}`;
        const text = label.textContent ?? '';
        if (text.endsWith(placeholder)) label.textContent = text.slice(0, -placeholder.length);
      }
      box.appendChild(row);
    }
  }
  return box;
}

function statusLine(text: string, tone: 'pending' | 'halt', marker: string): HTMLElement {
  const line = el('div', { className: `statusbanner is-${tone}` });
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

function refreshPages(shell: HTMLElement, s: FoundConversationState, h: Handlers): void {
  const tail = shell.querySelector('[data-found-tail]') as HTMLElement;
  const display = s.display ?? DEFAULT_DISPLAY_PREFS;
  const atBottom = tail.scrollHeight - tail.scrollTop - tail.clientHeight < EDGE_PX;
  const heightBefore = tail.scrollHeight;
  const firstBefore = tail.firstElementChild?.getAttribute(PAGE_ATTR);
  const ctx: TraceContext = {
    modelId: s.foundId,
    // Disable approval and spawned-navigation actions in this read-only view.
    h: { ...h, onApproval: () => {}, onOpenSpawnedChild: undefined, onOpenSpawnedPane: undefined },
    stateWord: 'running', settled: new Map(), offeredRule: new Set(), chosen: new Map(), display,
  };
  const existing = new Map<string, HTMLElement>();
  for (const node of Array.from(tail.children) as HTMLElement[]) {
    const key = node.getAttribute(PAGE_ATTR);
    if (key !== null) existing.set(key, node);
  }
  const wanted = s.pages.map(pageKey);
  for (const [key, node] of existing) if (!wanted.includes(key)) node.remove();
  let previous: HTMLElement | null = null;
  for (const page of s.pages) {
    const key = pageKey(page);
    let node = existing.get(key) ?? null;
    if (!node) node = drawPage(page, ctx, display);
    if (previous === null) {
      if (tail.firstElementChild !== node) tail.insertBefore(node, tail.firstElementChild);
    } else if (previous.nextElementSibling !== node) {
      previous.after(node);
    }
    previous = node;
  }
  const firstAfter = tail.firstElementChild?.getAttribute(PAGE_ATTR);
  if (atBottom && s.live) tail.scrollTop = tail.scrollHeight;
  else if (firstBefore !== undefined && firstBefore !== null && firstAfter !== firstBefore) {
    // Compensate for prepended history to preserve the reading position.
    tail.scrollTop += tail.scrollHeight - heightBefore;
  }
}

function refreshTitle(shell: HTMLElement, s: FoundConversationState): void {
  const nick = shell.querySelector('[data-found-nickname]') as HTMLElement;
  // Suppress the id fallback when no descriptive row name was supplied.
  const name = s.row?.name !== undefined && s.row.name !== s.row.id ? s.row.name : '';
  if (nick.textContent !== name) nick.textContent = name;
  nick.hidden = name === '';
}

/** The conversation renderer reuses the shell to preserve conversation scroll and node state. */
export function renderFoundConversation(root: HTMLElement, s: FoundConversationState, h: Handlers): void {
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
    const foundId = s.foundId;
    tail.addEventListener('scroll', () => {
      if (tail.scrollTop <= EDGE_PX) h.onFoundEarlier?.(foundId);
      else if (tail.scrollHeight - tail.scrollTop - tail.clientHeight < EDGE_PX) h.onFoundLatest?.(foundId);
    });
    shell.appendChild(tail);
    root.appendChild(shell);
  }
  refreshTitle(shell, s);
  refreshStatus(shell, s);
  refreshPages(shell, s, h);
}
