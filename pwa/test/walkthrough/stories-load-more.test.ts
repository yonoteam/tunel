// @vitest-environment jsdom
//
// "Load 100 more" on a conversation shaped like a real one. See
// `stories.test.ts`'s header for what a walkthrough story is and why one is
// allowed to be slow.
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

/** How many records the marker holds back, or -1 with no marker. Off the
 *  marker's `data-missing`, since no control names the number. */
function missingBehindMarker(p: Phone): number {
  const n = p.$('.gapmark[data-missing]')?.getAttribute('data-missing');
  return n === undefined || n === null ? -1 : Number(n);
}

/** What the operator reads: the messages (text rows), and every drawn row. */
function drawn(p: Phone): { messages: number; rows: number } {
  return {
    messages: p.all('[data-tail] .tline[data-role]').length,
    rows: p.all('[data-tail] [data-line]').length,
  };
}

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

    // A fresh phone opening the conversation: the end of it, and a marker.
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
    // As the operator ruled it should work: one tap, one page of exactly a
    // hundred stored records, and the count down by exactly that. On this
    // conversation a page draws 46 rows, 11 of them messages, because most
    // stored records draw nothing.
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

// ---------------------------------------------------------------------------
// The operator, on the round that followed: "I didn't ask to change the text.
// the problem was the intermittent failure when sometimes, tapping does not
// show the next 100 messages."
//
// Each story below is one attempt at a condition under which a tap shows
// nothing on some occasions and not others. Each measures the rows the tail
// gains, and the records the marker says it has stopped holding back.

/** Waits until the control plane's store holds the `result` that closes the
 *  turn `prompt` asked for. `emitRecord` returns when the message is
 *  delivered, not when the harness has finished answering it. A phone opened
 *  before then gets a short tail and the rest live: under load the gate's run
 *  of the split-record story opened on 11 stored records, the live burst then
 *  overflowed the phone's cache, and the marker it raised (correctly) covered
 *  the conversation's first records, some of which draw nothing. Every story
 *  here is about a conversation already in the store when it is opened. */
async function untilStored(stack: Stack, modelId: string, prompt: string): Promise<void> {
  const file = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
  const closing = `"result":"echo: ${prompt}"`;
  await until(`the store holds the end of the "${prompt}" turn`,
    () => existsSync(file) && readFileSync(file, 'utf8').includes(closing), 60000);
}

/** A phone holding the end of a long working conversation, with the marker. */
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

/** Waits for the conversation's opening tail to have arrived whole. A row on
 *  screen does not say so: a reconnect before `tail_complete` asks for the tail
 *  again, which resets a walk in flight, and a record still on its way draws
 *  one row more than the story counted. */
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

/** Taps "Load 100 more" and waits for the tap to have finished: the marker
 *  moved and no page is still on its way. Returns what the tap changed. */
async function tapAndSettle(p: Phone, modelId: string): Promise<{ rows: number; dropped: number }> {
  const rows = drawn(p).rows;
  const count = missingBehindMarker(p);
  p.tap('[data-expand-some]');
  await p.until('the tap has finished', () => missingBehindMarker(p) !== count && !walkingOn(p, modelId), 30000);
  await nextAnimationFrame();
  return { rows: drawn(p).rows - rows, dropped: count - missingBehindMarker(p) };
}

// (a) After a deploy: every deploy restarts `tunneld`, emptying its ring. Not
// reproduced: a range request is answered from the control plane's store.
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

// (b) A second tap while the first tap's pages are still on their way. Not
// reproduced.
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

// (c) The resident keeps talking while the operator reads back. Reproduced:
// once a live session has said more than the phone's per-channel cache holds,
// the cache drops the oldest records it has, which are the ones just under
// the marker. Nothing told the marker, so it went on counting only what was
// missing before, a tap fetched the page before that silent hole, and the
// messages directly above what was on screen never came back.
//
// The quantity is the invariant the marker exists for: every record of the
// conversation is either held on the phone or counted by the marker.
function accounted(p: Phone, modelId: string): { held: number; missing: number; newest: number } {
  const seqs = p.frames(`trace/${modelId}`).map((f) => f.seq);
  return { held: new Set(seqs).size, missing: Math.max(missingBehindMarker(p), 0), newest: Math.max(...seqs) };
}

/** The sequence of the first `result` closing a `say-a-lot` turn past
 *  `afterSeq` in the phone's own cache, or null: that record is the last the
 *  harness writes for the turn, so its arrival is the signal the burst is over.
 *  Waiting on the screen instead raced the coalesced redraw under load: the
 *  echo can be drawn while the `result` is still on its way, and the marker is
 *  only redrawn on the next animation frame. */
function burstEndedAfter(p: Phone, modelId: string, afterSeq: number): number | null {
  const ends = p.frames(`trace/${modelId}`).filter((f) => {
    const b = f.body as { type?: string; result?: string } | null;
    return f.seq > afterSeq && b?.type === 'result' && b.result === 'echo: say-a-lot';
  });
  return ends.length > 0 ? ends[0]!.seq : null;
}

/** Resolves after the next animation frame, which is when the app's coalesced
 *  redraw of everything delivered so far has run. */
function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => { requestAnimationFrame(() => resolve()); });
}

runIf('a tap while the resident keeps talking brings the records just above the screen', async () => {
  await story('load-more-while-live', async (stack) => {
    const { phone, modelId } = await openLongConversation(stack, 'charlie');
    // A busy stretch, live: more records than the phone's cache holds.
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
    // The newest of what the burst pushed out is what the tap brings first:
    // the records directly above the oldest one on screen.
    expect(lowest()).toBeLessThan(lowestBefore);
    expect(tapped.held + tapped.missing, 'every record is held or counted after the tap').toBe(tapped.newest);

    // And the resident goes on talking after the page has landed.
    await stack.emitRecord(modelId, 'say-a-lot');
    // A `result` past the first burst's own: the first one may itself have
    // been pushed out of the cache by now, so counting them would not do.
    await phone.until('the second burst has ended', () => burstEndedAfter(phone, modelId, firstEnd) !== null, 60000);
    await nextAnimationFrame();
    const later = accounted(phone, modelId);
    expect(later.held + later.missing, 'every record is held or counted after a second burst').toBe(later.newest);
  });
}, 300000);

// (e) The link drops while a page is on its way. Reproduced: the page's
// answer goes back to the connection that asked, which is gone, and nothing
// asked again once the link returned. The walk stayed "in flight" for good,
// so that tap showed nothing at all and the marker never moved; only a
// second tap fetched anything. On a phone the link drops whenever it sleeps,
// changes network or is pocketed, which is what made this intermittent.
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

// (d) A page that ends inside a record too large for one frame. Not
// reproduced: every tap brought its page. The split record itself was
// reached by the last, below-a-page tap rather than on a page boundary.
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
    // One tap, one page of a hundred stored records, which is the promise.
    // Rows are drawn records: every record of these pages is a line of text,
    // so each page is also a hundred rows, but the page is the claim.
    for (const t of taps) expect(t.dropped).toBe(100);
    for (const t of taps) expect(t.rows).toBe(100);
    phone.tap('[data-expand-all]');
    await phone.until('nothing is left behind the marker', () => !phone.$('.gapmark'), 30000);
    expect(phone.screen()).toContain('BEGIN-');
    expect(phone.screen()).toContain('-END');
  });
}, 240000);
