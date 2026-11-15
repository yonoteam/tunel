// @vitest-environment jsdom
import { test, expect, vi } from 'vitest';
import { renderSession, type SessionState } from '../../src/views/session.js';
import { refreshTail, drawnItems, type TailRebuildReason } from '../../src/views/session-tail.js';
import { UNKNOWN_QUOTE_CHARS } from '../../src/views/session-parts.js';
import { measured } from '../helpers/measured.js';
import type { Handlers } from '../../src/views/types.js';
import type { Frame } from '../../src/wire.js';
import {
  PathMessageCache, initialPathLinks, nextCandidates, pathRequestAllowed, pathRequested, pathAnswered,
  performPathEffect, type PathLinksState,
} from '../../src/model/path-links.js';
import type { ResolvePathsAnswer } from '../../src/frame-body.js';
import * as traceReader from '../../src/trace.js';
import { readFileSync } from 'node:fs';
import path from 'node:path';

// noop, trace(), session() copied verbatim from pwa/test/views/keyboard.test.ts:7-21
const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

function trace(seq: number, text: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json', body: { text } };
}

/** The shell's path-link loop for one resident: the model records each
 *  request, and the drawn-message cache learns its answer through the effect. */
function pathLoop(modelId: string) {
  const cache = new PathMessageCache();
  let state: PathLinksState = initialPathLinks;
  return {
    cache,
    next(nonce: string): { nonce: string; candidates: string[]; seqs: number[] } | null {
      if (!pathRequestAllowed(state, modelId, nonce)) return null;
      const batch = nextCandidates(cache, modelId);
      if (!batch) return null;
      state = pathRequested(state, modelId, nonce, batch.candidates, batch.messages);
      return { nonce, candidates: batch.candidates, seqs: [...batch.messages.keys()] };
    },
    answered(nonce: string, answer: ResolvePathsAnswer): void {
      const t = pathAnswered(state, nonce, answer);
      state = t.state;
      for (const effect of t.effects) performPathEffect(cache, effect as Parameters<typeof performPathEffect>[1]);
    },
  };
}

const session = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null, resume: null, chat: null, ...over,
});

test('resolved_messages_upgrade_in_place_with_all_text_blocks_and_real_trace_sequences', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frame: Frame = { ...trace(17, ''), body: { type: 'assistant', message: { content: [
    { type: 'text', text: 'First `README`' }, { type: 'text', text: 'Second [ledger](ledger.md:12)' },
  ] } } };
  const paths = pathLoop('m1');
  const pathMessages = paths.cache;
  const state = session({ frames: [frame], pathMessages });
  const h = { ...noop, onOpenPathLink: vi.fn() };
  renderSession(root, 'm1', state, h);
  expect(root.querySelector('[data-path-link]')).toBeNull();
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const rows = [...tail.children];
  const bubbles = [...tail.querySelectorAll('.tbubble')];
  const composer = root.querySelector('[data-chat]');
  tail.scrollTop = 123;
  expect(paths.next('request')).toEqual({
    nonce: 'request', candidates: ['README', 'ledger.md'], seqs: [17],
  });
  paths.answered('request', { nonce: 'request', results: [{ path: 'docs/README' }, { path: 'ledger.md' }] });
  renderSession(root, 'm1', state, h);
  expect([...tail.children]).toEqual(rows);
  rows.forEach((row, i) => expect(tail.children[i]).toBe(row));
  bubbles.forEach((bubble, i) => expect(tail.querySelectorAll('.tbubble')[i]).toBe(bubble));
  expect(root.querySelector('[data-chat]')).toBe(composer);
  expect(tail.scrollTop).toBe(123);
  expect([...root.querySelectorAll('[data-path-link]')].map((b) => b.textContent)).toEqual(['README', 'ledger']);
  (root.querySelector('[data-path-link="docs/README"]') as HTMLElement).click();
  expect(h.onOpenPathLink).toHaveBeenCalledWith('m1', 'docs/README');
});

test('later_path_batches_keep_markdown_scrollers_and_existing_buttons', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const text = [
    '`README` ' + Array.from({ length: 31 }, (_, i) => `\`file-${i}.md\``).join(' '),
    '', '| Wide column |', '| --- |', `| ${'wide cell '.repeat(40)} |`,
    '', '```text', 'long_code_'.repeat(100), '```', '', '[**ledger**](ledger.md:12)',
  ].join('\n');
  const frame: Frame = { ...trace(17, ''), body: { type: 'assistant', message: { content: [{ type: 'text', text }] } } };
  const paths = pathLoop('m1');
  const pathMessages = paths.cache;
  const state = session({ frames: [frame], pathMessages });
  const h = { ...noop, onOpenPathLink: vi.fn() };
  renderSession(root, 'm1', state, h);
  const table = root.querySelector('.md-table') as HTMLElement;
  const pre = root.querySelector('.md pre') as HTMLElement;
  const code = root.querySelector('.md p code')!;
  const emphasis = root.querySelector('.md strong')!;
  table.scrollLeft = 37;
  pre.scrollLeft = 61;
  const first = paths.next('first')!;
  expect(first.candidates).toHaveLength(32);
  paths.answered('first', { nonce: 'first', results: first.candidates.map((p) => ({ path: p })) });
  renderSession(root, 'm1', state, h);
  expect(root.querySelector('.md-table')).toBe(table);
  expect(root.querySelector('.md pre')).toBe(pre);
  expect(table.scrollLeft).toBe(37);
  expect(pre.scrollLeft).toBe(61);
  const button = root.querySelector('[data-path-link="README"]')!;
  expect(button.querySelector('code')).toBe(code);
  expect(root.querySelector('.md strong')).toBe(emphasis);
  const second = paths.next('second')!;
  expect(second.candidates).toEqual(['ledger.md']);
  paths.answered('second', { nonce: 'second', results: [{ path: 'ledger.md' }] });
  renderSession(root, 'm1', state, h);
  expect(root.querySelector('[data-path-link="README"]')).toBe(button);
  expect(root.querySelector('.md-table')).toBe(table);
  expect(root.querySelector('.md pre')).toBe(pre);
  expect(table.scrollLeft).toBe(37);
  expect(pre.scrollLeft).toBe(61);
  const ledger = root.querySelector('[data-path-link="ledger.md"]')!;
  expect(ledger.querySelector('strong')).toBe(emphasis);
  (ledger as HTMLElement).click();
  expect(h.onOpenPathLink).toHaveBeenCalledWith('m1', 'ledger.md');
});

test('known_path_message_sequences_skip_trace_parsing_on_refresh', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frame: Frame = { ...trace(17, ''), body: { type: 'assistant', message: { content: [{ type: 'text', text: '`README`' }] } } };
  const paths = pathLoop('m1');
  const pathMessages = paths.cache;
  const retained = trace(16, 'retained raw record');
  const state = session({ frames: [retained, frame], pathMessages });
  const h = { ...noop, onOpenPathLink: vi.fn() };
  renderSession(root, 'm1', state, h);
  const parse = vi.spyOn(traceReader, 'toTraceItems');
  try {
    refreshTail(root.firstElementChild as HTMLElement, 'm1', state, h, false, 1);
    expect(parse).not.toHaveBeenCalled();
    const request = paths.next('answer')!;
    paths.answered('answer', { nonce: 'answer', results: [{ path: 'README' }] });
    refreshTail(root.firstElementChild as HTMLElement, 'm1', state, h, false, 1);
    expect(parse).not.toHaveBeenCalled();
    expect(root.querySelector('[data-path-link="README"]')).not.toBeNull();
    const added: Frame = { ...trace(18, ''), body: { type: 'assistant', message: { content: [{ type: 'text', text: '`new.md`' }] } } };
    refreshTail(root.firstElementChild as HTMLElement, 'm1', { ...state, frames: [retained, frame, added] }, h, false, 1);
    expect(parse.mock.calls.length).toBeGreaterThan(0);
    expect(parse.mock.calls.every(([body]) => body === added.body)).toBe(true);
    expect(paths.next('new')?.candidates).toEqual(['new.md']);
  } finally { parse.mockRestore(); }
});

/** One stored stage of a coordinator message, as the control plane writes it
 *  onto a participant's trace: every stage under the same `message_id`. */
