// @vitest-environment jsdom
//
// These stories load stored history from a conversation with the record mix of a working
// session. See `stories.test.ts` for the walkthrough's integration scope and timeout
// rationale.
import { test, expect } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The marker's `data-missing` includes records that render no row. No visible control
 * reports that count. */
function missingBehindMarker(p: Phone): number {
  const n = p.$('.gapmark[data-missing]')?.getAttribute('data-missing');
  return n === undefined || n === null ? -1 : Number(n);
}

function drawn(p: Phone): { messages: number; rows: number } {
  return {
    messages: p.all('[data-tail] .tline[data-role]').length,
    rows: p.all('[data-tail] [data-line]').length,
  };
}

// Regression: a tap reduced the missing-record count without adding visible messages.
// "I tap the 'Load 100 more' button, and the number changes in the other
// 'Load all N' to 'Load all N-100' button I do not see more messages."
runIf('Load 100 more on a long working session brings one page of a hundred records', async () => {
  await story('load-more-real-shape', async (stack) => {
    const first = new Phone(stack);
    await first.open();
    const modelId = await stack.startResident('lambda');
    await first.until('the session is listed', () => first.$(`[data-model="${modelId}"]`), 10000);
    first.openResident(modelId);
    await first.until('the session screen is open', () => first.$('[data-chat]'));
    await first.untilTakesMessages(modelId);
    first.typeInto('[data-chat]', 'work-a-long-time');
    first.slide('[data-send]');
    await first.until('the resident has finished its work',
      () => first.screen().includes('echo: work-a-long-time'), 60000);
    first.tap('[data-back]');
    await first.until('the first phone is back on the list', () => !first.$('[data-chat]'));

    const second = new Phone(stack);
    await second.open();
    await second.until('the session is listed', () => second.$(`[data-model="${modelId}"]`), 15000);
    second.openResident(modelId);
    await second.until('the end of the conversation is on screen',
      () => second.screen().includes('turn-40-reply') && second.$('[data-expand-some]'), 20000);

    const countBefore = missingBehindMarker(second);
    expect(second.$('[data-expand-some]')?.textContent).toBe('Load 100 more');
    const before = drawn(second);
    expect(countBefore).toBeGreaterThan(100);

    second.tap('[data-expand-some]');
    // A page contains 100 stored records, including records that render nothing. For this
    // fixture it adds 46 rows, including 11 messages.
    await second.until('one page has arrived',
      () => missingBehindMarker(second) === countBefore - 100 && !walkingOn(second, modelId), 30000);
    const after = drawn(second);
    const countAfter = missingBehindMarker(second);
    // eslint-disable-next-line no-console
    console.log('load-more measurement', JSON.stringify({ countBefore, countAfter, before, after }));
    expect(after.rows).toBeGreaterThan(before.rows);
    expect(second.screen()).toContain('turn-34-reply');
    expect(second.$('[data-expand-some]')?.textContent).toBe('Load 100 more');
    expect(second.$('[data-expand-all]')?.textContent).toBe(`Load all ${countAfter}`);
  });
}, 240000);

// Tapping to load earlier history intermittently failed to show the next 100 messages.
// The control must load those messages while retaining its existing text.
//
// These stories test hypotheses from one report of intermittent taps that showed no next
// page. Check both the missing-record count and added rows under restart, concurrent
// delivery, reconnect and split-record conditions. Each scenario records whether the
// original investigation reproduced the failure.

/** The helper `emitRecord` returns on delivery, before the harness finishes the turn. Open
 * only after the closing `result` is stored, so the test loads existing history. Under
 * load, opening the split-record story at 11 stored records let live delivery overflow
 * the cache and produce a marker over early records that render nothing. */
async function untilStored(stack: Stack, modelId: string, prompt: string): Promise<void> {
  const file = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
  const closing = `"result":"echo: ${prompt}"`;
  await until(`the store holds the end of the "${prompt}" turn`,
    () => existsSync(file) && readFileSync(file, 'utf8').includes(closing), 60000);
}

async function openLongConversation(stack: Parameters<Parameters<typeof story>[1]>[0], name: string) {
  const modelId = await stack.startResident(name);
  await stack.waitForResidentSession(modelId);
  await stack.emitRecord(modelId, 'work-a-long-time');
  await untilStored(stack, modelId, 'work-a-long-time');
  const phone = new Phone(stack);
  await phone.open();
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the end of the conversation is on screen',
    () => phone.screen().includes('turn-40-reply') && phone.$('[data-expand-some]'), 30000);
  await untilTailArrived(phone, modelId);
  return { phone, modelId };
}

