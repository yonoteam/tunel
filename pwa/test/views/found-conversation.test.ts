// @vitest-environment jsdom
// Operator, on what opening one shows:
// "A conversation, drawn like a session (messages, tool calls), read-only";
// and that it "updates while open".
// Show a resident-started Claude process from its owner's Spawned pane
// as a read-only conversation that updates while open.
import { positionHistoryRows } from '../helpers/history-geometry.js';
import { test, expect, vi, beforeEach } from 'vitest';
import {
  FoundFollow, FOUND_REFRESH_MS, renderFoundConversation,
  type FoundConversationState, type FoundFollowDeps,
} from '../../src/views/found-conversation.js';
import { type SessionState } from '../../src/views/session.js';
import { renderSessionFixture as renderSession } from '../helpers/session-fixture.js';
import {
  FOUND_READ_ONLY, FOUND_REFUSAL, FOUND_TOO_LARGE,
} from '../../src/model/found-words.js';
import { FOUND_TRANSCRIPT_REFUSALS, type AppState, type FoundTranscript } from '../../src/model/types.js';
import { apply, initialState, type AppEvent } from '../../src/model/app-model.js';
import type { FoundCursor } from '../../src/connection/conn.js';
import type { Handlers } from '../../src/views/types.js';
import type { Frame } from '../../src/wire.js';

const ID = 'found/owner-1/4242-987654321';

const h = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(), onOpenBrowser: vi.fn(),
  onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(), onOpenContext: vi.fn(), onCloseCompact: vi.fn(), onCompact: vi.fn(),
  onOpenModelPicker: vi.fn(), onSetHarnessModel: vi.fn(), onOpenFiles: vi.fn(),
} as unknown as Handlers;
beforeEach(() => { for (const f of Object.values(h)) (f as ReturnType<typeof vi.fn>).mockClear(); });

const say = (t: string) => ({ type: 'assistant', message: { content: [{ type: 'text', text: t }] } });
const bash = (command: string) => ({
  type: 'assistant', message: { content: [{ type: 'tool_use', name: 'Bash', input: { command } }] },
});
const page = (from: number, end: number, records: unknown[], over: Partial<FoundTranscript> = {}): FoundTranscript => ({
  model_id: ID, records, from, end, size: end, ...over,
});
const state = (over: Partial<FoundConversationState> = {}): FoundConversationState => ({
  foundId: ID, ownerId: 'owner-1', pages: [], unanswered: false, followEnd: 0, live: true, tooLarge: 0, ...over,
});

// Match `app.ts`: fold `AppState.foundAsk` through `apply` and route
// found-screen effects to the follow. The ask returns its nonce or
// `null` when no link exists.
function shell(ask: (cursor: FoundCursor) => string | null, every: FoundFollowDeps['every'], changed?: () => void) {
  let app: AppState = initialState;
  let f: FoundFollow | null = null;
  const dispatch = (e: AppEvent): void => {
    const next = apply(app, e);
    app = next.state;
    for (const effect of next.effects) {
      if (effect.kind === 'found-page') f?.page(effect.answer);
      else if (effect.kind === 'found-silence') f?.silence();
    }
  };
  return {
    dispatch,
    open(id: string, ownerId: string): FoundFollow {
      dispatch({ kind: 'found-opened', foundId: id });
      f = new FoundFollow(id, ownerId, {
        ask: (foundId, kind, cursor) => {
          const nonce = ask(cursor);
          dispatch({ kind: 'found-asked', foundId, cursorKind: kind, nonce });
          return nonce;
        },
        askState: () => app.foundAsk,
        dispatch,
        ...(changed ? { changed } : {}),
        ...(every ? { every } : {}),
      });
      return f;
    },
  };
}