function coordinatorFrame(
  seq: number, messageId: string, stage: string, direction = 'coordinator-to-resident',
): Frame {
  const toResident = direction === 'coordinator-to-resident';
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace', content_type: 'application/json', body: {
    type: 'tunel', subtype: 'coordinator_message', message_id: messageId,
    projection_id: `projection-${messageId}`, participant_id: 'm1', exchange_id: `exchange-${messageId}`,
    sender_id: toResident ? 'coordinator-1' : 'm1', sender_name: toResident ? 'Ada' : 'Reviewer',
    recipient_id: toResident ? 'm1' : 'coordinator-1', recipient_name: toResident ? 'Reviewer' : 'Ada',
    direction, timestamp_ms: seq, text: `words of ${messageId}`, stage,
    coordinator_origin: { version: 1, coordinator_id: 'coordinator-1', coordinator_name: 'Ada' },
  } };
}

test('an unchanged tail is not rebuilt', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const state = session({ frames: [trace(1, 'first'), trace(2, 'second')] });

  renderSession(root, 'm1', state, noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.children);

  // Same state, rendered again: nothing the tail draws has changed.
  renderSession(root, 'm1', session({ frames: state.frames }), noop);
  const after = Array.from(tail.children);

  expect(after.length).toBe(before.length);
  // Node identity, not markup equality: a rebuild producing identical markup
  // would pass a text comparison and still be the defect being guarded.
  after.forEach((n, i) => expect(n).toBe(before[i]));
});

// The fallback, not the live path: a *different object* carrying the sequence
// already on screen. `TraceCache.append` returns early on a sequence it already
// holds, so the running app cannot produce this — a frame is the same object
// every time it is handed to the view, which is what the append below relies
// on. This is what happens when that assumption does not hold anyway, and the
// answer is to draw in full rather than to trust a prefix that was never
// checked. Its old name, "a new frame does rebuild it", is now false of the
// case a live session actually takes.
test('frames that are not the same objects are drawn in full', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')] }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.children);

  renderSession(root, 'm1', session({ frames: [trace(1, 'first'), trace(2, 'second')] }), noop);
  const after = Array.from(tail.children);

  expect(root.textContent).toContain('second');
  // Node identity is what says this was a redraw and not an append: a length
  // comparison cannot tell the two apart, since both end with one more row
  // than they started with.
  expect(after[0]).not.toBe(before[0]);
});

// The cost this whole path exists to remove. A record arriving used to destroy
// and recreate a node per row in the conversation, so the price of one record
// was the length of the trace — paid again on the next one. The rows already
// on screen are a prefix of the rows now wanted, so only the suffix is new.
test('a record arriving appends its row and keeps every node above it', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(1, 'first'), trace(2, 'second'), trace(3, 'third')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.children);

  // The same frame objects, one more on the end — which is what the cache
  // hands the view when a resident speaks: it returns a fresh array of the
  // same immutable frames.
  renderSession(root, 'm1', session({ frames: [...held, trace(4, 'fourth')] }), noop);

  expect(tail.children.length).toBe(before.length + 1);
  // Node identity, not markup: rows rebuilt to identical markup would pass a
  // text comparison and would still have destroyed the reader's expanded
  // disclosures and any tap in flight over them.
  before.forEach((n, i) => expect(tail.children[i]).toBe(n));
  expect(tail.children[before.length]!.textContent).toContain('fourth');
});

// The prefix test is on frame identity, and it has to be: the cache evicts
// from the front once a channel is full, which moves every row while leaving
// the count looking like a plain append. Appending onto that would show the
// evicted record's row above records it no longer sits beside.
test('an eviction from the front is drawn in full, not appended to', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(1, 'first'), trace(2, 'second')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.children);

  // What a full ring does: the oldest goes, two newer arrive.
  renderSession(root, 'm1', session({ frames: [held[1]!, trace(3, 'third'), trace(4, 'fourth')] }), noop);

  expect(root.textContent).not.toContain('first');
  expect(root.textContent).toContain('second');
  expect(root.textContent).toContain('fourth');
  expect(tail.children[0]).not.toBe(before[0]);
});

// A gap opens on the same render that delivers the frame that revealed it —
// a reconnect finds a live record whose sequence has left a hole behind it —
// so "the frames grew" and "the marker has to be drawn" arrive together. Both
// have to happen, and appending only the new frame would put the record on
// screen with nothing saying what is missing above it.
test('a gap opening under a new frame still draws its marker', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(1, 'first'), trace(2, 'second')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;

  renderSession(root, 'm1', session({ frames: [...held, trace(40, 'after the hole')], gap: { count: 37 } }), noop);

  // The marker leads the tail, which is why a gap has to redraw rather than
  // append: every row's position shifts by one, and the `open` rescue is
  // keyed on the frame's own sequence for exactly that reason.
  expect(tail.querySelector('.gapmark')!.getAttribute('data-missing')).toBe('37');
  expect(tail.querySelector('.gapmark button')!.textContent).toBe('Show 37 earlier');
  expect(tail.children[0]!.className).toContain('gapmark');
  expect(root.textContent).toContain('after the hole');
});

// The undelivered-message row closes the tail, below every record. A record
// arriving has to land in front of it, or the trace reads as though the
// resident answered a message it never received.
test('a record appended under an undelivered message stays above it', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const chat = { nonce: 'n1', text: 'never arrived', reason: 'no shim' };
  const held = [trace(1, 'first')];
  renderSession(root, 'm1', session({ frames: held, chat }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const failureRow = tail.querySelector('[data-chat-status="undelivered"]');
  expect(tail.children[tail.children.length - 1]).toBe(failureRow);

  renderSession(root, 'm1', session({ frames: [...held, trace(2, 'second')], chat }), noop);

  // Still last, still the same node, with the new record above it.
  expect(tail.children[tail.children.length - 1]).toBe(failureRow);
  expect(tail.children[tail.children.length - 2]!.textContent).toContain('second');
});

// A receipt that comes back late keeps the send's nonce, so the line it draws
// is the same message's second state. Putting away "Delivery unknown." must
// not put away the refusal that answers it. The page remembers a dismissal
// for its lifetime, so these nonces are used by no other test.
test('dismissing delivery unknown does not hide a later not delivered line', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(1, 'first')];
  renderSession(root, 'm1', session({ frames: held,
    chat: { nonce: 'late-1', text: 'are you there', reason: '', unknown: true } }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  (tail.querySelector('[data-chat-status="unknown"] [data-dismiss]') as HTMLElement).click();
  expect(tail.querySelector('[data-chat-status]')).toBeNull();

  renderSession(root, 'm1', session({ frames: held,
    chat: { nonce: 'late-1', text: 'are you there', reason: 'no shim' } }), noop);
  const row = root.querySelector('.trace-tail [data-chat-status="undelivered"]');
  expect(row, 'the not delivered line is drawn').not.toBeNull();
  expect(row!.textContent).toContain('Not delivered — no shim');
});

// The same message, unknown and then refused with an empty reason: only the
// state differs, and the line still has to change.
test('a late refusal with an empty reason replaces delivery unknown', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(1, 'first')];
  renderSession(root, 'm1', session({ frames: held,
    chat: { nonce: 'late-2', text: 'are you there', reason: '', unknown: true } }), noop);
  renderSession(root, 'm1', session({ frames: held,
    chat: { nonce: 'late-2', text: 'are you there', reason: '' } }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  expect(tail.querySelector('[data-chat-status="unknown"]')).toBeNull();
  expect(tail.querySelector('[data-chat-status="undelivered"]')).not.toBeNull();
});

const APP_CSS = readFileSync(path.join(__dirname, '../../public/app.css'), 'utf8');
/** The declarations of the stylesheet's first rule for exactly `selector`. */
function cssRule(selector: string): string {
  const at = APP_CSS.search(new RegExp(`(^|\\n|\\})${selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\{`));
  expect(at, `app.css has a rule for ${selector}`).toBeGreaterThanOrEqual(0);
  const open = APP_CSS.indexOf('{', at);
  return APP_CSS.slice(open + 1, APP_CSS.indexOf('}', open)).replace(/\s+/g, '');
}

// The operator's choice for a send whose receipt never came: a quiet grey
// line under the conversation. It may well have arrived, so there is no second
// copy of the words and nothing red.
test('delivery unknown is one quiet grey line with its dismiss control', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')],
    chat: { nonce: 'grey-1', text: 'are you there', reason: '', unknown: true } }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const row = tail.querySelector('[data-chat-status="unknown"]') as HTMLElement;
  expect(row.className).toBe('chat-unknown');
  expect(row.textContent).toBe('Delivery unknown: "are you there"');
  expect(tail.children[tail.children.length - 1], 'it sits under everything sent').toBe(row);
  expect(row.querySelector('.tbubble, .chat-fail'), 'no repeated bubble, no red mark').toBeNull();
  // The words appear once, quoted in the line, never as a second bubble.
  expect(tail.textContent!.split('are you there')).toHaveLength(2);
  // The only drawing in it is the dismiss ×; no cross in front of the words.
  expect([...row.querySelectorAll('svg')].every((svg) => svg.closest('[data-dismiss]'))).toBe(true);
  expect(row.querySelector(':scope > [data-dismiss]')).not.toBeNull();
  const look = cssRule('.chat-unknown');
  expect(look).toContain('color:var(--muted)');
  expect(look).not.toContain('halt');
  (row.querySelector('[data-dismiss]') as HTMLElement).click();
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')],
    chat: { nonce: 'grey-1', text: 'are you there', reason: '', unknown: true } }), noop);
  expect(root.querySelector('[data-chat-status]')).toBeNull();
});

