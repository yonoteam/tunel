// The conversation of a Claude Code process a resident started with a shell
// command, drawn like a session and read-only. Operator, 2026-10-27: opening a
// found row shows "A conversation, drawn like a session (messages, tool calls),
// read-only", and it updates while open.
//
// Two halves in one module, because they share one state and nothing else
// reads it: `FoundFollow`, which decides what to ask for and folds each answer
// in, and `renderFoundConversation`, which patches a kept shell from it.
import { el, dismissible, clockTime } from './parts.js';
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

/** How often an open found conversation asks for what was written since its
 *  last page. No existing polling constant in the app fits: the heartbeat is
 *  the link's own and the limits tick is a minute. Five seconds keeps a reply
 *  visible soon after it is written while one small read per tick costs the
 *  control plane one worker slot for a moment. */
export const FOUND_REFRESH_MS = 5000;

/** How many pages the screen keeps. A page is cut to fit one frame, so this
 *  bounds what one open conversation holds in memory and in the DOM. Past it
 *  the page farthest from the one just fetched is dropped, and scrolling
 *  fetches it again. */
export const FOUND_MAX_PAGES = 8;

export interface FoundConversationState {
  foundId: string;
  ownerId: string;
  row?: ModelRow;
  /** Retained pages, oldest first, each contiguous with the next. */
  pages: FoundTranscript[];
  /** The last refusal, already narrowed to a word with a sentence. */
  refused?: FoundTranscriptRefusal;
  /** What a dismissal of that refusal is keyed by: the row and the word,
   *  so a refusal that arrives again under the next ask stays dismissed. */
  refusalKey?: string;
  inFlight?: FoundCursorKind;
  /** The last ask went unanswered. */
  unanswered: boolean;
  /** Where the next live ask starts: the `end` of the newest answer, kept
   *  apart from the pages so an append that kept no page still moves it. */
  followEnd: number;
  /** Whether the newest end is on screen. False once history pushed it out,
   *  and the timer asks for nothing while it is. */
  live: boolean;
  /** Lines stepped over because one alone would not fit a frame. */
  tooLarge: number;
  /** How this phone draws a conversation. Absent reads as the defaults. */
  display?: DisplayPrefs;
}

export type { FoundAnswer } from '../model/found-follow.js';

/** Refusals that describe the process rather than a moment: a session with
 *  no id, or one saved where tunel cannot read it, stays so for as long as the
 *  process runs, so the screen stops asking. Every other refusal, and a
 *  silence, may clear, and the screen keeps asking. */
const PERMANENT_REFUSALS: ReadonlySet<FoundTranscriptRefusal> = new Set(['no_session_id', 'not_saved']);

/** The narrowing the refusal table needs: a word this build has no sentence
 *  for draws the `unreadable` one. */
export function foundRefusalWord(word: string): FoundTranscriptRefusal {
  return (FOUND_TRANSCRIPT_REFUSALS as readonly string[]).includes(word)
    ? word as FoundTranscriptRefusal : 'unreadable';
}

/** The model events the screen sends of its own. */
export type FoundFollowEvent =
  | { kind: 'ui-found-earlier'; foundId: string }
  | { kind: 'ui-found-latest'; foundId: string }
  | { kind: 'found-opened'; foundId: string };

export interface FoundFollowDeps {
  /** Sends one ask under `kind` and returns its nonce, or `null` when nothing
   *  went out. The shell records it in the model (`found-asked`). */
  ask(foundId: string, kind: FoundCursorKind, cursor: FoundCursor): string | null;
  /** The model's ask state (`AppState.foundAsk`). */
  askState(): FoundAskState | null;
  /** Hands the model one of the screen's own events. */
  dispatch(e: FoundFollowEvent): void;
  /** Called after every change a tick or a reader's ask made. */
  changed?(): void;
  /** The refresh timer. Defaults to `setInterval`; returns its cancel. */
  every?(ms: number, fn: () => void): () => void;
}

/** What the follow keeps itself: everything but the ask, whose kind is the
 *  model's (`FoundAskState.inFlight`). */
type FollowState = Omit<FoundConversationState, 'inFlight'>;

/** One open found conversation's live follow.
 *
 *  Which ask is out, and which answer may land, is the model's
 *  (`model/found-follow.ts`): one ask at a time, and an answer is accepted only
 *  under the nonce of that ask, so an answer to an ask since forgotten (a
 *  reset, a close, a reopen) is dropped rather than applied beside the fresh
 *  state. The follow holds the pages, the timer and the row's presence, and
 *  changes its pages only when the shell hands it an accepted answer. */