// Record asks in order and inject the refresh clock. Each tick advances
// one `FOUND_REFRESH_MS` interval. Answers retain the selected ask's
// cursor kind, and `unanswered` simulates that ask's deadline.
function follow(opts: { link?: boolean; id?: string } = {}) {
  const asks: { nonce: string; cursor: FoundCursor }[] = [];
  let timer: (() => void) | null = null;
  let cancelled = false;
  let changes = 0;
  const sh = shell(
    (cursor) => {
      if (opts.link === false) return null;
      const nonce = `n${asks.length + 1}`;
      asks.push({ nonce, cursor });
      return nonce;
    },
    (ms, fn) => { expect(ms).toBe(FOUND_REFRESH_MS); timer = fn; return () => { cancelled = true; }; },
    () => { changes += 1; },
  );
  const f = sh.open(opts.id ?? ID, 'owner-1');
  const kindOf = (c: FoundCursor) => (c === undefined ? 'tail' : 'before' in c ? 'before' : 'after');
  return {
    f, asks,
    tick: () => { if (!cancelled) timer?.(); },
    get cancelled() { return cancelled; },
    get changes() { return changes; },
    answer(p: FoundTranscript, nonce = asks[asks.length - 1]!.nonce) {
      const ask = asks.find((a) => a.nonce === nonce)!;
      sh.dispatch({ kind: 'found-transcript', foundId: f.foundId, nonce, cursor: kindOf(ask.cursor), page: p });
    },
    unanswered(nonce: string) {
      sh.dispatch({ kind: 'found-transcript-unanswered', foundId: f.foundId, nonce });
    },
  };
}

const drawn = (root: HTMLElement): string[] =>
  Array.from(root.querySelectorAll('[data-found-tail] [data-line]')).map((n) => n.textContent ?? '');

test('a found transcript page draws the same message and tool-call rows a session draws', () => {
  const records = [say('Reading the config first.'), bash('cat config.toml')];
  const found = document.createElement('div');
  renderFoundConversation(found, state({ pages: [page(0, 100, records)] }), h);
  const session = document.createElement('div');
  const frames: Frame[] = records.map((body, i) => ({
    v: 1, channel: 'trace/m1', seq: i + 1, ts: i + 1, type: 'trace', content_type: 'application/json', body,
  }));
  const s: SessionState = {
    mode: 'running', stateWord: 'running', frames, stop: null, resume: null, chat: null,
  };
  renderSession(session, 'm1', s, h);
  const shape = (root: HTMLElement, tail: string) => Array.from(root.querySelectorAll(`${tail} [data-line]`))
    .map((n) => `${n.getAttribute('data-role') ?? ''}|${n.getAttribute('data-tool') ?? ''}`);
  expect(shape(found, '[data-found-tail]')).toEqual(['assistant|', '|Bash']);
  expect(shape(found, '[data-found-tail]')).toEqual(shape(session, '.trace-tail'));
  expect(found.querySelector('[data-found-tail] .tbubble')?.textContent).toBe('Reading the config first.');
});

// Found conversations are read-only.
// Read-only conversations must expose no mutation controls.
test('the found screen carries no composer, stop slider, gauge, model chevron or approval card', () => {
  const root = document.createElement('div');
  const approval = {
    type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash',
    display_name: 'Bash', description: 'Run a command', input: { command: 'rm -r x' },
  };
  renderFoundConversation(root, state({ pages: [page(0, 100, [say('hi'), approval])] }), h);
  for (const selector of [
    '[data-chat]', '.composer', '[data-send]', '[data-stop]', '.stop-slot', '[data-context-gauge]',
    '[data-context-slot]', '[data-model-picker]', '[data-approve]', '[data-decline]', '[data-pick-up]',
  ]) {
    expect(root.querySelector(selector), selector).toBeNull();
  }
});

test('the found screen says it is read-only in its own words', () => {
  const root = document.createElement('div');
  renderFoundConversation(root, state(), h);
  expect(root.querySelector('[data-found-read-only]')?.textContent).toBe(FOUND_READ_ONLY);
  expect(root.textContent).not.toContain('No measured direct-input route');
  // Found rows supply no verified execution scope, so omit scope claims.
  expect(root.textContent).not.toContain('files root');
  expect(root.querySelector('[data-native-scope-copy]')).toBeNull();
});

test.each(FOUND_TRANSCRIPT_REFUSALS)('a %s answer shows its sentence', (word) => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 0, [], { refused: word }));
  renderFoundConversation(root, t.f.state, h);
  expect(root.querySelector('[data-found-refusal]')?.querySelector('.s-main')?.textContent).toBe(FOUND_REFUSAL[word]);
});

// Use the unreadable fallback for refusal words added by a newer server.
test('an unknown refusal word draws the unreadable sentence', () => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 0, [], { refused: 'quota_exhausted' }));
  renderFoundConversation(root, t.f.state, h);
  expect(t.f.state.refused).toBe('unreadable');
  expect(root.querySelector('[data-found-refusal] .s-main')?.textContent).toBe(FOUND_REFUSAL.unreadable);
});

