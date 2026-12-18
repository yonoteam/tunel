// @vitest-environment jsdom
// Operator, 27 November: "Compaction should be one divider, yes, with details
// of the other." and (F1/F3) everything the harness says is one white bubble
// "<Title>: <preview>", with a ▸ only when there are details. A compaction is
// one bubble whose details are its facts and the summary; the records around
// it, the repository's state and the answer to Tunel's own context request
// draw nothing; a rejected usage limit and a message that could not be joined
// are bubbles of their own.
//
// The Claude records are the live trace's real compaction (seqs 4489-4499),
// a real `vcs_state_changed` (3122) and a real rejected rate limit (3465);
// the Codex ones are real `contextCompaction` items. Every expected word comes
// from the word tables, so no test copies a sentence.
import { test, expect, vi } from 'vitest';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { type SessionState } from '../../src/views/session.js';
import { renderSessionFixture as renderSession } from '../helpers/session-fixture.js';
import { renderFoundConversation, type FoundConversationState } from '../../src/views/found-conversation.js';
import { traceRow, type TraceContext } from '../../src/views/session-parts.js';
import { clockTime } from '../../src/views/parts.js';
import { toTraceItems, foldCompactionSummaries, type TraceItem } from '../../src/model/trace-rows.js';
import {
  COMPACTED_TITLE, NOT_COMPACTED_TITLE, COMPACTION_FACT, compactedPreview, tokenCount, tookSeconds,
  USAGE_LIMIT_TITLE, usageLimitPreview, MESSAGE_TITLE, UNJOINED_PREVIEW, RECORD_TITLE, EXPLAIN_LEAD,
} from '../../src/model/trace-words.js';
import type { Handlers } from '../../src/views/types.js';
import type { Frame } from '../../src/wire.js';

const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(), onResume: vi.fn(),
  onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(), onApproval: vi.fn(),
  onDraftChanged: vi.fn(),
} as unknown as Handlers;

interface Stored { seq: number; ts: number; body: Record<string, unknown> }
const LIVE: Stored[] = JSON.parse(readFileSync(join(__dirname, '../fixtures/compaction/claude-live-tail.json'), 'utf8'));
const CODEX: { seq: number; ts: number; body: Record<string, unknown> }[] =
  JSON.parse(readFileSync(join(__dirname, '../fixtures/compaction/codex-context-compaction.json'), 'utf8'));

const frame = (r: Stored): Frame => ({
  v: 2, channel: 'trace/m1', seq: r.seq, ts: r.ts, type: 'trace', content_type: 'application/json', body: r.body,
});
const stored = (seq: number): Stored => LIVE.find((r) => r.seq === seq)!;
const COMPACTION = LIVE.filter((r) => r.seq >= 4489 && r.seq <= 4499).map(frame);
const BOUNDARY = stored(4495);
const SUMMARY = (stored(4496).body.message as { content: string }).content;

const session = (frames: Frame[], over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames, stop: null, resume: null, chat: null, ...over,
});

interface Drawn { root: HTMLElement; tail: HTMLElement }
function opened(state: SessionState): Drawn {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderSession(root, 'm1', state, noop);
  return { root, tail: root.querySelector('.trace-tail') as HTMLElement };
}
function again(s: Drawn, state: SessionState): HTMLElement {
  renderSession(s.root, 'm1', state, noop);
  return s.tail;
}

const bubbles = (root: ParentNode) => Array.from(root.querySelectorAll('[data-compaction]'));
const title = (row: Element) => row.querySelector('[data-record-title]')?.textContent;
const preview = (row: Element) => row.querySelector('[data-record-preview]')?.textContent;
const time = (row: Element) => row.querySelector('[data-record-time]')?.textContent;
const detail = (row: Element) => row.querySelector('[data-unfold-text]')?.textContent;
/** Rows drawn by the tail. */
const lines = (tail: HTMLElement) => Array.from(tail.querySelectorAll(':scope > [data-key]'));

const FACTS = [
  `${COMPACTION_FACT.trigger}: manual`,
  `${COMPACTION_FACT.before}: ${tokenCount(956713)}`,
  `${COMPACTION_FACT.after}: ${tokenCount(29521)}`,
  `${COMPACTION_FACT.took}: ${tookSeconds(58542)}`,
].join('\n');