export class FoundFollow {
  readonly foundId: string;
  readonly ownerId: string;
  private own: FollowState;
  private stopped = false;
  /** The timer is cancelled because the answer cannot change, but the
   *  screen still notices the row leaving. */
  private parked = false;
  private closed = false;
  /** A render saw the row absent from the activity map. Only then can the
   *  row come *back*: a `gone` answer arrives while the row is still listed,
   *  because the server checks the process live and the map drops the row
   *  only at its next scan. */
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

  /** What the screen draws: the follow's own state and the kind of the ask
   *  out. A stopped screen has none it waits for. */
  get state(): FoundConversationState {
    const inFlight = this.stopped ? undefined : this.ask()?.inFlight;
    return inFlight === undefined ? { ...this.own } : { ...this.own, inFlight };
  }

  /** Whether the timer has stopped for good: closed, gone, or the row left. */
  get ended(): boolean { return this.stopped; }

  /** The model's ask state, when it is this screen's. */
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

  /** One refresh tick. Skipped while any ask is pending. Until a first page
   *  has landed it asks for the end again, so a conversation that had
   *  nothing written yet, or whose first answer was lost, still appears. */
  tick(): void {
    if (this.stopped || this.parked || this.pending()) return;
    if (!this.tailLanded()) { if (this.send('tail', undefined)) this.notify(); return; }
    if (!this.own.live) return;
    this.send('after', { after: this.own.followEnd });
  }

  /** The reader reached the top: ask for the page before the first one. A
   *  history ask made while another is pending waits for that answer; the
   *  model keeps that wish and asks for it with `found-history-wanted`. */
  earlier(): void {
    if (this.stopped || !this.tailLanded()) return;
    const first = this.own.pages[0];
    if (!first || first.from === 0) return;
    this.deps.dispatch({ kind: 'ui-found-earlier', foundId: this.foundId });
  }

  /** The model says a history ask is to be sent now. */
  historyNow(): void {
    if (this.stopped || !this.tailLanded() || this.pending()) return;
    const first = this.own.pages[0];
    if (!first || first.from === 0) return;
    if (this.send('before', { before: first.from })) this.notify();
  }

  /** The reader reached the bottom. While the newest end has been evicted
   *  this resets: every retained page goes, the end is asked for again, and
   *  the model forgets any ask pending so its answer cannot land beside it. */
  latest(): void {
    if (this.stopped || this.own.live || !this.tailLanded()) return;
    this.deps.dispatch({ kind: 'ui-found-latest', foundId: this.foundId });
    this.own = { ...this.own, pages: [] };
    this.send('tail', undefined);
    this.notify();
  }

  /** An answer the model accepted as this screen's ask's. Does not notify:
   *  the shell redraws after every accepted answer. */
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
      // The tail is kept even when empty: its `from` is where history
      // starts, and its `end` where the live follow does.
      s = { ...s, pages: [page], followEnd: page.end, tooLarge, live: true };
    } else if (a.cursor === 'after') {
      // The cursor moves and the count grows even with no records, so an
      // append that was only oversized lines is warned once and not read
      // again on every tick; a page with nothing in it is not kept.
      let pages = page.records.length > 0 ? [...s.pages, page] : s.pages;
      if (pages.length > FOUND_MAX_PAGES) pages = pages.slice(pages.length - FOUND_MAX_PAGES);
      s = { ...s, pages, followEnd: page.end, tooLarge: s.tooLarge + tooLarge };
    } else {
      const first = s.pages[0];
      // Kept when it moves the start back, even with no records, so the
      // next scroll to the top asks for what lies before it.
      const moves = first === undefined || page.from < first.from;
      let pages = moves ? [page, ...s.pages] : s.pages;
      let live = s.live;
      if (pages.length > FOUND_MAX_PAGES) {
        pages = pages.slice(0, FOUND_MAX_PAGES);
        // The newest end has left the screen: nothing more is appended
        // until the reader returns to the bottom and the screen resets.
        live = false;
      }
      s = { ...s, pages, live, tooLarge: s.tooLarge + tooLarge };
    }
    this.own = s;
  }

  /** The model accepted a silence for this screen's ask. Does not notify,
   *  for `page`'s reason. */
  silence(): void {
    if (this.stopped) return;
    this.own = { ...this.own, unanswered: true };
  }

  /** The row has left the activity map: the process exited. What is drawn
   *  stays, the screen says so, and nothing more is asked. Does not notify:
   *  it is called from the render that noticed. */
  rowGone(): void {
    this.leftMap = true;
    if (this.stopped) return;
    this.own = { ...this.own, refused: 'gone', refusalKey: `gone:${this.foundId}` };
    this.stop();
  }

  /** The row is in the activity map again while the screen is open, after a
   *  render saw it leave: the process is still there. The gone line goes,
   *  and the screen resets to the end and follows again, its ask state
   *  started over. A row that never left — still listed after a `gone`
   *  answer, until the next scan drops it — has not come back, and the
   *  screen keeps what it drew. Nothing once closed resumes. Does not
   *  notify, for `rowGone`'s reason. */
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