/** Wait for `tail_complete`, since a visible row does not establish that the tail is
 * complete. A reconnect before completion requests the tail again and resets pagination
 * in progress. A late record also changes the row count. */
async function untilTailArrived(p: Phone, modelId: string): Promise<void> {
  await p.until('the opening tail has arrived whole', () => {
    let done = false;
    p.asThisDevice((c) => { done = c.tailComplete(`trace/${modelId}`); });
    return done;
  }, 30000);
}

function walkingOn(p: Phone, modelId: string): boolean {
  let w = false;
  p.asThisDevice((c) => { w = c.isWalking(`trace/${modelId}`); });
  return w;
}

/** Wait for both the marker change and pagination completion before counting added rows. */
async function tapAndSettle(p: Phone, modelId: string): Promise<{ rows: number; dropped: number }> {
  const rows = drawn(p).rows;
  const count = missingBehindMarker(p);
  p.tap('[data-expand-some]');
  await p.until('the tap has finished', () => missingBehindMarker(p) !== count && !walkingOn(p, modelId), 30000);
  await nextAnimationFrame();
  return { rows: drawn(p).rows - rows, dropped: count - missingBehindMarker(p) };
}

// Every deploy restarts `tunneld` and empties its ring. Range requests must still
// retrieve records from the control plane's store. The original attempt did not reproduce
// the failure: the store answered the range request.
runIf('a tap after the tunnel restarts brings its page from the store', async () => {
  await story('load-more-after-tunnel-restart', async (stack) => {
    const { phone, modelId } = await openLongConversation(stack, 'alpha');
    await stack.restartTunnel();
    await phone.until('the link is back', () => phone.connectionState() === 'live', 30000);
    const r = await tapAndSettle(phone, modelId);
    console.log('probe a', JSON.stringify(r));
    expect(r.dropped).toBe(100);
    expect(r.rows).toBeGreaterThan(0);
  });
}, 240000);

// The original double-tap attempt did not reproduce the missing-page failure.
runIf('a second tap while a page is in flight still brings the page', async () => {
  await story('load-more-double-tap', async (stack) => {
    const { phone, modelId } = await openLongConversation(stack, 'bravo');
    const rows = drawn(phone).rows;
    const count = missingBehindMarker(phone);
    phone.tap('[data-expand-some]');
    phone.tap('[data-expand-some]');
    await phone.until('the taps have finished', () => missingBehindMarker(phone) !== count && !walkingOn(phone, modelId), 30000);
    await testWindow(500, 'any further page has had time to land');
    const r = { rows: drawn(phone).rows - rows, dropped: count - missingBehindMarker(phone) };
    console.log('probe b', JSON.stringify(r));
    expect(r.dropped).toBe(100);
    expect(r.rows).toBeGreaterThan(0);
  });
}, 240000);

// The original live-delivery attempt reproduced the missing-page failure.
// Every conversation record must be cached on the phone or counted by the marker. Live
// delivery beyond cache capacity evicts the oldest cached records, directly below the
// marker. Without increasing the marker's count, pagination skips those evicted records
// and fetches an older page instead.
function accounted(p: Phone, modelId: string): { held: number; missing: number; newest: number } {
  const seqs = p.frames(`trace/${modelId}`).map((f) => f.seq);
  return { held: new Set(seqs).size, missing: Math.max(missingBehindMarker(p), 0), newest: Math.max(...seqs) };
}

/** The closing `result` is the last record of a `say-a-lot` turn. Waiting for the rendered
 * echo raced delivery under load: the echo can appear before the `result`, and the marker
 * updates on the next animation frame. */
function burstEndedAfter(p: Phone, modelId: string, afterSeq: number): number | null {
  const ends = p.frames(`trace/${modelId}`).filter((f) => {
    const b = f.body as { type?: string; result?: string } | null;
    return f.seq > afterSeq && b?.type === 'result' && b.result === 'echo: say-a-lot';
  });
  return ends.length > 0 ? ends[0]!.seq : null;
}

/** The app coalesces redraws on animation frames. Wait for the redraw of records delivered
 * so far. */
function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => { requestAnimationFrame(() => resolve()); });
}