// The line names the send by its words, on one line: runs of whitespace are
// one space, and a long message is cut to its first UNKNOWN_QUOTE_CHARS
// characters and `…`.
test('delivery unknown quotes the words on one line, cut when long', () => {
  const line = (text: string, nonce: string): string => {
    const root = document.createElement('div');
    document.body.appendChild(root);
    renderSession(root, 'm1', session({ chat: { nonce, text, reason: '', unknown: true } }), noop);
    return root.querySelector('[data-chat-status="unknown"]')!.textContent!;
  };
  expect(UNKNOWN_QUOTE_CHARS).toBe(40);
  expect(line('  two\n\nlines\tand   spaces ', 'quote-1')).toBe('Delivery unknown: "two lines and spaces"');
  const forty = 'a'.repeat(40);
  expect(line(forty, 'quote-2')).toBe(`Delivery unknown: "${forty}"`);
  expect(line(`${forty}b`, 'quote-3')).toBe(`Delivery unknown: "${forty}…"`);
  expect(line(`please read the whole of the design document and tell me`, 'quote-4'))
    .toBe('Delivery unknown: "please read the whole of the design docu…"');
});

test('a failed send keeps its red look: the dashed bubble, the cross and the reason', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')],
    chat: { nonce: 'red-1', text: 'are you there', reason: 'no shim' } }), noop);
  const row = root.querySelector('.trace-tail [data-chat-status="undelivered"]') as HTMLElement;
  expect(row.className).toBe('tline is-user is-undelivered');
  expect(row.getAttribute('data-role')).toBe('user');
  expect(row.querySelector('.tbubble')?.textContent).toBe('are you there');
  const mark = row.querySelector('.chat-fail') as HTMLElement;
  expect(mark.textContent).toBe('Not delivered — no shim');
  expect(mark.querySelector(':scope > svg'), 'the red cross').not.toBeNull();
  expect(mark.querySelector('[data-dismiss]')).not.toBeNull();
  expect(cssRule('.chat-fail')).toContain('color:var(--halt)');
  expect(cssRule('.tline.is-undelivered .tbubble')).toContain('dashedvar(--halt)');
});

// A link to a child is labelled with its id until the child's name is known:
// `native-` and 64 hex digits with no break in them. Both places that draw
// one wear the class whose rule lets the label break anywhere.
test('a child link labelled with a long id may break anywhere', () => {
  const id = `native-${'22421f3571f1e9a6'.repeat(4)}`;
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames: Frame[] = [
    { ...trace(1, ''), body: { type: 'tunel', subtype: 'native_delegation', item_id: 'd-1', thread_ids: [], child_ids: [id], raw: {} } },
    { ...trace(2, ''), body: { type: 'tunel', subtype: 'spawn_outcome', event_id: 'e-1', operation_id: 'o-1', result: 'launched', child_id: id } },
  ];
  renderSession(root, 'm1', session({ frames }), { ...noop, onOpenSpawnedChild: vi.fn(), onOpenSpawnedPane: vi.fn() });
  const links = [...root.querySelectorAll(`[data-open-spawned-child="${id}"]`)] as HTMLElement[];
  expect(links).toHaveLength(2);
  for (const link of links) {
    expect(link.textContent).toBe(`Open ${id}`);
    expect(link.classList.contains('spawn-child-link')).toBe(true);
  }
  const rule = cssRule('.spawn-child-link');
  expect(rule).toContain('overflow-wrap:anywhere');
  expect(rule).toContain('max-width:100%');
  expect(rule).not.toMatch(/min-height:(?!44px)/);
});

// ---------- what a card that can no longer be answered says ----------
//
// The sentence a closed card carries is chosen from a record further down the
// same trace, so the tail is the only place it can be asserted end to end: a
// card built with a hand-made context proves the sentence exists, and proves
// nothing about whether the outcome ever reaches it. Every test below renders
// a request and its resolution as two ordinary trace frames, exactly as a
// resident emits them.

function approvalRequest(seq: number, requestId: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json',
           body: { type: 'tunel', subtype: 'approval_request', request_id: requestId,
                   tool_name: 'Bash', display_name: 'Bash', description: null, reason: null,
                   card: { card: 'permission', input: { command: 'echo hi' } }, suggestions: [] } };
}

function approvalResolved(seq: number, requestId: string, outcome: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json',
           body: { type: 'tunel', subtype: 'approval_resolved', request_id: requestId, outcome } };
}

/** The last card drawn for a request, and what it says about why there is
 *  nothing to tap. Last rather than first because a request re-emitted after
 *  its outcome draws a second card for the same id. */
function lastCard(root: HTMLElement, requestId: string): HTMLElement {
  const cards = root.querySelectorAll(`[data-approval="${requestId}"]`);
  return cards[cards.length - 1] as HTMLElement;
}

const closedSentence = (root: HTMLElement, requestId: string): string =>
  lastCard(root, requestId).querySelector('[data-approval-closed]')!.textContent!;

function renderResolved(outcome: string): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({
    frames: [approvalRequest(1, 'r1'), approvalResolved(2, 'r1', outcome)],
  }), noop);
  return root;
}

// The resident took the question back, so nobody answered anything and nobody
// missed anything. Telling the operator it "was already answered" credits them
// with a decision they never made and hides the fact that the question is gone.
test('a question the resident withdrew does not read as answered', () => {
  expect(closedSentence(renderResolved('withdrawn'), 'r1')).toBe(
    'Withdrawn before anyone answered.',
  );
});

// The other untruth: an expiry is the one outcome that is about the operator's
// own attention, and it has to say what the model was told — away, not refused
// — because a model that reads one for the other retries what it was told not
// to do.
test('a request that expired says so, and says the model was told nobody was there', () => {
  expect(closedSentence(renderResolved('expired'), 'r1')).toBe(
    'Expired — the model was told you were away.',
  );
});

// The three the operator did decide name what they actually did. "Already answered" under an Allow is the same
// class of small lie as the two above, and costs a table row to fix.
test('a decided request names the decision that was made', () => {
  expect(closedSentence(renderResolved('allowed'), 'r1'))
    .toBe('Allowed.');
  expect(closedSentence(renderResolved('declined'), 'r1'))
    .toBe('Declined.');
  expect(closedSentence(renderResolved('answered'), 'r1'))
    .toBe('Answered.');
});

// This round changes what a closed card *says*, never whether it can be
// tapped. A withdrawn card is still a card with an outcome recorded against
// it, and offering Allow on it would send a decision for a request the control
// plane has already forgotten.
test('a withdrawn card still offers nothing to tap', () => {
  const root = renderResolved('withdrawn');
  const card = lastCard(root, 'r1');
  expect(card.querySelector('[data-approve]')).toBeNull();
  expect(card.querySelector('[data-deny]')).toBeNull();
  expect(card.querySelectorAll('button').length).toBe(0);
});

// The path `DrawnTail`'s comment names, and the reason the outcome is carried
// across a splice rather than left empty: `TraceCache.append` dedups by
// sequence, so a request re-emitted at a *new* sequence after its outcome is a
// new frame and appends. The card that arrives is a card for a request that is
// already settled, and it has to say so.
test('a request re-emitted after its outcome draws the outcome, not buttons', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [approvalRequest(1, 'r1'), approvalResolved(2, 'r1', 'withdrawn')];
  renderSession(root, 'm1', session({ frames: held }), noop);

  // The same frame objects with one more on the end, which is what the cache
  // hands the view — so this goes down the splice path, where the outcome is
  // carried rather than recomputed.
  renderSession(root, 'm1', session({ frames: [...held, approvalRequest(3, 'r1')] }), noop);

  const card = lastCard(root, 'r1');
  expect(card.getAttribute('data-key')).toBe('3:0');
  expect(card.querySelectorAll('button').length).toBe(0);
  expect(closedSentence(root, 'r1')).toBe('Withdrawn before anyone answered.');
});