// ---------- the screen ----------

/** Refusals that describe a state rather than a failure: grey, and not
 *  dismissed, because nothing went wrong and "No longer running." has to stay
 *  on screen for as long as the conversation does. */
const STATE_REFUSALS: ReadonlySet<FoundTranscriptRefusal> = new Set(['gone', 'busy', 'no_transcript_yet']);

/** The reader is within this many pixels of an edge. `refreshTail`'s own
 *  tolerance. */
const EDGE_PX = 8;

/** The one page container per retained page, keyed by the byte range it
 *  covers, so a page that is still retained keeps its nodes across a patch
 *  and a page re-read over the same start with more in it is drawn afresh. */
const PAGE_ATTR = 'data-found-page';

const pageKey = (page: FoundTranscript): string => `${page.from}-${page.end}`;

const isRecord = (v: unknown): v is Record<string, unknown> =>
  v !== null && typeof v === 'object' && !Array.isArray(v);

/** A record's items as the session conversation draws them, each saying
 *  whether it is a prompt typed into the found session.
 *
 *  Prompts typed into a found session are drawn as prompts, without the
 *  operator's own styling: they are not the operator's messages. The live
 *  reader draws a `user` text record without the operator's marker as
 *  collapsed harness context, which is right for everything the harness fed
 *  itself (a finished task's notification, a slash command's echo) and wrong
 *  for a prompt. So only a record the server marks `typed: true` is read as a
 *  prompt here, with the operator's styling taken off it when it is drawn
 *  (`drawPage`); every other record folds exactly as the live view folds it. */
function foundItems(record: unknown, display: DisplayPrefs): { item: TraceItem; prompt: boolean }[] {
  const typed = isRecord(record) && record.type === 'user' && record.typed === true
    && record.tunel_origin === undefined;
  const read = typed ? { ...record, tunel_origin: 'operator' } : record;
  return drawnItems(toTraceItems(read, 'claude-code'), display.thinkingAnimation)
    .map((item) => ({ item, prompt: typed && item.kind === 'text' && item.role === 'user' }));
}

/** When a record was written, from the transcript's own ISO 8601 stamp. */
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
        // A prompt, but not the operator's: no "You", and not their bubble.
        row.classList.replace('is-user', 'is-found-prompt');
        if (label) {
          if (at !== undefined) label.textContent = clockTime(at);
          else label.remove();
        }
      } else if (at === undefined && label) {
        // A record with no stamp has no time to show; the one the renderer
        // drew from a placeholder is taken off, and only that suffix.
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
    // The app's own word for a screen waiting on its first answer.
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
    // Silence on the first ask leaves nothing else to read; on a later tick
    // the next one tries again and the screen keeps what it has.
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
    // Read-only: no row drawn here may reach a control.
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
    // History landed above the reader: keep what they were reading still.
    tail.scrollTop += tail.scrollHeight - heightBefore;
  }
}

function refreshTitle(shell: HTMLElement, s: FoundConversationState): void {
  const nick = shell.querySelector('[data-found-nickname]') as HTMLElement;
  // The row's name is the folder the process works in; absent on the wire it
  // reads as the id, which says nothing here.
  const name = s.row?.name !== undefined && s.row.name !== s.row.id ? s.row.name : '';
  if (nick.textContent !== name) nick.textContent = name;
  nick.hidden = name === '';
}

/** Draws the found conversation into `root`, building the shell once and
 *  patching it thereafter. */
export function renderFoundConversation(root: HTMLElement, s: FoundConversationState, h: Handlers): void {
  let shell = root.firstElementChild as HTMLElement | null;
  if (!shell || shell.getAttribute('data-found') !== s.foundId) {
    root.replaceChildren();
    shell = el('div', { className: 'session-column found-conversation' });
    shell.setAttribute('data-found', s.foundId);
    const top = el('div', { className: 'session-top' });
    top.setAttribute('data-session-top', '');
    const back = el('button', { className: 'back-btn' }, '‹ Spawned');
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