// Mutation: draw the `compact_result: success` status record as a
// compaction too. Two bubbles are drawn and the count fails.
test('the real compaction draws one bubble and nothing else, with its facts and summary behind the ▸', () => {
  const { tail } = opened(session(COMPACTION));
  expect(lines(tail)).toHaveLength(1);
  const [bubble] = bubbles(tail);
  expect(bubble).toBeDefined();
  expect(bubble!.getAttribute('data-key')).toBe('4495:0');
  expect(title(bubble!)).toBe(COMPACTED_TITLE);
  expect(preview(bubble!)).toBe(compactedPreview(956713, 29521));
  expect(time(bubble!)).toBe(clockTime(BOUNDARY.ts));
  expect(bubble!.tagName).toBe('DETAILS');
  expect(detail(bubble!)).toBe(`${FACTS}\n\n${SUMMARY}`);
});

// Mutation: in `foldCompactionSummaries`, keep a summary that found no
// compaction as a compaction of its own. The newer page starting at the
// summary draws a bubble where it should draw nothing.
test('a compaction split across two history pages draws one bubble at every split', () => {
  const whole = opened(session(COMPACTION)).tail.innerHTML;
  for (let k = 1; k < COMPACTION.length; k += 1) {
    const newer = COMPACTION.slice(k);
    const s = opened(session(newer));
    expect(bubbles(s.tail).length, `newer page from ${newer[0]!.seq}`).toBeLessThanOrEqual(1);
    if (newer[0]!.seq > 4495) expect(lines(s.tail), `newer page from ${newer[0]!.seq}`).toHaveLength(0);
    again(s, session(COMPACTION));
    expect(bubbles(s.tail), `split at ${newer[0]!.seq}`).toHaveLength(1);
    expect(s.tail.innerHTML, `split at ${newer[0]!.seq}`).toBe(whole);
  }
});

// Mutation: drop the `compaction-summary` rebuild from `spliceRows`. The
// summary arriving after its boundary is appended as nothing and the bubble
// never gets it.
test('a compaction arriving live record by record ends as the same one bubble', () => {
  const s = opened(session(COMPACTION.slice(0, 1)));
  for (let n = 2; n <= COMPACTION.length; n += 1) {
    again(s, session(COMPACTION.slice(0, n)));
    expect(bubbles(s.tail).length, `after ${COMPACTION[n - 1]!.seq}`).toBeLessThanOrEqual(1);
  }
  expect(s.tail.innerHTML).toBe(opened(session(COMPACTION)).tail.innerHTML);
});

// The trace store evicts from the front.
// Mutation: stop recognising the summary
// in `compactionUserItems`, so it draws as an unknown record again. A row
// remains after the boundary is gone.
test('evicting a compaction from the front never leaves a second bubble', () => {
  const s = opened(session(COMPACTION));
  for (let k = 1; k < COMPACTION.length; k += 1) {
    again(s, session(COMPACTION.slice(k)));
    expect(bubbles(s.tail)).toHaveLength(COMPACTION[k]!.seq <= 4495 ? 1 : 0);
    if (COMPACTION[k]!.seq > 4495) expect(lines(s.tail)).toHaveLength(0);
  }
});

// No failed compaction has been recorded; this is the shape the test
// harness writes for one, after Claude's measured failure.
// Mutation: title every compaction bubble `COMPACTED_TITLE`. The title
// expectation fails.
test('a failed compaction is "Not compacted" with no preview and its record behind the ▸', () => {
  const failed = { type: 'system', subtype: 'status', status: null, compact_result: 'failed', compact_error: 'Alpha.' };
  const frames = [
    frame({ seq: 1, ts: 1_700_000_000_000, body: { type: 'system', subtype: 'status', status: 'compacting' } }),
    frame({ seq: 2, ts: 1_700_000_060_000, body: failed }),
  ];
  const { tail } = opened(session(frames));
  expect(lines(tail)).toHaveLength(1);
  const [bubble] = bubbles(tail);
  expect(bubble!.getAttribute('data-compaction')).toBe('failed');
  expect(title(bubble!)).toBe(NOT_COMPACTED_TITLE);
  expect(preview(bubble!)).toBeUndefined();
  expect(time(bubble!)).toBe(clockTime(1_700_000_060_000));
  expect(detail(bubble!)).toBe(`${EXPLAIN_LEAD['compaction-failed']}\n\n${JSON.stringify(failed, null, 2)}`);
});

// Codex's item starts and completes. The owner trace stores the
// notification's params; the started one is the same item's start.
// Mutation: drop the `started` check in `codexItem`. Two bubbles.
test('a Codex compaction item is one bubble, drawn from its completion, with nothing to open', () => {
  const [started, completed] = CODEX.filter((r) => typeof r.body.raw === 'object').map((r) => (r.body.raw as { params: Record<string, unknown> }).params);
  const owner = CODEX.find((r) => r.body.raw === undefined)!;
  const frames = [
    frame({ seq: 1, ts: 1_700_000_000_000, body: started! }),
    frame({ seq: 2, ts: 1_700_000_100_000, body: completed! }),
  ];
  const { tail } = opened(session(frames, { harness: 'codex' }));
  expect(lines(tail)).toHaveLength(1);
  const [bubble] = bubbles(tail);
  expect(title(bubble!)).toBe(COMPACTED_TITLE);
  expect(preview(bubble!)).toBeUndefined();
  expect(time(bubble!)).toBe(clockTime(completed!.completedAtMs as number));
  expect(bubble!.querySelector('details, summary')).toBeNull();
  // The owner trace's own completed item, as stored.
  expect(toTraceItems(owner.body, 'codex')).toEqual([{ kind: 'compaction', at: owner.body.completedAtMs }]);
});

