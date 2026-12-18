// @vitest-environment jsdom
import { test, expect, vi } from 'vitest';
import { type SessionState } from '../../src/views/session.js';
import { renderSessionFixture as renderSession } from '../helpers/session-fixture.js';
import { ResidentHistoryWindow, drawnEntries, drawnItems, projectTailRows } from '../../src/views/session-tail.js';
import { UNKNOWN_QUOTE_CHARS } from '../../src/views/session-parts.js';
import { positionHistoryRows } from '../helpers/history-geometry.js';
import { measured } from '../helpers/measured.js';
import type { Handlers } from '../../src/views/types.js';
import type { HistoryPage } from '../../src/connection/conn.js';
import type { Frame } from '../../src/wire.js';
import {
  PathMessageCache, initialPathLinks, nextCandidates, pathRequestAllowed, pathRequested, pathAnswered,
  performPathEffect, type PathLinksState,
} from '../../src/model/path-links.js';
import type { ResolvePathsAnswer } from '../../src/frame-body.js';
import { readFileSync } from 'node:fs';
import path from 'node:path';

const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
};

function trace(seq: number, text: string): Frame {
  return { v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
           content_type: 'application/json', body: { text } };
}

// Model path-link requests and apply their effects to the message cache
// as the app shell does for one resident.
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
  mode: 'running', stateWord: 'running', frames: [], stop: null, resume: null, chat: null, ...over,
});

// Mutation: omit the chat origin from a reply link open.
test('resolved_messages_upgrade_in_place_with_all_text_blocks_and_real_trace_sequences', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frame: Frame = { ...trace(17, ''), body: { type: 'assistant', message: { content: [
    { type: 'text', text: 'First `README`' }, { type: 'text', text: 'Second [ledger](ledger.md:12)' },
  ] } } };
  const paths = pathLoop('m1');
  const pathMessages = paths.cache;
  const state = session({ frames: [frame], pathMessages });
  const h = { ...noop, onOpenFile: vi.fn() };
  renderSession(root, 'm1', state, h);
  expect(root.querySelector('[data-path-link]')).toBeNull();
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const rows = [...tail.children];
  const bubbles = [...tail.querySelectorAll('.tbubble')];
  const composer = root.querySelector('[data-chat]');
  Object.defineProperties(tail, { scrollHeight: { value: 1000 }, clientHeight: { value: 300 } });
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
  expect(h.onOpenFile).toHaveBeenCalledWith('m1', 'docs/README', { kind: 'chat' });
});

test('path links follow retained frames as history moves both ways', () => {
  const root = document.createElement('div');
  const paths = pathLoop('m1');
  const frames = Array.from({ length: 5 }, (_, seq): Frame => ({
    ...trace(seq + 1, ''),
    body: { type: 'assistant', message: { content: [{ type: 'text', text: `\`file-${seq + 1}.md\`` }] } },
  }));
  const h = { ...noop, onOpenFile: vi.fn() };
  const show = (start: number) => renderSession(root, 'm1',
    session({ frames: frames.slice(start, start + 3), pathMessages: paths.cache }), h);

  show(2);
  expect(paths.next('newest')?.seqs).toEqual([3, 4, 5]);
  paths.answered('newest', { nonce: 'newest', results: [
    { path: 'file-3.md' }, { path: 'file-4.md' }, { path: 'file-5.md' },
  ] });
  show(0);
  expect([...paths.cache.messages.get('m1')!.keys()].sort()).toEqual([1, 2, 3]);
  expect(root.querySelector('[data-path-link="file-3.md"]')).not.toBeNull();
  expect(paths.next('earlier')?.seqs).toEqual([1, 2]);

  show(2);
  paths.answered('earlier', { nonce: 'earlier', results: [{ path: 'file-1.md' }, { path: 'file-2.md' }] });
  expect([...paths.cache.messages.get('m1')!.keys()].sort()).toEqual([3, 4, 5]);
  expect(paths.next('return')?.seqs).toEqual([4, 5]);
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
  const h = { ...noop, onOpenFile: vi.fn() };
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
  expect(h.onOpenFile).toHaveBeenCalledWith('m1', 'ledger.md', { kind: 'chat' });
});