runIf('a tap while the resident keeps talking brings the records just above the screen', async () => {
  await story('load-more-while-live', async (stack) => {
    const { phone, modelId } = await openLongConversation(stack, 'charlie');
    // This burst exceeds the phone's cache capacity.
    await stack.emitRecord(modelId, 'say-a-lot');
    let firstEnd = 0;
    await phone.until('the live burst has ended', () => {
      firstEnd = burstEndedAfter(phone, modelId, 0) ?? 0;
      return firstEnd > 0;
    }, 60000);
    await nextAnimationFrame();
    const burst = accounted(phone, modelId);
    expect(burst.held + burst.missing, 'every record is held or counted after a live burst').toBe(burst.newest);

    const lowest = (): number => Math.min(...[...phone.screen().matchAll(/record-(\d+)/g)].map((m) => Number(m[1])));
    const lowestBefore = lowest();
    const r = await tapAndSettle(phone, modelId);
    const tapped = accounted(phone, modelId);
    console.log('probe c', JSON.stringify({ burst, r, tapped }));
    expect(r.dropped).toBe(100);
    // Pagination must retrieve the newest evicted records, directly above the oldest
    // visible record.
    expect(lowest()).toBeLessThan(lowestBefore);
    expect(tapped.held + tapped.missing, 'every record is held or counted after the tap').toBe(tapped.newest);

    await stack.emitRecord(modelId, 'say-a-lot');
    // The cache may have evicted the first burst's `result`, so count by sequence after
    // that result rather than by the number of results cached.
    await phone.until('the second burst has ended', () => burstEndedAfter(phone, modelId, firstEnd) !== null, 60000);
    await nextAnimationFrame();
    const later = accounted(phone, modelId);
    expect(later.held + later.missing, 'every record is held or counted after a second burst').toBe(later.newest);
  });
}, 300000);

// A page response targets the connection that requested it. If that connection drops,
// reconnect must retry the request or pagination remains in progress indefinitely and
// requires a second tap. Phone sleep and network changes make this failure intermittent.
// The original link-drop attempt reproduced the failure.
runIf('a tap whose page is lost to a dropped link still brings its page once the link is back', async () => {
  await story('load-more-link-drop', async (stack) => {
    const { phone, modelId } = await openLongConversation(stack, 'echo');
    const rows = drawn(phone).rows;
    const count = missingBehindMarker(phone);
    phone.tap('[data-expand-some]');
    phone.dropLink();
    await phone.until('the link is back', () => phone.connectionTransitions('live') >= 2 && phone.connectionState() === 'live', 30000);
    await phone.until('the tap\'s page has arrived without a second tap',
      () => missingBehindMarker(phone) !== count && !walkingOn(phone, modelId), 15000);
    const after = { rows: drawn(phone).rows - rows, dropped: count - missingBehindMarker(phone) };
    console.log('probe e', JSON.stringify(after));
    expect(after.dropped, 'the tap\'s one page').toBe(100);
    expect(after.rows, 'and it is drawn').toBeGreaterThan(0);
  });
}, 240000);

// This fixture reaches its split record in the final partial page rather than at a
// full-page boundary. The original attempt did not reproduce the failure: every tap
// brought its page.
runIf('taps walk back through a conversation holding a record split across frames', async () => {
  await story('load-more-split-record', async (stack) => {
    const modelId = await stack.startResident('delta');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-something-enormous');
    await stack.emitRecord(modelId, 'say-a-lot');
    await untilStored(stack, modelId, 'say-a-lot');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the end is on screen', () => phone.screen().includes('record-600') && phone.$('[data-expand-some]'), 30000);
    await untilTailArrived(phone, modelId);
    const taps: { rows: number; dropped: number }[] = [];
    while (phone.$('[data-expand-some]')) taps.push(await tapAndSettle(phone, modelId));
    console.log('probe d', JSON.stringify(taps));
    // These full pages contain only records that render a text row, so each page adds 100
    // rows as well as reducing the marker by 100.
    for (const t of taps) expect(t.dropped).toBe(100);
    for (const t of taps) expect(t.rows).toBe(100);
    phone.tap('[data-expand-all]');
    await phone.until('nothing is left behind the marker', () => !phone.$('.gapmark'), 30000);
    expect(phone.screen()).toContain('BEGIN-');
    expect(phone.screen()).toContain('-END');
  });
}, 240000);