// ---------- what the operator has typed, when every row is rebuilt ----------
//
// A question with no options is answered by typing into it, and what is typed
// lives nowhere but that input's own `value` until Send is tapped. Pasting a
// token takes a moment, and anything arriving in that moment that redraws
// every row takes the token with it.

/** A Codex `requestUserInput`: a question that wants words, with nothing to
 *  tap. `options: []` is what makes the card draw a field. */
function openQuestionRequest(seq: number, requestId: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json',
           body: { type: 'tunel', subtype: 'approval_request', request_id: requestId,
                   tool_name: 'requestUserInput', display_name: 'Question',
                   description: null, reason: null,
                   card: { card: 'question',
                           questions: [{ header: 'Release', question: 'Paste the deploy token',
                                         multi_select: false, is_secret: false, options: [] }] },
                   suggestions: [] } };
}

const answerField = (root: HTMLElement, requestId: string, qi: number): HTMLInputElement =>
  root.querySelector(`[data-approval="${requestId}"] [data-answer-text="${qi}"]`) as HTMLInputElement;

/** Types the way a person does: the card listens on `input`, and setting
 *  `.value` alone fires nothing. */
function typeInto(field: HTMLInputElement, text: string): void {
  field.value = text;
  field.dispatchEvent(new Event('input', { bubbles: true }));
}

// The trigger is a **trace record**, not a heartbeat: a heartbeat does not
// reach the view at all (`frameAffectsView`), so a test built on one would
// pass with the rescue deleted. Not every trace record redraws either — an
// ordinary one appends its row and leaves this card alone, which is the test
// below — so the record used here is an outcome for a *different* request,
// which `spliceRows` refuses by design because a resolution closes a card
// further up the tail it never revisits. Two cards open at once and one of
// them answered is an ordinary minute on this screen.
test('a pasted answer survives a record that draws the tail in full', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  noop.onApproval.mockClear();
  const held = [approvalRequest(1, 'r-perm'), openQuestionRequest(2, 'r-ask')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const field = answerField(root, 'r-ask', 0);
  typeInto(field, 'sk-live-8f3c2a');

  renderSession(root, 'm1', session({ frames: [...held, approvalResolved(3, 'r-perm', 'allowed')] }), noop);

  // The card really was rebuilt: a different node stands where the operator
  // was typing. Without this the test would pass on a render that never
  // reached the path it is about.
  const after = answerField(root, 'r-ask', 0);
  expect(after).not.toBe(field);
  expect(after.value).toBe('sk-live-8f3c2a');
  // And it is an answer rather than characters sitting in a box: Send is
  // offered on it, and sends what was typed.
  const send = root.querySelector('[data-approval="r-ask"] [data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(false);
  send.click();
  expect(noop.onApproval).toHaveBeenCalledWith('m1', 'r-ask', { decision: 'answer', reply: 'sk-live-8f3c2a' });
});

// The other path, and the reason the rescue above is deliberately absent from
// it: an ordinary record appends its row and touches nothing else, so the
// field the operator is typing into is the *same node* afterwards and keeps
// its own value without anything carrying it. Asserted so the rescue is known
// to be doing its work on the path that needs it and none on the path that
// does not — a rescue that also ran here would be reading state back off rows
// nothing rebuilt.
test('an ordinary record arriving leaves the field being typed into untouched', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  noop.onApproval.mockClear();
  const held = [openQuestionRequest(1, 'r-ask')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const field = answerField(root, 'r-ask', 0);
  typeInto(field, 'sk-live-8f3c2a');

  renderSession(root, 'm1', session({ frames: [...held, trace(2, 'still working')] }), noop);

  expect(root.textContent).toContain('still working');
  expect(answerField(root, 'r-ask', 0)).toBe(field);
  expect(field.value).toBe('sk-live-8f3c2a');
});

/** One question offering options and one wanting words — the shape that has
 *  both things a rebuild can destroy on a single card. */
function mixedQuestionRequest(seq: number, requestId: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json',
           body: { type: 'tunel', subtype: 'approval_request', request_id: requestId,
                   tool_name: 'requestUserInput', display_name: 'Question',
                   description: null, reason: null,
                   card: { card: 'question', questions: [
                     { header: 'Deploy', question: 'Ship the binaries?', multi_select: false,
                       is_secret: false, options: [{ label: 'Yes' }, { label: 'No' }] },
                     { header: 'Why', question: 'Anything the log should say?',
                       multi_select: false, is_secret: false, options: [] },
                   ] },
                   suggestions: [] } };
}

/** Three questions, every one of them with options — the shape that has no
 *  per-question field anywhere on it, and therefore exactly one box: the
 *  card-level note at the bottom. */
function threeQuestionRequest(seq: number, requestId: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json',
           body: { type: 'tunel', subtype: 'approval_request', request_id: requestId,
                   tool_name: 'requestUserInput', display_name: 'Question',
                   description: null, reason: null,
                   card: { card: 'question', questions: [
                     { header: 'Store', question: 'Which database?', multi_select: false,
                       is_secret: false, options: [{ label: 'Postgres' }, { label: 'SQLite' }] },
                     { header: 'Timing', question: 'Migrate now?', multi_select: false,
                       is_secret: false, options: [{ label: 'Yes' }, { label: 'Later' }] },
                     { header: 'Pool', question: 'Connection pooling?', multi_select: false,
                       is_secret: false, options: [{ label: 'On' }, { label: 'Off' }] },
                   ] },
                   suggestions: [] } };
}

const noteField = (root: HTMLElement, requestId: string): HTMLInputElement =>
  root.querySelector(`[data-approval="${requestId}"] input[data-answer-note]`) as HTMLInputElement;

// The note box is the fourth thing a rebuild destroys, and the trigger is the
// same one the two tests above use for the same reason: a heartbeat never
// reaches the view, and an ordinary trace record is spliced in as a new row and
// leaves every card alone. Only a record the splice path *refuses* — an outcome
// for a different request — redraws the cards, and two cards open at once with
// one of them answered is an ordinary minute on this screen.
//
// It has to be tested here and not beside the card's own unit tests: those call
// the view function with hand-made arguments and cannot drive a rebuild at all,
// so a rescue tested only there passes with itself deleted.
test('a note written on a multi-question card survives a record that draws the tail in full', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  noop.onApproval.mockClear();
  const held = [approvalRequest(1, 'r-perm'), threeQuestionRequest(2, 'r-three')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  (root.querySelector('[data-approval="r-three"] [data-option-key="0:Postgres"]') as HTMLButtonElement).click();
  const box = noteField(root, 'r-three');
  typeInto(box, 'after the freeze, not before');

  renderSession(root, 'm1', session({ frames: [...held, approvalResolved(3, 'r-perm', 'allowed')] }), noop);

  // The card really was rebuilt: a different node stands where the operator was
  // writing. Without this the test would pass on a render that never reached
  // the path it is about.
  const after = noteField(root, 'r-three');
  expect(after).not.toBe(box);
  expect(after.value).toBe('after the freeze, not before');
  // And it is a note rather than characters sitting in a box: it leaves in its
  // own field, beside the choice that also survived, and not inside the reply.
  (root.querySelector('[data-approval="r-three"] [data-answer]') as HTMLButtonElement).click();
  expect(noop.onApproval).toHaveBeenCalledWith('m1', 'r-three', {
    decision: 'answer', reply: 'Postgres', note: 'after the freeze, not before',
  });
});

// The other path, and the reason the rescue above is deliberately absent from
// it: an ordinary record appends its row and touches nothing else, so the box
// is the same node afterwards and keeps its own value with nothing carrying it.
// A rescue that also ran here would be reading state back off rows nothing
// rebuilt.
test('an ordinary record arriving leaves the note box being written in untouched', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [threeQuestionRequest(1, 'r-three')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const box = noteField(root, 'r-three');
  typeInto(box, 'after the freeze');

  renderSession(root, 'm1', session({ frames: [...held, trace(2, 'still working')] }), noop);

  expect(root.textContent).toContain('still working');
  expect(noteField(root, 'r-three')).toBe(box);
  expect(box.value).toBe('after the freeze');
});