test('known path messages keep their rows and resolve only the new path', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frame: Frame = { ...trace(17, ''), body: { type: 'assistant', message: { content: [{ type: 'text', text: '`README`' }] } } };
  const paths = pathLoop('m1');
  const pathMessages = paths.cache;
  const retained = trace(16, 'retained raw record');
  const state = session({ frames: [retained, frame], pathMessages });
  const h = { ...noop, onOpenFile: vi.fn() };
  renderSession(root, 'm1', state, h);
  const held = root.querySelector('[data-history-row="17:0"]');
  renderSession(root, 'm1', state, h);
  const request = paths.next('answer')!;
  expect(request.candidates).toEqual(['README']);
  paths.answered('answer', { nonce: 'answer', results: [{ path: 'README' }] });
  renderSession(root, 'm1', state, h);
  expect(root.querySelector('[data-path-link="README"]')).not.toBeNull();
  const added: Frame = { ...trace(18, ''), body: { type: 'assistant', message: { content: [{ type: 'text', text: '`new.md`' }] } } };
  renderSession(root, 'm1', { ...state, frames: [retained, frame, added] }, h);
  expect(root.querySelector('[data-history-row="17:0"]')).toBe(held);
  expect(paths.next('new')?.candidates).toEqual(['new.md']);
});

// Every stored delivery stage for a coordinator message shares its
// `message_id` in the participant's trace.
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

  renderSession(root, 'm1', session({ frames: state.frames }), noop);
  const after = Array.from(tail.children);

  expect(after.length).toBe(before.length);
  // A rebuild can produce identical markup while losing node state.
  // Check identity rather than text equality.
  after.forEach((n, i) => expect(n).toBe(before[i]));
});

// The cache deduplicates sequences, so normal renders retain each
// frame object's identity. Exercise the fallback for replaced objects:
// rebuild fully rather than assume an unchecked prefix is unchanged.
test('frames that are not the same objects are drawn in full', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')] }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.querySelectorAll('[data-history-row]'));

  renderSession(root, 'm1', session({ frames: [trace(1, 'first'), trace(2, 'second')] }), noop);
  const after = Array.from(tail.querySelectorAll('[data-history-row]'));

  expect(root.textContent).toContain('second');
  // Both append and rebuild increase row count. Only identity
  // distinguishes whether the original rows were replaced.
  expect(after[0]).not.toBe(before[0]);
});

// Append only new suffix rows. Rebuilding every existing row for each
// record makes rendering cost proportional to the entire conversation.
test('a record arriving appends its row and keeps every node above it', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(1, 'first'), trace(2, 'second'), trace(3, 'third')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.children);

  // Supply a fresh array over the same immutable frames, as the cache does.
  renderSession(root, 'm1', session({ frames: [...held, trace(4, 'fourth')] }), noop);

  expect(tail.children.length).toBe(before.length + 1);
  // Identity checks detect replacement that equal markup cannot.
  // Replacement loses expanded disclosures and in-progress taps.
  before.forEach((n, i) => expect(tail.children[i]).toBe(n));
  expect(tail.children[before.length]!.textContent).toContain('fourth');
});

// Front eviction invalidates a prefix comparison based only on count.
// The renderer must retain frames by identity and remove evicted rows
// to prevent stale content remaining above the new records.
test('an eviction from the front is drawn in full, not appended to', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [trace(1, 'first'), trace(2, 'second')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.querySelectorAll('[data-history-row]'));

  // Simulate a full ring evicting its oldest frame while two records arrive.
  renderSession(root, 'm1', session({ frames: [held[1]!, trace(3, 'third'), trace(4, 'fourth')] }), noop);

  expect(root.textContent).not.toContain('first');
  expect(root.textContent).toContain('second');
  expect(root.textContent).toContain('fourth');
  expect(tail.querySelector('[data-history-row]')).not.toBe(before[0]);
});

// The failed-delivery row is the last row of the tail. Insert new trace
// records above that row. A record below it would imply that the resident
// answered a message it never received.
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

  expect(tail.children[tail.children.length - 1]).toBe(failureRow);
  expect(tail.children[tail.children.length - 2]!.textContent).toContain('second');
});

// Late receipts retain their send nonce. Scope dismissal by status
// as well as nonce so hiding unknown delivery cannot hide a later refusal.
// Use unique nonces here because dismissals last for the page lifetime.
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
  expect(row!.querySelector('.unfold-msg')?.textContent).toBe('Not delivered. Try again.');
});