// Key dismissal by row and refusal word for the page lifetime.
// A nonce key would redisplay a dismissed persistent failure on
// every refresh request. A different refusal must still appear.
test('a dismissed failure stays dismissed while the screen keeps asking, and another word shows', () => {
  const root = document.createElement('div');
  const t = follow({ id: 'found/owner-1/4242-dismiss' });
  t.answer(page(0, 0, [], { refused: 'unreadable' }));
  renderFoundConversation(root, t.f.state, h);
  (root.querySelector('[data-found-refusal] [data-dismiss]') as HTMLButtonElement).click();
  t.tick();
  t.answer(page(0, 0, [], { refused: 'unreadable' }));
  renderFoundConversation(root, t.f.state, h);
  expect(t.asks).toHaveLength(2);
  expect(root.querySelector('[data-found-refusal]')).toBeNull();
  t.tick();
  t.answer(page(0, 0, [], { refused: 'not_saved' }));
  renderFoundConversation(root, t.f.state, h);
  expect(root.querySelector('[data-found-refusal="not_saved"]')).not.toBeNull();
});

test('a state refusal carries no dismiss control', () => {
  const root = document.createElement('div');
  renderFoundConversation(root, state({ refused: 'gone', refusalKey: 'gone' }), h);
  expect(root.querySelector('[data-found-refusal="gone"] [data-dismiss]')).toBeNull();
});

// The `no_session_id` and `not_saved` refusals persist for the process
// lifetime. Repeated refresh requests cannot resolve them.
test.each(['no_session_id', 'not_saved'] as const)('a %s answer stops the screen asking', (word) => {
  const t = follow();
  t.answer(page(0, 0, [], { refused: word }));
  expect(t.cancelled).toBe(true);
  t.tick();
  t.f.tick();
  expect(t.asks).toHaveLength(1);
  expect(t.f.state.refused).toBe(word);
  // Process exit must still replace a persistent refusal with `gone`.
  t.f.rowGone();
  expect(t.f.state.refused).toBe('gone');
});

test('a row that stopped asking on a lasting refusal asks again when it goes and comes back', () => {
  const t = follow();
  t.answer(page(0, 0, [], { refused: 'no_session_id' }));
  t.f.rowGone();
  t.f.rowBack();
  expect(t.asks).toHaveLength(2);
  t.answer(page(0, 100, [say('a')]));
  t.f.tick();
  expect(t.asks).toHaveLength(3);
  expect(t.asks.at(-1)!.cursor).toEqual({ after: 100 });
});

// The `no_transcript_yet`, `busy`, `unreadable` and unanswered results
// can be transient, so continue requesting after them.
test.each(['no_transcript_yet', 'busy', 'unreadable'] as const)('a %s answer keeps the screen asking', (word) => {
  const t = follow();
  t.answer(page(0, 0, [], { refused: word }));
  expect(t.cancelled).toBe(false);
  t.tick();
  expect(t.asks).toHaveLength(2);
  t.answer(page(0, 0, [], { refused: word }));
  t.tick();
  expect(t.asks).toHaveLength(3);
});

test('an unanswered ask keeps the screen asking', () => {
  const t = follow();
  t.unanswered(t.asks[0]!.nonce);
  t.tick();
  expect(t.asks).toHaveLength(2);
});

test('a refusal on screen is not joined by a loading line while the screen asks again', () => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 0, [], { refused: 'no_transcript_yet' }));
  t.tick();
  expect(t.f.state.inFlight).toBe('tail');
  renderFoundConversation(root, t.f.state, h);
  expect(root.querySelector('[data-found-refusal="no_transcript_yet"]')).not.toBeNull();
  expect(root.querySelector('[data-found-pending]')).toBeNull();
  const fresh = follow();
  const other = document.createElement('div');
  renderFoundConversation(other, fresh.f.state, h);
  expect(other.querySelector('[data-found-pending]')).not.toBeNull();
});