// Mutation: remove the `vcs_state_changed` case. The real record is drawn
// as an unknown record.
test('the repository state and the answer to Tunel’s own context request draw nothing', () => {
  const { tail } = opened(session([frame(stored(3122)), frame(stored(4499))]));
  expect(lines(tail)).toHaveLength(0);
  const other = { ...stored(4499).body, response: { request_id: 'other-1' } };
  expect(toTraceItems(other)[0]!.kind).toBe('raw');
});

// Mutation: build the preview from `resetsAt` without the ×1000. The time
// drawn is in 1970 and differs.
test('a rejected usage limit is "Usage limit" with its reset time and the record behind the ▸', () => {
  const limit = stored(3465);
  const { tail } = opened(session([frame(limit)]));
  const rows = lines(tail);
  expect(rows).toHaveLength(1);
  const bubble = rows[0]!;
  expect(bubble.hasAttribute('data-usage-limit')).toBe(true);
  expect(title(bubble)).toBe(USAGE_LIMIT_TITLE);
  const resets = (limit.body.rate_limit_info as { resetsAt: number }).resetsAt;
  expect(preview(bubble)).toBe(usageLimitPreview(clockTime(resets * 1000)));
  expect(time(bubble)).toBeUndefined();
  expect(detail(bubble)).toBe(`${EXPLAIN_LEAD['usage-limit']}\n\n${JSON.stringify(limit.body, null, 2)}`);
});

const CTX: TraceContext = {
  modelId: 'm1', h: noop, stateWord: 'running', settled: new Map(), offeredRule: new Set(),
  chosen: new Map(), display: { formatMessages: true, thinkingAnimation: true },
} as unknown as TraceContext;

// The marker the phone writes now and the sentence an earlier build stored
// in its cache are both the unjoined message; a record merely too large is
// not. Mutation: check `omitted_bytes` before `unjoined` in `toTraceItems`.
// Both unjoined cases draw the Record bubble instead.
test('a message whose parts could not be joined is the Message bubble, with nothing to open', () => {
  const legacy = { text: 'Part of this message went missing on the way, so it can’t be shown. It is kept in full.', omitted_bytes: 18432 };
  for (const body of [{ unjoined: true, omitted_bytes: 18432 }, legacy]) {
    const items = toTraceItems(body);
    expect(items).toEqual([{ kind: 'unjoined', omittedBytes: 18432 }]);
    const row = traceRow(items[0]!, 1_700_000_000_000, CTX);
    expect(title(row)).toBe(MESSAGE_TITLE);
    expect(preview(row)).toBe(UNJOINED_PREVIEW);
    expect(row.getAttribute('data-omitted-bytes')).toBe('18432');
    expect(row.querySelector('details, summary')).toBeNull();
    expect(row.tagName).not.toBe('DETAILS');
  }
  expect(title(traceRow(toTraceItems({ omitted_bytes: 10 })[0]!, 1_700_000_000_000, CTX))).toBe(RECORD_TITLE);
});

// A transcript read from the terminal writes the boundary's facts in camel
// case and marks the summary `isCompactSummary` (shape of a real transcript
// on this machine). A found conversation folds them as the chat does.
// Mutation: read only `compact_metadata` in `compactionItem`. The preview
// and facts are missing.
test('a found transcript’s compaction is one bubble with its facts and summary', () => {
  const boundary = {
    type: 'system', subtype: 'compact_boundary', content: 'Conversation compacted', level: 'info',
    timestamp: '2026-11-27T01:00:27.000Z',
    compactMetadata: { trigger: 'auto', preTokens: 810362, postTokens: 15942, durationMs: 130119 },
  };
  const summary = {
    type: 'user', isCompactSummary: true, timestamp: '2026-11-27T01:00:27.100Z',
    message: { role: 'user', content: 'Alpha summary.' },
  };
  const echo = { type: 'user', message: { role: 'user', content: '<local-command-stdout>Compacted </local-command-stdout>' } };
  const root = document.createElement('div');
  document.body.appendChild(root);
  const state: FoundConversationState = {
    foundId: 'found/m1/1-2', ownerId: 'm1', unanswered: false, followEnd: 0, live: true, tooLarge: 0,
    pages: [{ model_id: 'found/m1/1-2', records: [boundary, summary, echo], from: 0, end: 10, size: 10 }],
  };
  renderFoundConversation(root, state, noop);
  const found = bubbles(root);
  expect(found).toHaveLength(1);
  expect(preview(found[0]!)).toBe(compactedPreview(810362, 15942));
  expect(detail(found[0]!)).toBe([
    `${COMPACTION_FACT.trigger}: auto`, `${COMPACTION_FACT.before}: ${tokenCount(810362)}`,
    `${COMPACTION_FACT.after}: ${tokenCount(15942)}`, `${COMPACTION_FACT.took}: ${tookSeconds(130119)}`,
  ].join('\n') + '\n\nAlpha summary.');
  expect(root.querySelectorAll('.found-page [data-raw]')).toHaveLength(0);
});