// A refusal with an empty reason still differs from unknown delivery.
// Include status in the comparison, not only message text and reason.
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
function cssRule(selector: string): string {
  const at = APP_CSS.search(new RegExp(`(^|\\n|\\})${selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}\\{`));
  expect(at, `app.css has a rule for ${selector}`).toBeGreaterThanOrEqual(0);
  const open = APP_CSS.indexOf('{', at);
  return APP_CSS.slice(open + 1, APP_CSS.indexOf('}', open)).replace(/\s+/g, '');
}

// An absent receipt does not establish nondelivery. The operator's choice
// for a send whose receipt never came is a quiet gray line below the
// conversation without a duplicate message bubble or red failure styling.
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
  expect(tail.textContent!.split('are you there')).toHaveLength(2);
  // The dismiss icon is the only icon, avoiding a leading failure cross.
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

// Identify the send with a single-line quote: collapse whitespace and
// truncate after `UNKNOWN_QUOTE_CHARS` characters with an ellipsis.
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

test('an undelivered message reads "Not delivered. …" and keeps an unknown reason behind the ▸, with the × after it', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', session({ frames: [trace(1, 'first')],
    chat: { nonce: 'red-1', text: 'are you there', reason: 'no shim' } }), noop);
  const row = root.querySelector('.trace-tail [data-chat-status="undelivered"]') as HTMLElement;
  expect(row.className).toBe('tline is-user is-undelivered');
  expect(row.getAttribute('data-role')).toBe('user');
  expect(row.querySelector('.tbubble')?.textContent).toBe('are you there');
  const mark = row.querySelector('.chat-fail') as HTMLElement;
  const parts = Array.from(mark.children);
  expect(parts.map((p) => p.tagName.toLowerCase())).toEqual(['svg', 'details', 'button']);
  expect(parts[2]!.hasAttribute('data-dismiss')).toBe(true);
  const unfolded = parts[1] as HTMLDetailsElement;
  expect(unfolded.open).toBe(false);
  expect(unfolded.querySelector('summary')?.textContent).toBe('Not delivered. Try again.');
  expect(unfolded.querySelector('[data-unfold-text]')?.textContent)
    .toBe('A message was not delivered to the resident.\n\nno shim');
  expect(cssRule('.chat-fail')).toContain('color:var(--halt)');
  expect(cssRule('.chat-fail')).toContain('color:var(--halt)');
  expect(cssRule('.tline.is-undelivered .tbubble')).toContain('dashedvar(--halt)');
});

// Until a child name arrives, links may display a native id with
// 64 unbroken hex digits. Both link variants need wrapping anywhere
// to avoid overflowing the screen.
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

// Render request and resolution trace frames together to check that
// the later outcome determines the earlier card's closed sentence.
// A row built with a supplied context cannot verify that routing.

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

// Use the last matching card because a request re-emitted after
// its outcome creates another card with the same request id.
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

// Withdrawal is the resident retracting a request without an operator
// decision. Do not describe it as answered or missed.
test('a question the resident withdrew does not read as answered', () => {
  expect(closedSentence(renderResolved('withdrawn'), 'r1')).toBe(
    'Withdrawn before anyone answered.',
  );
});

// Expiry reports operator absence to the model, not refusal.
// The card must explain which result the harness received because
// treating a decline as absence can cause a retry of a refused action.
test('a request that expired says so, and says the model was told nobody was there', () => {
  expect(closedSentence(renderResolved('expired'), 'r1')).toBe(
    'Expired. The model was told you were away.',
  );
});

// Name the actual allowed, declined or answered decision rather than
// using answered as a generic description.
test('a decided request names the decision that was made', () => {
  expect(closedSentence(renderResolved('allowed'), 'r1'))
    .toBe('Allowed.');
  expect(closedSentence(renderResolved('declined'), 'r1'))
    .toBe('Declined.');
  expect(closedSentence(renderResolved('answered'), 'r1'))
    .toBe('Answered.');
});

// Withdrawal records an outcome and removes the request. Do not offer
// Allow for a request the control plane no longer holds.
test('a withdrawn card still offers nothing to tap', () => {
  const root = renderResolved('withdrawn');
  const card = lastCard(root, 'r1');
  expect(card.querySelector('[data-approve]')).toBeNull();
  expect(card.querySelector('[data-deny]')).toBeNull();
  expect(card.querySelectorAll('button').length).toBe(0);
});