// Found conversations must update while open.
// An open conversation must refresh without requiring it to be reopened.
test('an open found screen asks for what came after its last page on a timer', () => {
  const root = document.createElement('div');
  const t = follow();
  expect(t.asks.map((a) => a.cursor)).toEqual([undefined]);
  t.answer(page(0, 100, [say('first')]));
  renderFoundConversation(root, t.f.state, h);
  expect(drawn(root)).toHaveLength(1);
  t.tick();
  expect(t.asks.at(-1)!.cursor).toEqual({ after: 100 });
  t.answer(page(100, 160, [say('second')]));
  renderFoundConversation(root, t.f.state, h);
  expect(drawn(root).map((s) => s.includes('second'))).toEqual([false, true]);
  // Advance the cursor so the next request cannot duplicate the append.
  t.tick();
  expect(t.asks.at(-1)!.cursor).toEqual({ after: 160 });
  t.answer(page(160, 160, []));
  renderFoundConversation(root, t.f.state, h);
  expect(drawn(root)).toHaveLength(2);
});

test('an empty refresh keeps no page but moves the cursor', () => {
  const t = follow();
  t.answer(page(0, 100, [say('first')]));
  t.tick();
  t.answer(page(100, 140, []));
  expect(t.f.state.pages).toHaveLength(1);
  t.tick();
  expect(t.asks.at(-1)!.cursor).toEqual({ after: 140 });
});

test('an oversized-only append is warned once and not re-read, then an ordinary message draws', () => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 100, [say('first')]));
  t.tick();
  t.answer(page(100, 90_000, [], { too_large: 1 }));
  renderFoundConversation(root, t.f.state, h);
  expect(root.querySelector('[data-found-too-large]')?.textContent).toBe(FOUND_TOO_LARGE(1));
  t.tick();
  expect(t.asks.at(-1)!.cursor).toEqual({ after: 90_000 });
  t.answer(page(90_000, 90_050, [say('after the long one')]));
  renderFoundConversation(root, t.f.state, h);
  expect(root.querySelector('[data-found-too-large]')?.textContent).toBe(FOUND_TOO_LARGE(1));
  expect(drawn(root).at(-1)).toContain('after the long one');
});

test('a refresh tick while a history ask is pending sends nothing', () => {
  const t = follow();
  t.answer(page(500, 900, [say('tail')]));
  t.f.approach({ viewport: 100, height: 300, drawnRows: 3, first: 0, last: 0 }, 'older', true);
  expect(t.asks.at(-1)!.cursor).toEqual({ before: 500 });
  const sent = t.asks.length;
  t.tick();
  t.tick();
  expect(t.asks).toHaveLength(sent);
});

test('a history ask made while a refresh is pending waits for that answer', () => {
  const t = follow();
  t.answer(page(500, 900, [say('tail')]));
  t.tick();
  const refresh = t.asks.at(-1)!;
  expect(refresh.cursor).toEqual({ after: 900 });
  t.f.approach({ viewport: 100, height: 300, drawnRows: 3, first: 0, last: 0 }, 'older', true);
  expect(t.asks.at(-1)).toBe(refresh);
  t.answer(page(900, 900, []), refresh.nonce);
  expect(t.asks.at(-1)!.cursor).toEqual({ before: 500 });
});

const flush = async () => { for (let n = 0; n < 8; n++) await Promise.resolve(); };
const messages = (prefix: string, count: number) => Array.from({ length: count }, (_, n) => say(`${prefix} ${n}`));
const demand = (f: FoundFollow, direction: 'older' | 'newer') =>
  f.approach({ viewport: 100, height: 300,
    drawnRows: 3, first: direction === 'older' ? 0 : 2, last: direction === 'older' ? 0 : 2 }, direction, true);

test('one demand crosses empty projected byte pages and reveals a short floor batch', async () => {
  const t = follow();
  t.answer(page(500, 900, [say('tail')]));
  demand(t.f, 'older');
  t.answer(page(200, 500, []));
  await flush();
  expect(t.asks.at(-1)?.cursor).toEqual({ before: 200 });
  t.answer(page(0, 200, [say('older')]));
  await flush();
  expect(t.f.state.pages.map((p) => p.from)).toEqual([0, 500]);
  expect(t.f.state.window).toHaveLength(2);
  expect(t.f.state.followEnd).toBe(900);
  expect(t.f.state.historyLine).toBe('Start of available history.');
});