// The two rescues are separate maps read back off separate attributes, so a
// card carrying both is where they can be shown not to have displaced each
// other. One rebuild, one card, both halves of the answer still there — and
// the answer that leaves is the whole of what the operator gave.
test('a tap and typed words both survive one rebuild, on one card', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  noop.onApproval.mockClear();
  const held = [approvalRequest(1, 'r-perm'), mixedQuestionRequest(2, 'r-mix')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  (root.querySelector('[data-approval="r-mix"] [data-option-key="0:Yes"]') as HTMLButtonElement).click();
  typeInto(answerField(root, 'r-mix', 1), 'closes the advisory, no API change');

  renderSession(root, 'm1', session({ frames: [...held, approvalResolved(3, 'r-perm', 'allowed')] }), noop);

  const card = lastCard(root, 'r-mix');
  expect(card.querySelector('[data-option-key="0:Yes"]')!.getAttribute('aria-pressed')).toBe('true');
  expect(card.querySelector('[data-option-key="0:No"]')!.getAttribute('aria-pressed')).toBe('false');
  expect((card.querySelector('[data-answer-text="1"]') as HTMLInputElement).value)
    .toBe('closes the advisory, no API change');
  (card.querySelector('[data-answer]') as HTMLButtonElement).click();
  expect(noop.onApproval).toHaveBeenCalledWith('m1', 'r-mix', {
    decision: 'answer', reply: 'Yes, closes the advisory, no API change',
  });
});

// ---------- why the tail was drawn in full ----------
//
// A rebuild replaces every row, and until it said why, a test that found a
// node it expected to survive could report only that two identical-looking
// divs are different objects. Several unrelated changes reach the same
// rebuild, and after the fact nothing distinguished them — which cost one
// investigation of an intermittent failure that could not be told apart from
// two other candidates.
//
// Every reason is driven here through `renderSession` rather than by calling
// the comparison directly, so each case is a change a session can actually
// undergo and not a hand-made signature.

/** A session drawn: the root it was rendered into, and the tail node the
 *  reason is recorded on. Both, because a second render needs the root and
 *  every assertion needs the tail — and a tail that stopped being the node the
 *  root holds is itself a failure worth seeing. */
interface Drawn { root: HTMLElement; tail: HTMLElement }

function opened(state: SessionState, h: Handlers = noop, now?: number): Drawn {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', state, h, now);
  return { root, tail: root.querySelector('.trace-tail') as HTMLElement };
}

/** The session drawn again, with only the named input moved. A second call
 *  rather than a mutation because the app hands the view a fresh state object
 *  per render, and the tail compares the two. */
function again(s: Drawn, state: SessionState, h: Handlers = noop, now?: number): HTMLElement {
  renderSession(s.root, 'm1', state, h, now);
  return s.tail;
}

const stoppedAtT0 = 1_700_000_000_000;

/** One fixture per reason, keyed by the reason it has to produce. A `Record`
 *  over the union rather than a list of tests: a reason added to
 *  `TailRebuildReason` with no case here does not compile, so the closed set
 *  cannot grow a member that nothing drives and nothing checks. */
const REBUILD_CASES: Record<TailRebuildReason, () => HTMLElement> = {
  // Nothing was drawn against this tail node — a session just opened, or a
  // shell `renderSession` decided to build fresh.
  'first-draw': () => opened(session({ frames: [trace(1, 'first')] })).tail,
  // A session whose trace was empty when it was opened, saying its first word.
  'first-record': () => {
    const s = opened(session({ frames: [] }));
    return again(s, session({ frames: [trace(1, 'first')] }));
  },
  // Every record gone: a forget, or a channel dropped from the cache.
  'no-records': () => {
    const s = opened(session({ frames: [trace(1, 'first')] }));
    return again(s, session({ frames: [] }));
  },
  // The oldest record wanted is not one of the records drawn — a different
  // object carrying the same sequence, or a trace replaced wholesale.
  'records-replaced': () => {
    const s = opened(session({ frames: [trace(1, 'first')] }));
    return again(s, session({ frames: [trace(1, 'first'), trace(2, 'second')] }));
  },
  // Fewer records than are already on screen, with the oldest still among
  // them: nothing a splice can express, since it only drops from the front.
  'records-shrank': () => {
    const held = [trace(1, 'first'), trace(2, 'second'), trace(3, 'third')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: [held[0]!, held[1]!] }));
  },
  // A record backfilled into the middle: the rows on screen are no longer the
  // rows wanted, in the order they were drawn.
  'records-diverged': () => {
    const held = [trace(1, 'first'), trace(2, 'second'), trace(3, 'third')];
    const s = opened(session({ frames: held }));
    return again(s, session({
      frames: [held[0]!, trace(2, 'second again'), held[2]!, trace(4, 'fourth')],
    }));
  },
  // The gap marker leads the tail, so one opening or closing moves every row.
  gap: () => {
    const held = [trace(1, 'first')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: held, gap: { count: 12 } }));
  },
  // Read by every approval card in the tail, to decide whether it can still
  // be answered and what to say when it cannot.
  'state-word': () => {
    const held = [trace(1, 'first')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: held, stateWord: 'handed-off' }));
  },
  // What the server said about a decision this device sent, which the card it
  // belongs to draws.
  approvals: () => {
    const held = [approvalRequest(1, 'r1')];
    const s = opened(session({ frames: held }));
    return again(s, session({
      frames: held,
      approvals: new Map([['r1', { requestId: 'r1', state: 'acknowledged' as const, result: 'resolved' }]]),
    }));
  },
  // The undelivered-message row, which closes the tail below every record.
  chat: () => {
    const held = [trace(1, 'first')];
    const s = opened(session({ frames: held }));
    return again(s, session({
      frames: held, chat: { nonce: 'n1', text: 'never arrived', reason: 'no shim' },
    }));
  },
  // The one row that goes stale with nothing arriving to say so: the
  // stopped-here line is written from the render's own clock.
  divider: () => {
    const held = [{ ...trace(1, 'first'), ts: stoppedAtT0 }];
    const settled = (): SessionState => session({ mode: 'stopped', stateWord: 'stopped', frames: held });
    const s = opened(settled(), noop, stoppedAtT0 + 1_000);
    return again(s, settled(), noop, stoppedAtT0 + 90_000);
  },
  // Which harness's records these rows were read with — a freshly launched
  // session draws its first records before its activity-map row arrives.
  // A native child's receipts are drawn only once its row says it is one;
  // the frames arrive before the activity map and must be redrawn then.
  'native-child': () => {
    const held = [{ ...trace(1, 'first'), body: {
      event_id: 'r-1', folds_fallback: false, diagnostic: null,
      raw: { method: 'item/completed', params: { threadId: 'child', item: { id: 'i', type: 'agentMessage', text: 'child words' } } },
    } }];
    const s = opened(session({ frames: held, harness: 'codex' }));
    return again(s, session({ frames: held, harness: 'codex', native: {
      nativeGeneration: 1, executionScope: 'owner-unit', cooperativeCancelMeasured: false,
      controls: { directInput: false, cancellation: 'disabled', retire: false,
        contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
      owner: null,
    } }));
  },
  harness: () => {
    const held = [trace(1, 'first')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: held, harness: 'codex' }));
  },
  // The two Conversation switches: each changes rows already drawn.
  'format-messages': () => {
    const held = [trace(1, 'first')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: held, display: { formatMessages: false, thinkingAnimation: true } }));
  },
  'thinking-animation': () => {
    const held = [trace(1, 'first')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: held, display: { formatMessages: true, thinkingAnimation: false } }));
  },
  // A later typed projection stage updates delivery truth without replacing
  // the stored frame; the tail must redraw the coordinator row.
  // A typed link to a child is named for that child, and the child's row — the
  // source of its name — usually lands after the record that links to it.
  'child-names': () => {
    const delegation = {
      ...trace(1, 'delegated'),
      body: { type: 'tunel', subtype: 'native_delegation', item_id: 'd-1', thread_ids: [], child_ids: ['child-1'], raw: {} },
    };
    const s = opened(session({ frames: [delegation] }));
    return again(s, session({ frames: [delegation], allModels: [{
      id: 'child-1', name: 'Counter', state: 'running', last_activity: 1, harness: 'codex',
      workspace_id: 'ws', workspace_label: 'repo', parent_id: 'm1', origin: 'tunel-spawned',
      capabilities: { coordinator: false }, execution_kind: 'independent',
      execution_owner_id: 'child-1', authority_owner_id: 'child-1', execution_scope: 'owner-unit',
      native_capabilities: {
        direct_input: false, cooperative_cancel: false, context_usage: false,
        model_selection: false, compaction: false, file_root: false,
      },
    }] }));
  },
  'coordinator-projection': () => {
    const message = {
      ...trace(1, 'Review the change.'),
      body: {
        type: 'tunel', subtype: 'coordinator_message', message_id: 'message-1',
        projection_id: 'projection-1', participant_id: 'resident-1', exchange_id: 'exchange-1',
        sender_id: 'coordinator-1', sender_name: 'Ada', recipient_id: 'resident-1', recipient_name: 'Reviewer',
        direction: 'coordinator-to-resident', timestamp_ms: stoppedAtT0,
        text: 'Review the change.', stage: 'transport-accepted',
        coordinator_origin: { version: 1, coordinator_id: 'coordinator-1', coordinator_name: 'Ada' },
      },
    };
    const s = opened(session({ frames: [message] }));
    return again(s, session({ frames: [message], coordinatorMessages: new Map([['message-1', {
      messageId: 'message-1', projectionId: 'projection-1', participantId: 'resident-1',
      exchangeId: 'exchange-1', senderId: 'coordinator-1', senderName: 'Ada',
      recipientId: 'resident-1', recipientName: 'Reviewer', direction: 'coordinator-to-resident',
      timestampMs: stoppedAtT0, text: 'Review the change.', stage: 'harness-accepted',
      coordinatorOrigin: { coordinatorId: 'coordinator-1', coordinatorName: 'Ada' },
    }]]) as never }));
  },
  // The session the rows belong to. `renderSession` builds a fresh shell for a
  // different model, so this reaches the tail only through a direct refresh —
  // which is what keeps it a named arm rather than a case nobody can reach.
  'model-id': () => {
    const root = document.createElement('div');
    document.body.appendChild(root);
    const state = session({ frames: [trace(1, 'first')] });
    renderSession(root, 'm1', state, noop);
    refreshTail(root.firstElementChild as HTMLElement, 'm2', state, noop, false, Date.now());
    return root.querySelector('.trace-tail') as HTMLElement;
  },
  // Every row's own handlers, which each row closes over as it is built.
  handlers: () => {
    const held = [trace(1, 'first')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: held }), { ...noop });
  },
  // The ring evicts the first stored stage of a message whose later stage is
  // still held: its one row moves down to where that later record sits.
  'message-row-moved': () => {
    const held = [coordinatorFrame(1, 'message-1', 'pending'), trace(2, 'between'),
      coordinatorFrame(3, 'message-1', 'transport-accepted')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: [held[1]!, held[2]!, trace(4, 'after')] }));
  },
  // An outcome closes a card further up a tail the splice path never
  // revisits, so `spliceRows` refuses it having touched nothing.
  'approval-outcome': () => {
    const held = [approvalRequest(1, 'r1')];
    const s = opened(session({ frames: held }));
    return again(s, session({ frames: [...held, approvalResolved(2, 'r1', 'allowed')] }));
  },
};