// A re-emitted request at a new sequence is not deduplicated by
// `TraceCache.append`. Carry settled outcomes across splices so
// the newly appended card cannot reopen a resolved request.
test('a request re-emitted after its outcome draws the outcome, not buttons', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const held = [approvalRequest(1, 'r1'), approvalResolved(2, 'r1', 'withdrawn')];
  renderSession(root, 'm1', session({ frames: held }), noop);

  // Keep frame identities to exercise outcome carry across the splice
  // path rather than recomputation during a full rebuild.
  renderSession(root, 'm1', session({ frames: [...held, approvalRequest(3, 'r1')] }), noop);

  const card = lastCard(root, 'r1');
  expect(card.getAttribute('data-key')).toBe('3:0');
  expect(card.querySelectorAll('button').length).toBe(0);
  expect(closedSentence(root, 'r1')).toBe('Withdrawn before anyone answered.');
});

// Unsent typed answers exist only in their input value. Pasting a token
// takes time during which unrelated records can arrive. Preserve the value
// when an unrelated change rebuilds the tail.

// An empty options list on `requestUserInput` requires a text answer field.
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

// Setting `.value` alone does not emit the card's input event.
function typeInto(field: HTMLInputElement, text: string): void {
  field.value = text;
  field.dispatchEvent(new Event('input', { bubbles: true }));
}

test('a pasted answer survives a display change that redraws the row', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  noop.onApproval.mockClear();
  const held = [approvalRequest(1, 'r-perm'), openQuestionRequest(2, 'r-ask')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  const field = answerField(root, 'r-ask', 0);
  typeInto(field, 'sk-live-8f3c2a');

  renderSession(root, 'm1', session({ frames: held, display: { formatMessages: false, thinkingAnimation: true } }), noop);

  // Require a replacement input to prove the test reached restoration
  // rather than preserving an untouched node.
  const after = answerField(root, 'r-ask', 0);
  expect(after).not.toBe(field);
  expect(after.value).toBe('sk-live-8f3c2a');
  const send = root.querySelector('[data-approval="r-ask"] [data-answer]') as HTMLButtonElement;
  expect(send.disabled).toBe(false);
  send.click();
  expect(noop.onApproval).toHaveBeenCalledWith('m1', 'r-ask', { decision: 'answer', reply: 'sk-live-8f3c2a' });
});

// Ordinary appends must retain the input node and its value without
// reading back state from unchanged rows. Keep this path distinct
// from value restoration after a full rebuild.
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

// Combine a selected option and typed answer on one card to check
// that both are retained through rebuilding.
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

// With options on every question, this fixture has only the card-level
// note field, without per-question text fields.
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

test('a note written on a multi-question card survives a display change that redraws the row', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  noop.onApproval.mockClear();
  const held = [approvalRequest(1, 'r-perm'), threeQuestionRequest(2, 'r-three')];
  renderSession(root, 'm1', session({ frames: held }), noop);
  (root.querySelector('[data-approval="r-three"] [data-option-key="0:Postgres"]') as HTMLButtonElement).click();
  const box = noteField(root, 'r-three');
  typeInto(box, 'after the freeze, not before');

  renderSession(root, 'm1', session({ frames: held, display: { formatMessages: false, thinkingAnimation: true } }), noop);

  // Require a replacement note input to prove restoration was exercised.
  const after = noteField(root, 'r-three');
  expect(after).not.toBe(box);
  expect(after.value).toBe('after the freeze, not before');
  (root.querySelector('[data-approval="r-three"] [data-answer]') as HTMLButtonElement).click();
  expect(noop.onApproval).toHaveBeenCalledWith('m1', 'r-three', {
    decision: 'answer', reply: 'Postgres', note: 'after the freeze, not before',
  });
});

// Ordinary appends must preserve the note node without reading state
// back from rows that were never replaced.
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

// Selections and text use separate restoration maps and attributes.
// Exercise both on one card in one rebuild to detect either map
// displacing the other, then submit the complete answer.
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

// Several independent changes rebuild the tail. Record and test the
// reason to distinguish identical-looking replacement-node failures.
// Drive changes through `renderSession` rather than only comparing
// hand-made signatures, so reasons correspond to reachable view changes.

// Keep root and tail references so later renders use the root while
// assertions detect replacement of the tail itself.
interface Drawn { root: HTMLElement; tail: HTMLElement }

function opened(state: SessionState, h: Handlers = noop): Drawn {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', state, h);
  return { root, tail: root.querySelector('.trace-tail') as HTMLElement };
}

// Pass a new state object as the app does on each render instead
// of mutating the previously compared state.
function again(s: Drawn, state: SessionState, h: Handlers = noop): HTMLElement {
  renderSession(s.root, 'm1', state, h);
  return s.tail;
}