test('closing the found screen, the row disappearing, or a gone answer stops asking', () => {
  const closed = follow();
  closed.answer(page(0, 100, [say('a')]));
  closed.f.close();
  closed.tick();
  closed.f.approach({ viewport: 100, height: 300, drawnRows: 3, first: 0, last: 0 }, 'older', true);
  expect(closed.asks).toHaveLength(1);
  expect(closed.cancelled).toBe(true);

  const left = follow();
  left.answer(page(0, 100, [say('a')]));
  left.f.rowGone();
  left.tick();
  expect(left.asks).toHaveLength(1);
  expect(left.cancelled).toBe(true);
  const root = document.createElement('div');
  renderFoundConversation(root, left.f.state, h);
  expect(drawn(root)).toHaveLength(1);
  expect(root.querySelector('[data-found-refusal="gone"] .s-main')?.textContent).toBe(FOUND_REFUSAL.gone);

  const gone = follow();
  gone.answer(page(0, 100, [say('a')]));
  gone.tick();
  gone.answer(page(0, 0, [], { refused: 'gone' }));
  gone.tick();
  expect(gone.asks).toHaveLength(2);
  expect(gone.cancelled).toBe(true);
  expect(gone.f.state.pages).toHaveLength(1);
});

test('a page with too_large shows how many messages were too long', () => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 100, [say('a')], { too_large: 3 }));
  renderFoundConversation(root, t.f.state, h);
  expect(root.querySelector('[data-found-too-large]')?.textContent).toBe(FOUND_TOO_LARGE(3));
});

test('a short opening fills from its older byte boundary without a scroll event', () => {
  const t = follow();
  t.answer(page(4096, 9000, [say('tail')]));
  t.f.approach({ viewport: 100, height: 150, drawnRows: 3, first: 1, last: 2 }, null, false);
  expect(t.asks).toHaveLength(1);
  t.f.approach({ viewport: 100, height: 80, drawnRows: 0, first: -1, last: -1 }, null, false);
  expect(t.asks.at(-1)?.cursor).toEqual({ before: 4096 });
});

test('the visible window restores dropped newest rows by after cursor and resumes follow', async () => {
  const t = follow();
  t.answer(page(1000, 1100, messages('early tail', 100)));
  for (let i = 1; i < 3; i++) {
    t.tick();
    t.answer(page(1000 + i * 100, 1100 + i * 100, messages(`new ${i}`, 100)));
  }
  expect(t.f.state.window).toHaveLength(300);
  demand(t.f, 'older');
  t.answer(page(900, 1000, messages('older', 100)));
  await flush();
  expect(t.f.state.window).toHaveLength(300);
  expect(t.f.state.live).toBe(false);
  const sent = t.asks.length;
  t.tick();
  expect(t.asks).toHaveLength(sent);
  demand(t.f, 'newer');
  expect(t.asks.at(-1)?.cursor).toEqual({ after: 1200 });
  t.answer(page(1200, 1300, messages('new 2', 100)));
  await flush();
  demand(t.f, 'newer');
  t.answer(page(1300, 1320, [say('arrived while parked')]));
  await flush();
  expect(t.asks.at(-1)?.cursor).toEqual({ after: 1320 });
  t.answer(page(1320, 1320, []));
  await flush();
  expect(t.f.state.live).toBe(true);
  expect(t.f.state.followEnd).toBe(1320);
  expect(t.f.state.window).toHaveLength(300);
  expect(t.f.state.window?.at(-1)?.item).toMatchObject({ text: 'arrived while parked' });
});

test('a direction reversal drains a stale earlier result without revealing it', async () => {
  const t = follow();
  t.answer(page(1000, 1100, messages('early tail', 100)));
  for (let i = 1; i < 3; i++) {
    t.tick();
    t.answer(page(1000 + i * 100, 1100 + i * 100, messages(`new ${i}`, 100)));
  }
  demand(t.f, 'older');
  t.answer(page(900, 1000, messages('older', 100)));
  await flush();
  expect(t.f.state.live).toBe(false);
  const before = t.f.state.window;
  demand(t.f, 'older');
  const stale = t.asks.at(-1)!;
  demand(t.f, 'newer');
  t.answer(page(800, 900, messages('stale', 100)), stale.nonce);
  await flush();
  expect(t.f.state.window).toEqual(before);
  expect(t.asks.at(-1)?.cursor).toEqual({ after: 1200 });
});

test('an open whose answer was lost, or that had nothing yet, asks for the end again', () => {
  const t = follow();
  t.unanswered('n1');
  t.tick();
  expect(t.asks.map((a) => a.cursor)).toEqual([undefined, undefined]);
  t.answer(page(0, 0, [], { refused: 'no_transcript_yet' }));
  t.tick();
  expect(t.asks.map((a) => a.cursor)).toEqual([undefined, undefined, undefined]);
});