for (const [reason, drive] of Object.entries(REBUILD_CASES)) {
  test(`a tail drawn in full because ${reason} records that reason`, () => {
    const tail = drive();
    // The reason lives on the tail node, which the rebuild it describes does
    // not replace — `replaceChildren()` empties this node rather than
    // swapping it — so it is still readable after the rows it explains are
    // gone.
    expect(tail.getAttribute('data-tail-rebuild')).toBe(reason);
    // Exactly one rebuild in every case but the first draw, which is a first
    // draw and not a rebuild: it destroyed nothing, so it counts nothing.
    expect(tail.getAttribute('data-tail-rebuilds')).toBe(reason === 'first-draw' ? '0' : '1');
  });
}

// The count is what turns the reason from a claim about some earlier moment
// into a claim about a particular window: a caller that reads it either side
// of an event knows whether a rebuild happened in between, and therefore
// whether the reason belongs to that event.
//
// It counts rebuilds and not draws, so a tail nothing has rebuilt reads zero.
// Counting the first draw would make `1` mean either one rebuild or none, and
// a reader either side of a window would have to know which — an ambiguity
// that cost a detour on the one live capture this instrumentation has.
test('a spliced record and an unchanged render leave the rebuild count alone', () => {
  const held = [trace(1, 'first')];
  const s = opened(session({ frames: held }));
  const { tail } = s;
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('0');
  expect(tail.getAttribute('data-tail-rebuild')).toBe('first-draw');

  // Nothing moved.
  again(s, session({ frames: held }));
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('0');

  // A record arriving, which is spliced in.
  again(s, session({ frames: [...held, trace(2, 'second')] }));
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('0');
  expect(tail.getAttribute('data-tail-rebuild')).toBe('first-draw');

  // And a real rebuild, which moves both.
  again(s, session({ frames: [...held, trace(2, 'second')], stateWord: 'handed-off' }));
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('1');
  expect(tail.getAttribute('data-tail-rebuild')).toBe('state-word');

  // And a second, so the count is a count and not a flag.
  again(s, session({ frames: [...held, trace(2, 'second')], stateWord: 'stopped' }));
  expect(tail.getAttribute('data-tail-rebuilds')).toBe('2');
});

// The parent never draws a child's peer-turn receipt — not from its own
// channel, where the control plane never writes one, and not from the child's
// channel either. Only a native child's own pane draws it.
test('a peer-turn receipt draws in the native child pane and nowhere in a parent conversation', () => {
  const receipt = (channel: string): Frame => ({
    v: 1, channel, seq: 1, ts: 1, type: 'trace', content_type: 'application/json',
    body: {
      event_id: 'peer-1', folds_fallback: false, diagnostic: null,
      raw: { method: 'native/claude-peer-turn', params: {
        sessionId: 's', agentId: 'a11', noticeUuid: 'meta-1',
        notice: { type: 'user', uuid: 'meta-1', isMeta: true, isSidechain: false, origin: { kind: 'peer', from: 'a11', body: '1' },
          message: { role: 'user', content: 'Another Claude session sent a message:\n<agent-message from="a11">\n1\n</agent-message>' } },
        item: { type: 'assistant', uuid: 'owner-reply-1', isSidechain: false,
          message: { role: 'assistant', content: [{ type: 'text', text: 'routed peer reply' }] } },
      } },
    },
  });
  const native = {
    nativeGeneration: 1, executionScope: 'owner-unit', cooperativeCancelMeasured: false,
    controls: { directInput: false, cancellation: 'disabled' as const, retire: false,
      contextUsage: false, modelSelection: false, compaction: false, fileRoot: false },
    owner: null,
  };
  const parent = document.createElement('div');
  renderSession(parent, 'm1', session({ frames: [receipt('trace/m1')] }), noop);
  expect(parent.querySelector('.trace-tail')?.textContent).not.toContain('routed peer reply');
  const child = document.createElement('div');
  renderSession(child, 'm1', session({ frames: [receipt('trace/m1')], native }), noop);
  expect(child.querySelector('[data-native-peer-turn="owner-reply-1"]')).not.toBeNull();
  expect(child.querySelector('.trace-tail')?.textContent).toContain('routed peer reply');
  expect(child.querySelector('.trace-tail [data-raw]'), 'not a raw diagnostic row').toBeNull();
});

// ---------- the repeated final message ----------
//
// Claude ends every turn with a `result` record whose text is, almost always,
// the assistant's last message again. Drawn, the same words appear twice in a
// row. The tail hides the `result` when it repeats the nearest assistant text
// since the turn began; anything else about it still draws.

function record(seq: number, body: Record<string, unknown>): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace', content_type: 'application/json', body };
}
const said = (seq: number, text: string) =>
  record(seq, { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text }] } });
const finished = (seq: number, result: string, subtype = 'success') =>
  record(seq, { type: 'result', subtype, result, duration_ms: 1200 });
const typed = (seq: number, text: string) =>
  record(seq, { type: 'user', tunel_origin: 'operator', message: { role: 'user', content: text } });

function drawTail(frames: Frame[], root = document.createElement('div')): HTMLElement {
  if (!root.isConnected) document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames }), noop);
  return root;
}

test('a result repeating the last assistant message draws nothing', () => {
  const root = drawTail([typed(1, 'fix it'), said(2, 'Done. It fits.'), finished(3, '  Done. It fits.\n')]);
  expect(root.querySelector('[data-result]')).toBeNull();
  expect(root.textContent?.match(/Done\. It fits\./g)).toHaveLength(1);
});

