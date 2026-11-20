// Three lines, each on the real screen at the Home Screen app's size
// (414×896, iPhone XR metrics) in real WebKit:
//
// - `Image (png, 1 KB) not shown.` where a sub-agent read a screenshot;
// - `A record was too large to show.` where a server holds an old stored
//   refusal;
// - `Delivery unknown: "<words>"` under a message whose receipt never reached the app,
//   as a quiet grey line, and the receipt arriving later taking it away;
// - `Open native-<64 hex>`, a link to a child known only by its id, wrapped
//   inside the phone's width.
//
// Each story asserts its line is wholly inside the phone and above the
// composer, and that the header's controls and the composer are where the
// session stories measure them: on the phone and finger-sized. Each saves the
// full screen, which is the evidence a person looks at.
//
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { appendFileSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import type { Stack } from '../walkthrough/server.js';
import { CHAT_RECEIPT_TIMEOUT_MS } from '../../src/model/chat.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

/** 414×896: the Home Screen app's size. */
const DEVICE = 'iPhone XR';
const PHONE = { width: 414, height: 896 };
const FINGER = 44;
const IMAGE_LINE = 'Image (png, 1 KB) not shown.';
const REFUSAL_LINE = 'A record was too large to show.';
const UNKNOWN_LINE = 'Delivery unknown: "are you there"';
/** Room past the app's own receipt deadline for its timer to fire and the
 *  screen to redraw under load. */
const RECEIPT_WAIT_MS = 15_000;

interface ReceiptHold {
  armed: boolean;
  held: Record<string, unknown> | null;
  releasing: boolean;
  released: boolean;
}
declare global { interface Window { receiptHold: ReceiptHold } }

/** Keeps the next `chat_ack` from the app, and hands it over later.
 *
 *  Installed before the app loads. Every server message is decrypted inside
 *  the socket's listener with a counter-based nonce, so a message cannot be
 *  held back on its own without holding everything behind it, which would
 *  starve the heartbeat and put the link-lost state on the screen. The seam is
 *  one step later, where the decrypted bytes become an object
 *  (`decodeServer`'s `JSON.parse`):
 *
 *  - while armed, the first `chat_ack` on `control` is kept, and the app is
 *    given the same frame under a type it does not act on, so its position in
 *    the channel is still accounted for and no gap is asked for;
 *  - on release, the next heartbeat on `control` carries the kept receipt's
 *    real body in its place, at the heartbeat's own position. One heartbeat
 *    of the many the link sends is the price.
 *
 *  Nothing is invented: the receipt the app finally reads is the server's. */
function installReceiptHold(): void {
  const state: ReceiptHold = { armed: false, held: null, releasing: false, released: false };
  window.receiptHold = state;
  const parse = JSON.parse;
  JSON.parse = function (text: string, reviver?: (this: unknown, key: string, value: unknown) => unknown): unknown {
    const value = parse.call(JSON, text, reviver) as { op?: unknown; frame?: Record<string, unknown> } | null;
    const frame = value && typeof value === 'object' && value.op === 'frame' ? value.frame : undefined;
    if (!frame || frame.channel !== 'control') return value;
    if (state.armed && state.held === null && frame.type === 'chat_ack') {
      state.armed = false;
      state.held = frame;
      return { ...value, frame: { ...frame, type: 'chat_ack_withheld' } };
    }
    if (state.releasing && state.held && frame.type === 'heartbeat') {
      state.releasing = false;
      state.released = true;
      const held = state.held;
      return { ...value, frame: { ...frame, model_id: held.model_id, type: held.type,
        content_type: held.content_type, body: held.body } };
    }
    return value;
  } as typeof JSON.parse;
}

/** The store's file for a channel, by the same injective mapping as
 *  `file_for` in `crates/tunel-cp/src/store.rs`. */
function channelFile(traceDir: string, channel: string): string {
  const flat = [...Buffer.from(channel)].map((b) => {
    const c = String.fromCharCode(b);
    return /[A-Za-z0-9_-]/.test(c) ? c : `%${b.toString(16).toUpperCase().padStart(2, '0')}`;
  }).join('');
  return path.join(traceDir, `${flat}.jsonl`);
}

/** Sends a message and waits for the resident's answer on the screen. A
 *  refused send fails here with the server's reason (`emitRecord`). */
async function untilAnswered(stack: Stack, screen: Screen, modelId: string, text: string): Promise<void> {
  await stack.waitForResidentSession(modelId);
  await stack.emitRecord(modelId, text);
  await screen.waitForText(`echo: ${text}`);
}

async function openSession(screen: Screen, modelId: string): Promise<void> {
  expect(screen.page.viewportSize()).toEqual(PHONE);
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector(`[data-session="${modelId}"] [data-tail]`);
}

type Box = { x: number; y: number; width: number; height: number };

function expectOnPhone(what: string, box: Box): void {
  expect(box.x, `${what} starts off the left of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.x + box.width, `${what} runs off the right of the phone`).toBeLessThanOrEqual(PHONE.width + 0.5);
  expect(box.y, `${what} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.y + box.height, `${what} sits below the bottom of the phone`).toBeLessThanOrEqual(PHONE.height + 0.5);
}

/** The header's controls and the composer, measured as the session stories
 *  measure them, and the line wholly on the phone, above the composer and
 *  below the header. */
async function expectScreenHolds(screen: Screen, line: string, lineBox: Box): Promise<void> {
  const page = screen.page;
  expect(page.viewportSize()).toEqual(PHONE);
  for (const control of ['[data-back]', '[data-chat]', '[data-send]']) {
    const box = await screen.box(control);
    expectOnPhone(control, box);
    expect(box.height, `${control} is a finger target`).toBeGreaterThanOrEqual(FINGER);
    expect(box.width, `${control} is a finger target`).toBeGreaterThanOrEqual(FINGER);
  }
  expectOnPhone(`"${line}"`, lineBox);
  const composer = await screen.box('.composer');
  const back = await screen.box('[data-back]');
  expect(lineBox.y + lineBox.height, `"${line}" is under the composer`).toBeLessThanOrEqual(composer.y + 0.5);
  expect(lineBox.y, `"${line}" is under the header`).toBeGreaterThanOrEqual(back.y + back.height - 0.5);
  await screen.assertNoOverflow();
}

/** The drawn box of the element whose own text is `line`, once the tail has
 *  stopped scrolling. Fails if it is not visible: a line folded away inside a
 *  closed disclosure is not on the screen. */
async function lineBox(screen: Screen, line: string,
  locator = screen.page.getByText(line, { exact: true }).last()): Promise<Box> {
  await locator.waitFor({ state: 'visible' });
  await screen.waitForScrollSettle('[data-tail]:not([hidden])');
  await screen.nextFrame();
  const box = await locator.boundingBox();
  expect(box, `"${line}" has a box`).not.toBeNull();
  return box!;
}

runIf('a sub-agent that read a screenshot shows one line for it', async () => {
  await deviceStory('subagent-content-image', async (stack, screen) => {
    const ownerId = await stack.startResident('image-reader');
    await screen.open();
    await openSession(screen, ownerId);
    await untilAnswered(stack, screen, ownerId, 'still there');
    await stack.emitRecord(ownerId, 'child-reads-an-image');
    await screen.waitForText('echo: child-reads-an-image', 15_000);

    const page = screen.page;
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator('[data-finished-children] button').tap();
    const row = page.locator('[data-spawned-child]').filter({ hasText: 'img-reader' });
    await row.waitFor();
    const child = (await row.getAttribute('data-spawned-child'))!;
    await page.locator(`[data-spawned-pane] [data-open-spawned-child="${child}"]`).tap();
    await screen.waitForSelector(`[data-session="${child}"] [data-tail]`);
    await screen.waitForText('words beside the child image');
    // The read's result is a closed disclosure, and its row previews the
    // result's text: the placeholder is what that row reads first.
    const summary = page.locator(`[data-session="${child}"] details > summary`).filter({ hasText: IMAGE_LINE });
    const box = await lineBox(screen, IMAGE_LINE, summary);
    expect(await summary.innerText()).toContain(IMAGE_LINE);
    expect(await screen.text()).not.toContain('iVBORw0KGgo');
    await expectScreenHolds(screen, IMAGE_LINE, box);
    const shot = await screen.shot('subagent-image-line', { fullPage: false });
    // Opened, the result reads the same line and the words beside it.
    await summary.tap();
    const opened = page.locator(`[data-session="${child}"] details[open] pre`).filter({ hasText: IMAGE_LINE });
    const openBox = await lineBox(screen, IMAGE_LINE, opened);
    await expectScreenHolds(screen, IMAGE_LINE, openBox);
    expect(await screen.text()).not.toContain('iVBORw0KGgo');
    const openShot = await screen.shot('subagent-image-line-open', { fullPage: false });
    console.log(`WebKit screenshots: ${shot} ${openShot}`);
  }, {}, { device: DEVICE });
}, 120_000);

runIf('an old stored refusal reads as one line', async () => {
  await deviceStory('subagent-content-refusal', async (stack, screen) => {
    const ownerId = await stack.startResident('refusal-row');
    await stack.waitForResidentSession(ownerId);
    await stack.emitRecord(ownerId, 'before the refusal');
    await stack.withControlPlaneStopped(({ traceDir }) => {
      const file = channelFile(traceDir, `trace/${ownerId}`);
      const lines = readFileSync(file, 'utf8').split('\n').filter((l) => l !== '');
      const last = JSON.parse(lines[lines.length - 1]!) as { seq: number; body: unknown };
      appendFileSync(file, `${JSON.stringify({
        ...last,
        seq: last.seq + 1,
        body: { type: 'native_adapter_refused', reason: 'native envelope or raw record exceeded the fixed byte limit' },
      })}\n`);
    });

    await screen.open();
    await openSession(screen, ownerId);
    await screen.waitForText('before the refusal');
    const box = await lineBox(screen, REFUSAL_LINE);
    expect(await screen.text()).not.toContain('unrecognised record');
    await expectScreenHolds(screen, REFUSAL_LINE, box);
    const shot = await screen.shot('refusal-line', { fullPage: false });
    console.log(`WebKit screenshot: ${shot}`);
  }, {}, { device: DEVICE });
}, 120_000);

// The operator's report: `Open native-<64 hex>` ran off the phone. A link to a
// child whose row this phone has not seen carries the child's id, and a
// native id is one 71-character word. Stored as the record a parent's
// delegation leaves, naming a child that is not in the activity map.
runIf('a link to a child named only by its long id stays on the phone', async () => {
  await deviceStory('subagent-content-child-link', async (stack, screen) => {
    const ownerId = await stack.startResident('long-link');
    await stack.waitForResidentSession(ownerId);
    await stack.emitRecord(ownerId, 'before the link');
    const childId = `native-${'22421f3571f1e9a6a006bdaa8b689222'.repeat(2)}`;
    expect(childId).toHaveLength(71);
    await stack.withControlPlaneStopped(({ traceDir }) => {
      const file = channelFile(traceDir, `trace/${ownerId}`);
      const lines = readFileSync(file, 'utf8').split('\n').filter((l) => l !== '');
      const last = JSON.parse(lines[lines.length - 1]!) as { seq: number; body: unknown };
      appendFileSync(file, `${JSON.stringify({
        ...last,
        seq: last.seq + 1,
        body: { type: 'tunel', subtype: 'native_delegation', item_id: 'd-long', thread_ids: [],
          child_ids: [childId], raw: {} },
      })}\n`);
    });

    await screen.open();
    await openSession(screen, ownerId);
    await screen.waitForText('before the link');
    const label = `Open ${childId}`;
    const link = screen.page.locator(`[data-open-spawned-child="${childId}"]`);
    const box = await lineBox(screen, label, link);
    expect(await link.innerText().then((t) => t.replace(/\s+/g, ''))).toBe(label.replace(/\s+/g, ''));
    expect(box.height, 'the link is a finger target').toBeGreaterThanOrEqual(FINGER);
    expect(box.height, 'the label wrapped onto more than one line').toBeGreaterThan(FINGER);
    // The button's own text is wholly inside the button: wrapped, not clipped.
    const spills = await link.evaluate((button) => button.scrollWidth > button.clientWidth + 0.5);
    expect(spills, 'the label spills out of its button').toBe(false);
    await expectScreenHolds(screen, label, box);
    const shot = await screen.shot('child-link-long-id', { fullPage: false });
    console.log(`WebKit screenshot: ${shot}`);
  }, {}, { device: DEVICE });
}, 120_000);

runIf('a message whose receipt is lost says delivery unknown, and the late receipt takes it away', async () => {
  await deviceStory('subagent-content-receipt', async (stack, screen) => {
    const modelId = await stack.startResident('receipt');
    await screen.open();
    await openSession(screen, modelId);
    await untilAnswered(stack, screen, modelId, 'still there');
    const page = screen.page;

    await page.evaluate(() => { window.receiptHold.armed = true; });
    await page.locator('[data-chat]').fill('are you there');
    await screen.slide('[data-send]');
    // The message did arrive: the resident answers it.
    await screen.waitForText('echo: are you there', 15_000);
    // The app's real deadline, waited once.
    await screen.waitForSelector('[data-chat-status="unknown"]', CHAT_RECEIPT_TIMEOUT_MS + RECEIPT_WAIT_MS);
    expect(await page.evaluate(() => window.receiptHold.held !== null), 'the receipt reached the app and was kept').toBe(true);

    const unknown = page.locator('[data-chat-status="unknown"]');
    expect(await unknown.innerText()).toBe(UNKNOWN_LINE);
    // A quiet grey line: no second copy of the words, no red mark, and drawn
    // in the muted grey rather than the halt colour.
    expect(await unknown.locator('.tbubble, .chat-fail').count()).toBe(0);
    expect(await page.getByText('are you there', { exact: true }).count(), 'the words are shown once').toBe(1);
    const [grey, red, colour] = await page.evaluate(() => {
      const probe = (value: string): string => {
        const span = document.createElement('span');
        span.style.color = value;
        document.body.appendChild(span);
        const drawn = getComputedStyle(span).color;
        span.remove();
        return drawn;
      };
      const line = document.querySelector('[data-chat-status="unknown"]')!;
      return [probe('var(--muted)'), probe('var(--halt)'), getComputedStyle(line).color];
    });
    expect(colour, 'the line is grey').toBe(grey);
    expect(colour).not.toBe(red);
    const close = await screen.box('[data-chat-status="unknown"] [data-dismiss]');
    expectOnPhone('its dismiss control', close);
    expect(close.height).toBeGreaterThanOrEqual(FINGER);
    expect(await screen.text()).not.toContain('Not delivered');
    expect(await page.locator('[data-chat]').inputValue(), 'the words were not put back').toBe('');
    const box = await lineBox(screen, UNKNOWN_LINE);
    await expectScreenHolds(screen, UNKNOWN_LINE, box);
    const before = await screen.shot('delivery-unknown', { fullPage: false });

    await page.evaluate(() => { window.receiptHold.releasing = true; });
    await screen.waitFor(() => page.evaluate(() => window.receiptHold.released), 'the kept receipt is handed over');
    // It said delivered, so the line goes.
    await screen.waitFor(async () => await screen.count('[data-chat-status]') === 0, 'the delivery unknown line goes');
    await screen.nextFrame();
    expect(await screen.text()).toContain('echo: are you there');
    expect(await page.locator('[data-chat]').inputValue()).toBe('');
    await screen.assertNoOverflow();
    const after = await screen.shot('late-receipt', { fullPage: false });
    console.log(`WebKit screenshots: ${before} ${after}`);
  }, {}, { device: DEVICE, initScript: installReceiptHold });
}, 120_000);