// A full rebuild replaces every row node. An opened disclosure is kept by
// the row's identity in the tail, so the two failures here, carried by
// frames with the same timestamp, must not share it.
test('an opened ▸ in a failure row survives a full rebuild of the tail', () => {
  const failed = (seq: number, error: string): Frame => ({ ...trace(seq, ''), ts: 5,
    body: { type: 'tunel', subtype: 'harness_request_failed', error } });
  const frames = [failed(1, 'first refusal'), failed(2, 'second refusal')];
  const s = opened(session({ frames }));
  const before = Array.from(s.tail.querySelectorAll<HTMLDetailsElement>('details[data-failure]'));
  expect(before).toHaveLength(2);
  before[0]!.open = true;
  before[0]!.dispatchEvent(new Event('toggle'));

  again(s, session({ frames, stateWord: 'stopped' }));
  const after = Array.from(s.tail.querySelectorAll<HTMLDetailsElement>('details[data-failure]'));
  expect(after[0]).not.toBe(before[0]);
  expect(after.map((d) => d.open)).toEqual([true, false]);
});

// Only the native child's pane draws its peer-turn receipt. Parent views
// hide it even if supplied on the parent's channel, where the control
// plane never writes one.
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

// Claude results can repeat the assistant's final text. Hide a success
// result only when it repeats the nearest assistant text since the turn
// began. Keep different results and non-success subtypes visible.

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
  // Check the retained row's identity to prove this used the splice path.
  expect(tail.firstElementChild).toBe(first);
  expect(root.querySelector('[data-result]')).toBeNull();
});

test('a history page that starts at the result draws it, then hides it once the earlier page lands', () => {
  const root = document.createElement('div');
  const result = finished(5, 'Here is the summary.');
  const later = said(6, 'The next reply.');
  const before = projectTailRows('m1', session({ frames: [result, later] })).rows.at(-1)!;
  drawTail([result, later], root);
  // Without an earlier held message, there is no evidence of repetition.
  expect(root.querySelector('[data-result]')?.textContent).toContain('Here is the summary.');
  const complete = [typed(3, 'summarise'), said(4, 'Here is the summary.'), result, later];
  drawTail(complete, root);
  expect(root.querySelector('[data-result]')).toBeNull();
  expect(projectTailRows('m1', session({ frames: complete })).rows.at(-1)).toEqual(before);
});

// Delivery stages share one coordinator message id. Coalesce them
// into one row at its earliest held record, displaying the latest stage,
// rather than showing the message text once per stage.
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
    // Place the coalesced row at its first retained record, before
    // intervening conversation content.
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
  // Check every node's identity to distinguish splicing from a full redraw.
  expect(Array.from(s.tail.children)).toEqual(before);
  before.forEach((n, i) => expect(s.tail.children[i]).toBe(n));
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  expect(deliveryLine(messageRows(s.tail, 'message-1')[0])).toBe('Sent');

  again(s, session({ frames: [...sent, coordinatorFrame(4, 'message-1', 'delivered'), trace(5, 'after')] }));
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  expect(messageRows(s.tail, 'message-1')[0]).toBe(before.find((node) => node.hasAttribute('data-history-row')));
  expect(deliveryLine(messageRows(s.tail, 'message-1')[0])).toBe('Delivered');
  expect(s.tail.lastElementChild?.textContent).toContain('after');
});

test('several stages of a new message arriving together draw one row', () => {
  const held = [trace(1, 'before')];
  const s = opened(session({ frames: held }));
  again(s, session({ frames: [...held, coordinatorFrame(2, 'message-1', 'pending', 'resident-to-coordinator'),
    coordinatorFrame(3, 'message-1', 'transport-accepted', 'resident-to-coordinator'),
    coordinatorFrame(4, 'message-1', 'harness-accepted', 'resident-to-coordinator')] }));
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  expect(deliveryLine(messageRows(s.tail, 'message-1')[0])).toBe('Received');
});