test('a result with different words, or one that is not a success, still draws', () => {
  const different = drawTail([said(1, 'Done.'), finished(2, 'Done, and tested.')]);
  expect(different.querySelector('[data-result]')?.textContent).toContain('Done, and tested.');
  const failed = drawTail([said(1, 'Done.'), finished(2, 'Done.', 'error_max_turns')]);
  expect(failed.querySelector('[data-result]')?.textContent).toContain('error_max_turns: Done.');
});

test('the look-back stops at the operator\'s message: an earlier turn\'s words do not hide this one', () => {
  const root = drawTail([said(1, 'Same words.'), typed(2, 'again'), finished(3, 'Same words.')]);
  expect(root.querySelector('[data-result]')).not.toBeNull();
});

test('a result arriving live after its message is hidden on the splice path too', () => {
  const root = document.createElement('div');
  const held = [said(1, 'All done.')];
  drawTail(held, root);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const first = tail.firstElementChild;
  drawTail([...held, finished(2, 'All done.')], root);
  // Spliced, not rebuilt: the row already on screen is the same node.
  expect(tail.firstElementChild).toBe(first);
  expect(root.querySelector('[data-result]')).toBeNull();
});

test('a history page that starts at the result draws it, then hides it once the earlier page lands', () => {
  const root = document.createElement('div');
  const result = finished(5, 'Here is the summary.');
  drawTail([result], root);
  // Nothing before it is held yet, so there is nothing it could be repeating.
  expect(root.querySelector('[data-result]')?.textContent).toContain('Here is the summary.');
  drawTail([typed(3, 'summarise'), said(4, 'Here is the summary.'), result], root);
  expect(root.querySelector('[data-result]')).toBeNull();
});

// The control plane stores a record for each delivery stage a coordinator
// message reaches, all under one message id, and the conversation drew one row
// per record: the sender read each message three times. One message is one
// row, at its first record held, saying the latest stage.
const messageRows = (tail: HTMLElement, id: string) =>
  Array.from(tail.querySelectorAll(`[data-coordinator-message="${id}"]`));
const deliveryLine = (row: Element | undefined) => row?.querySelector('.coordinator-delivery')?.textContent;

test('a full draw shows a message once, at its first record, with its latest stage', () => {
  for (const direction of ['coordinator-to-resident', 'resident-to-coordinator']) {
    const { tail } = opened(session({ frames: [
      coordinatorFrame(1, 'message-1', 'pending', direction), trace(2, 'between'),
      coordinatorFrame(3, 'message-1', 'transport-accepted', direction),
      coordinatorFrame(4, 'message-1', 'delivered', direction),
    ] }));
    const rows = messageRows(tail, 'message-1');
    expect(rows, direction).toHaveLength(1);
    expect(rows[0]!.getAttribute('data-coordinator-stage')).toBe('delivered');
    expect(deliveryLine(rows[0])).toBe('Delivered');
    // At the first record's place: above the record that came between.
    const lines = Array.from(tail.querySelectorAll('[data-key]'));
    expect(lines.indexOf(rows[0]!)).toBeLessThan(lines.findIndex((n) => n.textContent?.includes('between')));
  }
});

test('an older stage stored after a final one does not move the row backwards', () => {
  const { tail } = opened(session({ frames: [
    coordinatorFrame(1, 'message-1', 'harness-accepted'), coordinatorFrame(2, 'message-1', 'transport-accepted'),
  ] }));
  expect(messageRows(tail, 'message-1')).toHaveLength(1);
  expect(deliveryLine(messageRows(tail, 'message-1')[0])).toBe('Received');
});

test('a later stage arriving live adds no row and moves the label of the row on screen', () => {
  const held = [coordinatorFrame(1, 'message-1', 'pending'), trace(2, 'between')];
  const s = opened(session({ frames: held }));
  const before = Array.from(s.tail.children);
  expect(deliveryLine(messageRows(s.tail, 'message-1')[0])).toBe('Waiting to send');

  const sent = [...held, coordinatorFrame(3, 'message-1', 'transport-accepted')];
  again(s, session({ frames: sent }));
  // Spliced, not redrawn: every node is the one drawn first.
  expect(s.tail.getAttribute('data-tail-rebuilds')).toBe('0');
  expect(Array.from(s.tail.children)).toEqual(before);
  before.forEach((n, i) => expect(s.tail.children[i]).toBe(n));
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  expect(deliveryLine(messageRows(s.tail, 'message-1')[0])).toBe('Sent');

  again(s, session({ frames: [...sent, coordinatorFrame(4, 'message-1', 'delivered'), trace(5, 'after')] }));
  expect(s.tail.getAttribute('data-tail-rebuilds')).toBe('0');
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  expect(messageRows(s.tail, 'message-1')[0]).toBe(before[0]);
  expect(deliveryLine(messageRows(s.tail, 'message-1')[0])).toBe('Delivered');
  expect(s.tail.lastElementChild?.textContent).toContain('after');
});

test('several stages of a new message arriving together draw one row', () => {
  const held = [trace(1, 'before')];
  const s = opened(session({ frames: held }));
  again(s, session({ frames: [...held, coordinatorFrame(2, 'message-1', 'pending', 'resident-to-coordinator'),
    coordinatorFrame(3, 'message-1', 'transport-accepted', 'resident-to-coordinator'),
    coordinatorFrame(4, 'message-1', 'harness-accepted', 'resident-to-coordinator')] }));
  expect(s.tail.getAttribute('data-tail-rebuilds')).toBe('0');
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  expect(deliveryLine(messageRows(s.tail, 'message-1')[0])).toBe('Received');
});

test('a spliced message and a full draw of the same records agree', () => {
  const frames = [coordinatorFrame(1, 'message-1', 'pending'), trace(2, 'between'),
    coordinatorFrame(3, 'message-1', 'transport-accepted'), coordinatorFrame(4, 'message-1', 'delivered')];
  const s = opened(session({ frames: frames.slice(0, 2) }));
  again(s, session({ frames: frames.slice(0, 3) }));
  again(s, session({ frames }));
  expect(s.tail.getAttribute('data-tail-rebuilds')).toBe('0');
  const fresh = opened(session({ frames })).tail;
  expect(s.tail.innerHTML).toBe(fresh.innerHTML);
});

test('an earlier history page landing moves the one row up to the earliest record', () => {
  const later = [coordinatorFrame(5, 'message-1', 'transport-accepted'), coordinatorFrame(6, 'message-1', 'delivered')];
  const s = opened(session({ frames: later }));
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  again(s, session({ frames: [coordinatorFrame(3, 'message-1', 'pending'), trace(4, 'between'), ...later] }));
  const rows = messageRows(s.tail, 'message-1');
  expect(rows).toHaveLength(1);
  expect(rows[0]!.getAttribute('data-key')).toBe('3:0');
  expect(deliveryLine(rows[0])).toBe('Delivered');
});

test('an eviction that takes a message\'s first record redraws it at the next one', () => {
  const tail = REBUILD_CASES['message-row-moved']();
  const rows = messageRows(tail, 'message-1');
  expect(rows).toHaveLength(1);
  expect(rows[0]!.getAttribute('data-key')).toBe('3:0');
  expect(deliveryLine(rows[0])).toBe('Sent');
});

test('a message row carries no envelope', () => {
  const { tail } = opened(session({ frames: [coordinatorFrame(1, 'message-1', 'delivered')] }));
  expect(tail.querySelector('[data-coordinator-envelope]')).toBeNull();
  expect(tail.querySelector('details')).toBeNull();
  expect(tail.textContent).not.toContain('Inspect message envelope');
  expect(tail.textContent).not.toContain('message_id');
});

// ---------- what the thinking switch means (drawnItems) ----------
//
// Operator, verbatim: "change those messages to a little animation of two
// engines rotating in just above the text-box on the right. This does not
// apply to the messages that say 'thinking' but that one can actually read the
// content and see the model's thoughts, only to those that say 'unrecognised
// message' and that actually represent the model thinking."

const at = (seq: number, body: unknown, channel = 'trace/m1'): Frame =>
  ({ v: 1, channel, seq, ts: seq, type: 'trace', content_type: 'application/json', body });
const ON = { formatMessages: true, thinkingAnimation: true };
const OFF = { formatMessages: true, thinkingAnimation: false };

function drawn(state: SessionState): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', state, noop);
  return root.querySelector('.trace-tail') as HTMLElement;
}

test('animation off: a Codex reasoning item started then completed draws one unrecognised row', () => {
  const frames = [at(1, measured('codex reasoning item/started')), at(2, measured('codex reasoning item/completed'))];
  const tail = drawn(session({ harness: 'codex', frames, display: OFF }));
  expect(tail.querySelectorAll('[data-raw]')).toHaveLength(1);
  expect(tail.querySelector('[data-raw] pre')?.textContent).toBe(JSON.stringify(measured('codex reasoning item/completed')));
});