// Mutation: attach a summary to any earlier compaction, even one that
// already has one. The second summary replaces the first.
test('a summary attaches only to the compaction before it that has none', () => {
  const compaction: TraceItem = { kind: 'compaction', preTokens: 2, postTokens: 1 };
  const summary = (text: string): TraceItem => ({ kind: 'compactionSummary', text });
  const folded = foldCompactionSummaries(
    [summary('orphan'), compaction, summary('first'), summary('second')], (i) => i, (_i, item) => item,
  );
  expect(folded).toEqual([{ ...compaction, summary: 'first' }]);
});

// A found conversation's boundary and summary can land on different pages:
// the summary's page arrives live after the boundary's, or the boundary's
// (older) page is loaded later by scrolling up.
// Mutation: fold per page in `drawPage` again. The summary
// is missing in both orders.
const FOUND_ID = 'found/m1/1-2';
const OLDER = { model_id: FOUND_ID, records: LIVE.filter((r) => r.seq >= 4489 && r.seq <= 4495).map((r) => r.body), from: 0, end: 700, size: 1100 };
const NEWER = { model_id: FOUND_ID, records: LIVE.filter((r) => r.seq >= 4496 && r.seq <= 4499).map((r) => r.body), from: 700, end: 1100, size: 1100 };
const found = (pages: FoundConversationState['pages']): FoundConversationState => ({
  foundId: FOUND_ID, ownerId: 'm1', unanswered: false, followEnd: 1100, live: true, tooLarge: 0, pages,
});
function foundRoot(pages: FoundConversationState['pages']): HTMLElement {
  const root = document.createElement('div');
  document.body.appendChild(root);
  renderFoundConversation(root, found(pages), noop);
  return root;
}
function measured(root: HTMLElement) {
  const drawn = bubbles(root);
  return {
    bubbles: drawn.length,
    summaryPresent: drawn.some((b) => (detail(b) ?? '').endsWith(SUMMARY)),
    summaryAnywhere: (root.textContent ?? '').includes(SUMMARY.slice(0, 80)),
  };
}

test('a found compaction split across pages keeps its summary whichever page lands first', () => {
  expect(measured(foundRoot([OLDER, NEWER]))).toMatchObject({ bubbles: 1, summaryPresent: true });

  // The summary's page arrives live after the boundary's.
  const live = foundRoot([OLDER]);
  expect(measured(live)).toMatchObject({ bubbles: 1, summaryPresent: false });
  renderFoundConversation(live, found([OLDER, NEWER]), noop);
  expect(measured(live)).toEqual({ bubbles: 1, summaryPresent: true, summaryAnywhere: true });

  // The boundary's older page is loaded later by scrolling up.
  const up = foundRoot([NEWER]);
  expect(measured(up)).toEqual({ bubbles: 0, summaryPresent: false, summaryAnywhere: false });
  renderFoundConversation(up, found([OLDER, NEWER]), noop);
  expect(measured(up)).toEqual({ bubbles: 1, summaryPresent: true, summaryAnywhere: true });
});

// Mutation: reuse a row by its key alone. Evicting the summary's page then
// leaves the summary in the boundary's bubble.
test('evicting either page of a found compaction leaves one plain bubble or none, never an orphan summary', () => {
  const summaryGone = foundRoot([OLDER, NEWER]);
  renderFoundConversation(summaryGone, found([OLDER]), noop);
  expect(measured(summaryGone)).toEqual({ bubbles: 1, summaryPresent: false, summaryAnywhere: false });

  const boundaryGone = foundRoot([OLDER, NEWER]);
  renderFoundConversation(boundaryGone, found([NEWER]), noop);
  expect(measured(boundaryGone)).toEqual({ bubbles: 0, summaryPresent: false, summaryAnywhere: false });
});