test('a spliced message and a full draw of the same records agree', () => {
  const frames = [coordinatorFrame(1, 'message-1', 'pending'), trace(2, 'between'),
    coordinatorFrame(3, 'message-1', 'transport-accepted'), coordinatorFrame(4, 'message-1', 'delivered')];
  const s = opened(session({ frames: frames.slice(0, 2) }));
  again(s, session({ frames: frames.slice(0, 3) }));
  again(s, session({ frames }));
  const fresh = opened(session({ frames })).tail;
  expect(s.tail.innerHTML).toBe(fresh.innerHTML);
  const projected = projectTailRows('m1', session({ frames })).rows;
  expect(projected.find((r) => r.logicalId === 'message:message-1')?.sources)
    .toEqual([frames[0], frames[2], frames[3]].map((f) => `${f!.channel}:${f!.seq}:0`));
});

test('an earlier history page landing moves the one row up to the earliest record', () => {
  const later = [coordinatorFrame(5, 'message-1', 'transport-accepted'), coordinatorFrame(6, 'message-1', 'delivered')];
  const s = opened(session({ frames: later }));
  expect(messageRows(s.tail, 'message-1')).toHaveLength(1);
  again(s, session({ frames: [coordinatorFrame(3, 'message-1', 'pending'), trace(4, 'between'), ...later] }));
  const rows = messageRows(s.tail, 'message-1');
  expect(rows).toHaveLength(1);
  expect(rows[0]!.getAttribute('data-history-row')).toBe('5:0');
  expect(rows[0]!.nextElementSibling?.textContent).toContain('between');
  expect(deliveryLine(rows[0])).toBe('Delivered');
});

test('an eviction that takes a message\'s first record redraws it at the next one', () => {
  const frames = [coordinatorFrame(1, 'message-1', 'pending'), trace(2, 'between'),
    coordinatorFrame(3, 'message-1', 'transport-accepted')];
  const s = opened(session({ frames }));
  const tail = again(s, session({ frames: [...frames.slice(1), trace(4, 'after')] }));
  const rows = messageRows(tail, 'message-1');
  expect(rows).toHaveLength(1);
  expect(rows[0]!.getAttribute('data-history-row')).toBe('1:0');
  expect(rows[0]!.previousElementSibling?.textContent).toContain('between');
  expect(deliveryLine(rows[0])).toBe('Sent');
});

test('a message row carries no envelope', () => {
  const { tail } = opened(session({ frames: [coordinatorFrame(1, 'message-1', 'delivered')] }));
  expect(tail.querySelector('[data-coordinator-envelope]')).toBeNull();
  expect(tail.querySelector('details')).toBeNull();
  expect(tail.textContent).not.toContain('Inspect message envelope');
  expect(tail.textContent).not.toContain('message_id');
});

// Content-free thinking signals appeared as unrecognised messages. Replace them
// with two rotating gears just above the composer's right side, while keeping
// readable thinking content visible as text.
// Replace content-free thinking signals with the gears when animation
// is enabled.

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
  expect(tail.querySelector('[data-raw] [data-unfold-text]')?.textContent)
    .toContain(JSON.stringify(measured('codex reasoning item/completed'), null, 2));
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
  const frame = at(1, { ...body, message: { ...message, content } });
  for (const display of [ON, OFF]) {
    const view = session({ frames: [frame], display });
    const tail = drawn(view);
    expect(Array.from(tail.querySelectorAll('[data-line]')).map((r) => r.textContent)).toEqual([expect.stringContaining('done')]);
    expect(projectTailRows('m1', view).rows).toMatchObject([{ key: '1:1', sources: [`${frame.channel}:1:1`] }]);
  }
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
  const text = { kind: 'text', role: 'assistant', text: 'still here' } as const;
  expect(drawnEntries([signal, text], false).at(-1)).toEqual({ index: 1, item: text });
  expect(drawnEntries([signal, text], true)).toEqual([{ index: 1, item: text }]);
});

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

// A stop is said once, by the stopped record's own bubble with its time.
// Mutation: draw the old closing "stopped here" divider after the rows in
// the history window. The last-element assertion fails.
test('a stopped conversation draws one stopped record and no divider after it', () => {
  const stoppedAt = new Date(2026, 10, 27, 9, 7).getTime();
  const frames: Frame[] = [trace(1, 'first'), { ...trace(2, ''), ts: stoppedAt,
    body: { type: 'tunel', subtype: 'stopped', state_since: stoppedAt } }];
  const s = opened(session({ mode: 'stopped', stateWord: 'stopped', frames }));
  const marks = s.tail.querySelectorAll('[data-lifecycle="stopped"]');
  expect(marks).toHaveLength(1);
  expect(marks[0]!.classList.contains('record-bubble')).toBe(true);
  expect(s.tail.lastElementChild).toBe(marks[0]);
});