test('animation on: a Codex reasoning item draws no row', () => {
  const frames = [at(1, measured('codex reasoning item/started')), at(2, measured('codex reasoning item/completed'))];
  const tail = drawn(session({ harness: 'codex', frames, display: ON }));
  expect(tail.querySelectorAll('[data-line]')).toHaveLength(0);
});

test.each([['on', ON], ['off', OFF]] as const)('animation %s: a Claude thinking signal draws no row', (_, display) => {
  const frames = [at(1, measured('claude system/thinking_tokens')), at(2, measured('claude assistant empty thinking'))];
  const tail = drawn(session({ frames, display }));
  expect(tail.querySelectorAll('[data-line]')).toHaveLength(0);
});

test('an empty thinking block beside text leaves only the text', () => {
  const body = measured('claude assistant empty thinking');
  const message = body.message as Record<string, unknown>;
  const content = [...(message.content as unknown[]), { type: 'text', text: 'done' }];
  const tail = drawn(session({ frames: [at(1, { ...body, message: { ...message, content } })], display: OFF }));
  expect(Array.from(tail.querySelectorAll('[data-line]')).map((r) => r.textContent)).toEqual([expect.stringContaining('done')]);
});

test('an imported record holding only empty thinking draws no row', () => {
  const body = measured('claude assistant empty thinking');
  const imported = { type: 'imported', role: 'assistant', message: body.message, at: 5 };
  for (const display of [ON, OFF]) {
    expect(drawn(session({ frames: [at(1, imported)], display })).querySelectorAll('[data-line]')).toHaveLength(0);
  }
});

test('drawnItems drops a child-history wrapper whose items are all signals, and keeps one with words', () => {
  const signal = { kind: 'thinkingSignal', source: 'claude-block', raw: {} } as const;
  const said = { kind: 'text', role: 'assistant', text: 'hi' } as const;
  expect(drawnItems([{ kind: 'nativeClaudeHistory', items: [signal], source: {} }], true)).toEqual([]);
  expect(drawnItems([{ kind: 'nativePeerTurn', itemUuid: 'u', answered: 'a', items: [signal], source: {} }], false)).toEqual([]);
  expect(drawnItems([{ kind: 'nativeClaudeHistory', items: [signal, said], source: {} }], true))
    .toEqual([{ kind: 'nativeClaudeHistory', items: [said], source: {} }]);
  expect(drawnItems([{ kind: 'imported', item: signal }], false)).toEqual([]);
});

test('drawnItems: a Codex signal with no phase is drawn raw when off, as every stored one was', () => {
  const signal = { kind: 'thinkingSignal', source: 'codex-reasoning', raw: { item: { type: 'reasoning' } } } as const;
  expect(drawnItems([signal], false)).toEqual([{ kind: 'raw', text: JSON.stringify(signal.raw) }]);
  expect(drawnItems([signal], true)).toEqual([]);
});

// ---------- Format messages is part of what the tail was drawn from ----------

test('flipping only Format messages redraws every row', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames = [at(1, { type: 'assistant', message: { content: [{ type: 'text', text: '| a | b |\n|---|---|\n| 1 | 2 |' }] } })];
  renderSession(root, 'm1', session({ frames, display: ON }), noop);
  const first = root.querySelector('.tbubble') as HTMLElement;
  expect(first.querySelector('table')).not.toBeNull();
  renderSession(root, 'm1', session({ frames, display: { ...ON, formatMessages: false } }), noop);
  expect(first.isConnected).toBe(false);
  const now = root.querySelector('.tbubble') as HTMLElement;
  expect(now.querySelector('table')).toBeNull();
  expect(now.textContent).toBe('| a | b |\n|---|---|\n| 1 | 2 |');
});

test('flipping only Thinking animation redraws every row', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames = [at(1, measured('codex reasoning item/completed'))];
  renderSession(root, 'm1', session({ harness: 'codex', frames, display: ON }), noop);
  expect(root.querySelector('[data-raw]')).toBeNull();
  renderSession(root, 'm1', session({ harness: 'codex', frames, display: OFF }), noop);
  expect(root.querySelector('[data-raw]')).not.toBeNull();
});

test('drawnItems: an imported record\'s "never answered" mark survives its last item being a signal', () => {
  const said = { kind: 'text', role: 'assistant', text: 'hi' } as const;
  const signal = { kind: 'thinkingSignal', source: 'claude-block', raw: {} } as const;
  expect(drawnItems([{ kind: 'imported', item: said }, { kind: 'imported', item: signal, unanswered: true }], true))
    .toEqual([{ kind: 'imported', item: said, unanswered: true }]);
});

// On a full cache every live record pushes the oldest one off the front, and
// the marker's count goes up by one with it (`Conn.noteEvicted`). A rebuild
// for that would make each record cost the whole conversation, so the marker
// is replaced on its own and the rows are spliced as usual.
test('a record sliding a full tail with the marker counting one more touches only the marker and the ends', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(10, 'ten'), trace(11, 'eleven'), trace(12, 'twelve')];
  renderSession(root, 'm1', session({ frames: held, gap: { count: 9 } }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const kept = tail.querySelector('[data-key="11:0"]');
  const rebuilds = tail.getAttribute('data-tail-rebuilds');

  renderSession(root, 'm1', session({ frames: [...held.slice(1), trace(13, 'thirteen')], gap: { count: 10 } }), noop);

  expect(tail.querySelector('.gapmark')!.getAttribute('data-missing')).toBe('10');
  expect(tail.querySelector('.gapmark button')!.textContent).toBe('Show 10 earlier');
  expect(tail.children[0]!.className).toContain('gapmark');
  expect(tail.querySelector('[data-key="11:0"]'), 'a row still wanted is the same node').toBe(kept);
  expect(tail.querySelector('[data-key="10:0"]')).toBeNull();
  expect(root.textContent).toContain('thirteen');
  expect(tail.getAttribute('data-tail-rebuilds')).toBe(rebuilds);
});

// The patch runs with every live record on a busy session. A tap whose finger
// went down on "Load 100 more" just before a swap for a new button lands on a
// node that has left the document, and nothing happens. So the controls are
// the same nodes, and only crossing a page builds new ones.
test('the marker\'s controls are the same nodes when only the count moves', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  // The same frame objects throughout, as the cache hands them out: a fresh
  // object for the same record reads as a record replaced.
  const c = trace(302, 'c');
  const held = [trace(300, 'a'), trace(301, 'b')];
  renderSession(root, 'm1', session({ frames: held, gap: { count: 299 } }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const some = tail.querySelector('[data-expand-some]');
  const all = tail.querySelector('[data-expand-all]');
  expect(some?.textContent).toBe('Load 100 more');
  expect(all?.textContent).toBe('Load all 299');

  renderSession(root, 'm1', session({ frames: [held[1]!, c], gap: { count: 300 } }), noop);

  expect(tail.querySelector('[data-expand-some]'), 'Load 100 more is the same node').toBe(some);
  expect(tail.querySelector('[data-expand-all]'), 'Load all is the same node').toBe(all);
  expect(all?.textContent).toBe('Load all 300');
  expect(tail.querySelector('.gapmark')!.getAttribute('data-missing')).toBe('300');

  // Below a page the same: the one control keeps its node.
  renderSession(root, 'm1', session({ frames: [c], gap: { count: 40 } }), noop);
  const one = tail.querySelector('[data-expand-all]');
  expect(one?.textContent).toBe('Show 40 earlier');
  renderSession(root, 'm1', session({ frames: [c, trace(303, 'd')], gap: { count: 41 } }), noop);
  expect(tail.querySelector('[data-expand-all]')).toBe(one);
  expect(one?.textContent).toBe('Show 41 earlier');
});

test('the marker crossing a page gets the controls for its new side', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(200, 'a'), trace(201, 'b')];
  renderSession(root, 'm1', session({ frames: held, gap: { count: 100 } }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  expect(tail.querySelector('[data-expand-some]')).toBeNull();
  renderSession(root, 'm1', session({ frames: [held[1]!, trace(202, 'c')], gap: { count: 101 } }), noop);
  expect(tail.querySelector('[data-expand-some]')?.textContent).toBe('Load 100 more');
  expect(tail.querySelector('[data-expand-all]')?.textContent).toBe('Load all 101');
});