test('with no link the open sends nothing and the next tick tries again', () => {
  let up = false;
  const asks: FoundCursor[] = [];
  let timer: () => void = () => {};
  shell(
    (c) => { if (!up) return null; asks.push(c); return 'n1'; },
    (_ms, fn) => { timer = fn; return () => {}; },
  ).open(ID, 'owner-1');
  expect(asks).toEqual([]);
  up = true;
  timer();
  expect(asks).toEqual([undefined]);
});

test('a later page patches the screen without rebuilding it', () => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 100, [say('first')]));
  renderFoundConversation(root, t.f.state, h);
  const shell = root.firstElementChild;
  const firstPage = root.querySelector('[data-history-row="found:0-100:0:0"]');
  t.tick();
  t.answer(page(100, 200, [say('second')]));
  renderFoundConversation(root, t.f.state, h);
  expect(root.firstElementChild).toBe(shell);
  expect(firstPage).not.toBeNull();
  expect(root.querySelector('[data-history-row="found:0-100:0:0"]')).toBe(firstPage);
  expect(drawn(root)).toHaveLength(2);
});

// Records in a found transcript often carry no timestamp. An opened ▸ is
// kept by the row's place in the page, so two unstamped rows must not
// share one key and open together when the screen is drawn again.
test('an opened ▸ on one unstamped found row stays the only open one after a rebuild', () => {
  const records = [{ type: 'mystery-first', note: 'a' }, { type: 'mystery-second', note: 'b' }];
  const pages = [page(0, 100, records)];
  const disclosures = (root: HTMLElement) =>
    Array.from(root.querySelectorAll<HTMLDetailsElement>('[data-found-tail] details.unfold'));
  const first = document.createElement('div');
  renderFoundConversation(first, state({ pages }), h);
  const before = disclosures(first);
  expect(before).toHaveLength(2);
  expect(before.map((d) => d.open)).toEqual([false, false]);
  before[0]!.open = true;
  before[0]!.dispatchEvent(new Event('toggle'));

  const again = document.createElement('div');
  renderFoundConversation(again, state({ pages }), h);
  const after = disclosures(again);
  expect(after[0]).not.toBe(before[0]);
  expect(after.map((d) => d.open)).toEqual([true, false]);
});

// Draw prompts typed into a found session as unmarked prompts.
// Typed found-session prompts must remain visible without operator-message
// styling or a context disclosure. They were not sent from this phone.
test('a prompt typed into a found session draws as a prompt without the operator\'s own styling', () => {
  const root = document.createElement('div');
  const typed = {
    type: 'user', timestamp: '2026-10-27T10:00:00.000Z', typed: true,
    message: { role: 'user', content: [{ type: 'text', text: 'run the tests' }] },
  };
  renderFoundConversation(root, state({ pages: [page(0, 100, [typed])] }), h);
  const row = root.querySelector('[data-found-tail] [data-line]') as HTMLElement;
  expect(row.getAttribute('data-role')).toBe('user');
  expect(row.querySelector('.tbubble')?.textContent).toBe('run the tests');
  expect(row.classList.contains('is-user')).toBe(false);
  expect(row.classList.contains('is-found-prompt')).toBe(true);
  expect(row.querySelector('.tlabel')?.textContent).not.toContain('You');
  expect(root.querySelector('[data-found-tail] [data-tool="context"]')).toBeNull();
});

// A found session opens as a conversation, using the session view's presentation.
// Treat harness-generated user records, including task notifications
// and slash-command echoes, as context just as the session view does.
// Only the server's typed marker identifies a prompt.
test.each([
  ['says it was not typed', { typed: false }],
  ['does not say', {}],
])('a user record that %s folds as context, as the session view folds it', (_name, marker) => {
  const root = document.createElement('div');
  const note = {
    type: 'user', timestamp: '2026-10-27T10:00:00.000Z', ...marker,
    message: { role: 'user', content: [{ type: 'text', text: '<task-notification>done</task-notification>' }] },
  };
  renderFoundConversation(root, state({ pages: [page(0, 100, [note])] }), h);
  expect(root.querySelector('[data-found-tail] [data-tool="context"]')).not.toBeNull();
  expect(root.querySelector('[data-found-tail] .is-found-prompt')).toBeNull();
  expect(root.querySelector('[data-found-tail] [data-role="user"]')).toBeNull();
});