// The card's closed line already names the outcome, so the footnote under
// it is drawn only where it adds something.
// Mutation: skip the `resolvedRepeatsCard` filter in `projectTailRows`. The bare
// outcome's footnote is drawn and the first expectation fails. Mutation:
// make `resolvedRepeatsCard` return true always. The typed reply and the
// unsaved rule lose their footnotes. Mutation: ignore `cardShown` in
// `approvalResolvedRow`. The kept footnotes repeat the outcome and fail.
test('an outcome footnote is drawn only where the card does not already say it', () => {
  const draw = (frames: Frame[]): HTMLElement => opened(session({ frames })).tail;
  for (const outcome of ['allowed', 'declined', 'expired', 'withdrawn', 'answered']) {
    const tail = draw([approvalRequest(1, 'r1'), approvalResolved(2, 'r1', outcome)]);
    expect(tail.querySelector('[data-approval="r1"] [data-approval-closed]'), outcome).not.toBeNull();
    expect(tail.querySelector('[data-approval-resolved]'), outcome).toBeNull();
  }
  const replied: Frame = { ...approvalResolved(2, 'r1', 'answered'),
    body: { type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered', reply: 'Spaces' } };
  const reply = draw([approvalRequest(1, 'r1'), replied]).querySelector('[data-approval-resolved="r1"] .tbubble');
  expect(reply?.textContent).toBe('Spaces');
  const offering: Frame = { ...approvalRequest(1, 'r1'), body: {
    ...(approvalRequest(1, 'r1').body as Record<string, unknown>),
    suggestions: [{ type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: 'echo:*' }] }] } };
  const unsaved: Frame = { ...approvalResolved(2, 'r1', 'allowed'), body: {
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'allowed', suggestion_applied: false } };
  const ruleRow = draw([offering, unsaved]).querySelector('[data-approval-resolved="r1"]');
  expect(ruleRow?.querySelector('[data-suggestion-applied]')).not.toBeNull();
  expect(ruleRow?.querySelector('.tbubble')).toBeNull();
  // A card not loaded (still behind the gap) leaves the footnote as the only record.
  expect(draw([approvalResolved(2, 'r1', 'declined')]).querySelector('[data-approval-resolved="r1"]')).not.toBeNull();
});

function historyMessage(seq: number): Frame {
  return { ...trace(seq, ''),
    body: { type: 'assistant', message: { content: [{ type: 'text', text: `record-${seq}` }] } } };
}

// The cache can hold a hole when it is opened: records produced while the
// phone was away longer than the relay's ring, or across a daemon restart.
// Only the newest contiguous run is drawn at open, so scrolling up reads the
// hole from the store instead of drawing its two sides as neighbours.
test('a hole already cached at open is not drawn as adjacent and is read when scrolling up', async () => {
  const readHistoryPage = vi.fn(async () => ({ kind: 'unavailable' as const }));
  const win = new ResidentHistoryWindow({ historyBounds: () => ({ floor: 1, newest: 11 }), readHistoryPage },
    'trace/m1', 'm1', () => {});
  const tail = document.createElement('div');
  document.body.appendChild(tail);
  const state = session({ frames: [1, 2, 3, 10, 11].map(historyMessage), approvals: new Map() });
  win.render(tail, state, noop as unknown as Handlers);
  const drawn = (tail.textContent ?? '').match(/record-\d+/g);
  expect(drawn).toEqual(['record-10', 'record-11']);

  Object.defineProperties(tail, {
    clientHeight: { value: 200, configurable: true }, scrollHeight: { value: 2_000, configurable: true },
  });
  positionHistoryRows(tail);
  for (const top of [300, 0]) {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  }
  await vi.waitFor(() => expect(readHistoryPage).toHaveBeenCalled());
  const [channel, from, to] = readHistoryPage.mock.calls[0] as unknown as [string, number, number];
  expect(channel).toBe('trace/m1');
  expect(from).toBeLessThanOrEqual(4);
  expect(to).toBe(10);
  win.close();
});