test('a record with a timestamp draws its time the way a session row does', () => {
  const root = document.createElement('div');
  const at = '2026-10-27T10:07:00.000Z';
  const hhmm = (ts: number) => {
    const d = new Date(ts);
    return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  };
  const records = [
    { ...say('the answer'), timestamp: at },
    { type: 'user', timestamp: at, typed: true, message: { content: [{ type: 'text', text: 'q' }] } },
  ];
  renderFoundConversation(root, state({ pages: [page(0, 100, records)] }), h);
  const labels = Array.from(root.querySelectorAll('[data-found-tail] .tlabel')).map((n) => n.textContent);
  expect(labels).toEqual([`Model · ${hhmm(Date.parse(at))}`, hhmm(Date.parse(at))]);
});

test('a label carrying " · " of its own is not cut', () => {
  const root = document.createElement('div');
  const at = '2026-10-27T10:07:00.000Z';
  renderFoundConversation(root, state({ pages: [page(0, 100, [{ ...say('a'), timestamp: at }])] }), h);
  expect(root.querySelector('[data-found-tail] .tlabel')?.textContent).toMatch(/^Model · \d\d:\d\d$/);
});

test('a found row that comes back while its screen is open resumes from the end', () => {
  const t = follow();
  t.answer(page(0, 100, [say('a')]));
  t.f.rowGone();
  expect(t.cancelled).toBe(true);
  const before = t.asks.length;
  t.f.rowBack();
  expect(t.f.state.refused).toBeUndefined();
  expect(t.f.state.pages).toEqual([]);
  expect(t.asks.length).toBe(before + 1);
  expect(t.asks.at(-1)!.cursor).toBeUndefined();
  t.answer(page(0, 150, [say('a'), say('b')]));
  expect(t.f.state.live).toBe(true);
});

// A live process check can return `gone` before the next activity scan
// removes the row. Rendering that still-listed row calls `rowBack()`.
// It must not reset pages or restart requests until an actual disappearance
// and return, or each refresh would clear content and receive `gone` again.
test('a gone answer while the row is still listed keeps what was drawn and asks nothing more', () => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 100, [say('a')]));
  t.f.tick();
  t.answer(page(0, 0, [], { refused: 'gone' }));
  const sent = t.asks.length;
  for (let render = 0; render < 3; render += 1) t.f.rowBack();
  t.tick();
  expect(t.asks).toHaveLength(sent);
  expect(t.f.state.refused).toBe('gone');
  expect(t.f.state.pages).toHaveLength(1);
  t.f.rowGone();
  renderFoundConversation(root, t.f.state, h);
  expect(drawn(root)).toHaveLength(1);
  expect(root.querySelector('[data-found-refusal="gone"] .s-main')?.textContent).toBe(FOUND_REFUSAL.gone);
  expect(t.asks).toHaveLength(sent);
});

test('a found row that stays gone keeps what was drawn and the gone line, and a closed screen never resumes', () => {
  const root = document.createElement('div');
  const t = follow();
  t.answer(page(0, 100, [say('a')]));
  t.f.rowGone();
  t.f.rowGone();
  renderFoundConversation(root, t.f.state, h);
  expect(drawn(root)).toHaveLength(1);
  expect(root.querySelector('[data-found-refusal="gone"] .s-main')?.textContent).toBe(FOUND_REFUSAL.gone);
  const closed = follow();
  closed.answer(page(0, 100, [say('a')]));
  closed.f.rowGone();
  closed.f.close();
  const sent = closed.asks.length;
  closed.f.rowBack();
  expect(closed.asks).toHaveLength(sent);
});

test('no row on the found screen can open the Spawned list', () => {
  const root = document.createElement('div');
  const delegation = { type: 'tunel', subtype: 'native_delegation', item_id: 'i1', child_ids: [], raw: {} };
  const onOpenSpawnedPane = vi.fn();
  renderFoundConversation(root, state({ pages: [page(0, 100, [delegation])] }), {
    ...h, onOpenSpawnedPane,
  } as unknown as Handlers);
  const links = Array.from(root.querySelectorAll<HTMLButtonElement>('[data-native-spawned-link]'));
  expect(links).toHaveLength(1);
  expect(links.every((l) => l.disabled)).toBe(true);
  links[0]!.click();
  expect(onOpenSpawnedPane).not.toHaveBeenCalled();
});