test.each(['link drop', 'jump to newest'])('a resident reply held at the edge handles %s', async (event) => {
  let answer!: (page: HistoryPage) => void;
  const readHistoryPage = vi.fn(() => new Promise<HistoryPage>((resolve) => { answer = resolve; }));
  let link = true;
  const tail = document.createElement('div');
  document.body.append(tail);
  const state = session({ frames: [101, 102].map(historyMessage), approvals: new Map() });
  const draw = () => win.render(tail, state, noop as unknown as Handlers);
  const win = new ResidentHistoryWindow({
    historyBounds: () => link ? { floor: 1, newest: 102 } : undefined,
    readHistoryPage,
  }, 'trace/m1', 'm1', draw);
  const scroll = (top: number) => {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  };
  try {
    draw();
    Object.defineProperties(tail, {
      clientHeight: { value: 100 }, scrollHeight: { value: 300 },
    });
    positionHistoryRows(tail);
    scroll(100);
    scroll(0);
    await vi.waitFor(() => expect(readHistoryPage).toHaveBeenCalledTimes(1));
    const earliest = tail.querySelector('[data-history-row="101:0"]')!;
    earliest.getBoundingClientRect = () => {
      const prepended = tail.querySelector('[data-history-row="1:0"]') !== null;
      return DOMRect.fromRect({ y: (prepended ? 60_000 : 10) - tail.scrollTop, height: 40 });
    };
    vi.useFakeTimers({ toFake: ['performance', 'setTimeout', 'clearTimeout'] });
    scroll(-10);
    const frames = Array.from({ length: 100 }, (_, i) => historyMessage(i + 1));
    answer({ kind: 'page', correlated: true, frames, last: frames.at(-1)! });
    for (let i = 0; i < 8; i++) await Promise.resolve();
    expect(tail.querySelector('[data-history-row="1:0"]')).toBeNull();
    expect(readHistoryPage).toHaveBeenCalledTimes(1);
    if (event === 'jump to newest') win.jumpToNewest();
    else link = false;
    scroll(0);
    tail.dispatchEvent(new Event('scrollend'));
    vi.advanceTimersByTime(150);
    for (let i = 0; i < 8; i++) await Promise.resolve();
    expect(!!tail.querySelector('[data-history-row="1:0"]')).toBe(event === 'link drop');
    expect(readHistoryPage).toHaveBeenCalledTimes(1);
  } finally {
    vi.useRealTimers();
    win.close();
    tail.remove();
  }
});

test('a late resident reply cannot evict readable rows or advance the older cursor', async () => {
  let answer!: (page: HistoryPage) => void;
  const readHistoryPage = vi.fn((_channel: string, _from: number, _to: number) =>
    new Promise<HistoryPage>((resolve) => { answer = resolve; }));
  const tail = document.createElement('div');
  document.body.append(tail);
  const state = session({ frames: Array.from({ length: 300 }, (_, i) => historyMessage(i + 201)), approvals: new Map() });
  const draw = () => win.render(tail, state, noop as unknown as Handlers);
  const win = new ResidentHistoryWindow({
    historyBounds: () => ({ floor: 1, newest: 500 }), readHistoryPage,
  }, 'trace/m1', 'm1', draw);
  const keys = () => Array.from(tail.querySelectorAll('[data-history-row]'),
    (row) => row.getAttribute('data-history-row'));
  const scroll = (top: number) => {
    tail.scrollTop = top;
    tail.dispatchEvent(new Event('scroll'));
  };
  try {
    draw();
    Object.defineProperties(tail, {
      clientHeight: { value: 100 }, scrollHeight: { value: 12_000 },
    });
    const opening = keys();
    expect(opening).toHaveLength(300);
    expect(opening.at(-1)).toBe('500:0');
    positionHistoryRows(tail);
    scroll(11_900);
    scroll(0);
    await vi.waitFor(() => expect(readHistoryPage).toHaveBeenCalledTimes(1));
    expect(readHistoryPage.mock.calls[0]?.slice(0, 3)).toEqual(['trace/m1', 101, 201]);

    tail.scrollTop = 11_900;
    const frames = Array.from({ length: 100 }, (_, i) => historyMessage(i + 101));
    answer({ kind: 'page', correlated: true, frames, last: frames.at(-1)! });
    await vi.waitFor(() => expect(tail.querySelector('[data-history-status]')).toBeNull());
    expect(keys()).toEqual(opening);

    tail.scrollTop = 0;
    draw();
    await Promise.resolve();
    expect(readHistoryPage).toHaveBeenCalledTimes(1);
    scroll(1);
    scroll(0);
    await vi.waitFor(() => expect(readHistoryPage).toHaveBeenCalledTimes(2));
    expect(readHistoryPage.mock.calls[1]?.slice(0, 3)).toEqual(['trace/m1', 101, 201]);
  } finally {
    win.close();
    tail.remove();
  }
});