test('a replaced found pane discards a held reply and can request the same cursor', async () => {
  const t = follow();
  const host = document.createElement('div');
  document.body.append(host);
  const bind = () => {
    const tail = document.createElement('div');
    Object.defineProperties(tail, {
      clientHeight: { value: 100 }, scrollHeight: { value: 300 },
    });
    host.replaceChildren(tail);
    t.f.bind(tail, () => tail.scrollTop >= 0);
    return tail;
  };
  try {
    t.answer(page(500, 900, [say('tail')]));
    const tail = bind();
    demand(t.f, 'older');
    tail.scrollTop = -10;
    tail.dispatchEvent(new Event('scroll'));
    const sent = t.asks.length;
    t.answer(page(0, 500, [say('held reply')]));
    await flush();
    expect(t.f.state.historyLine).toBe('Loading earlier messages.');
    expect(t.f.state.pages.map((p) => p.from)).toEqual([500]);
    expect(t.asks).toHaveLength(sent);
    bind();
    expect(t.f.state.historyLine).toBeNull();
    tail.scrollTop = 0;
    tail.dispatchEvent(new Event('scroll'));
    await flush();
    expect(t.f.state.pages.map((p) => p.from)).toEqual([500]);
    demand(t.f, 'older');
    expect(t.asks).toHaveLength(sent + 1);
    expect(t.asks.at(-1)?.cursor).toEqual({ before: 500 });
  } finally {
    t.f.close();
    host.remove();
  }
});

function positionFoundWindow(tail: HTMLElement, rows: readonly { key: string }[], viewport: number) {
  for (const { key } of rows) {
    const row = document.createElement('div');
    row.setAttribute('data-history-row', key);
    tail.append(row);
  }
  Object.defineProperties(tail, {
    clientHeight: { value: viewport }, scrollHeight: { value: 12_000 },
  });
  positionHistoryRows(tail);
}

test.each([
  { gap: 8, live: false, end: 900, last: 'opening 299' },
  { gap: 7.5, live: true, end: 1000, last: 'incoming 99' },
])('live found updates that would drop visible rows at a $gap px gap leave live=$live', ({ gap, live, end, last }) => {
  const t = follow();
  const tail = document.createElement('div');
  document.body.append(tail);
  try {
    t.answer(page(500, 900, messages('opening', 300)));
    // A tall viewport keeps row 75 visible near the bottom. The update trims rows 0 through 99.
    const visibleKey = t.f.state.window![75]!.key;
    positionFoundWindow(tail, t.f.state.window!, 9000);
    tail.scrollTop = 3000 - gap;
    t.f.bind(tail);
    t.tick();
    expect(t.asks.at(-1)?.cursor).toEqual({ after: 900 });
    t.answer(page(900, 1000, messages('incoming', 100)));
    expect(t.f.state.live).toBe(live);
    expect(t.f.state.followEnd).toBe(end);
    expect(t.f.state.window?.some((row) => row.key === visibleKey)).toBe(!live);
    expect(t.f.state.window?.at(-1)?.item).toMatchObject({ text: last });
  } finally {
    t.f.close();
    tail.remove();
  }
});

test('a late found reply cannot evict readable rows or reask on paint', async () => {
  const t = follow();
  const tail = document.createElement('div');
  document.body.append(tail);
  try {
    t.answer(page(500, 900, messages('opening', 300)));
    positionFoundWindow(tail, t.f.state.window!, 100);
    t.f.bind(tail);
    demand(t.f, 'older');
    expect(t.asks.at(-1)?.cursor).toEqual({ before: 500 });
    tail.scrollTop = 11_900;
    const sent = t.asks.length;
    t.answer(page(0, 500, messages('earlier', 100)));
    await flush();
    expect(t.f.state.pages.map((p) => p.from)).toEqual([500]);
    expect(t.f.state.historyLine).toBeNull();

    t.f.bind(tail);
    tail.scrollTop = 0;
    t.f.bind(tail);
    await flush();
    expect(t.asks).toHaveLength(sent);
    tail.scrollTop = 1;
    tail.dispatchEvent(new Event('scroll'));
    tail.scrollTop = 0;
    tail.dispatchEvent(new Event('scroll'));
    await flush();
    expect(t.asks).toHaveLength(sent + 1);
    expect(t.asks.at(-1)?.cursor).toEqual({ before: 500 });
  } finally {
    t.f.close();
    tail.remove();
  }
});
