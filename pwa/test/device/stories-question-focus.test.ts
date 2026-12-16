// A question card's note box keeps its focus in WebKit at iPhone metrics
// while the iOS keyboard's effects are emulated and while the phone redraws
// the open session for another resident's activity. On a phone a replaced
// field takes the keyboard with it: the operator tapped, saw the keyboard
// open, and saw it close again.
//
// What this can and cannot show: the tap is a real touch in WebKit and the
// focus it gives is real. The keyboard is not: `raiseKeyboard` shrinks and
// pans the visual viewport and dispatches its events, which is what the app
// reacts to. Whether iOS closes the keyboard when the focused field leaves the
// document is not observable here; that is the phone's behaviour, reported by
// the operator. A pass is `confirmed in simulator (WebKit, iPhone metrics)`.
import { test, expect, afterEach } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, HOME_SCREEN, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { EDGE_PX } from '../../src/views/session-tail.js';
import { RELOCK_FRAMES } from '../../src/views/viewport-lock.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

/** A phone keyboard's height, within the range `KEYBOARD_MIN_PX` describes. */
const KEYBOARD_PX = 300;

/** Enough replies, each a sent line and its echo, to fill more than the
 * keyboard's height below a lifted pane. */
const REPLIES_WHILE_TYPING = 12;

/** Count the activity maps the app decodes, so the story can wait for the
 * redraw one causes. The link is encrypted, so the count is taken where the
 * app turns a decrypted message into text (`decodeServer` in `wire.ts`). */
function countMaps(): void {
  const seen = { maps: 0 };
  (window as unknown as { seenMaps: typeof seen }).seenMaps = seen;
  const decode = TextDecoder.prototype.decode;
  TextDecoder.prototype.decode = function (this: TextDecoder, ...args: Parameters<TextDecoder['decode']>): string {
    const text = decode.apply(this, args);
    if (text.startsWith('{"op":"frame"') && text.includes('"type":"models"')) seen.maps += 1;
    return text;
  };
}

async function mapsSeen(screen: Screen): Promise<number> {
  return screen.page.evaluate(() => (window as unknown as { seenMaps: { maps: number } }).seenMaps.maps);
}

async function say(screen: Screen, text: string): Promise<void> {
  await screen.type('.composer .field textarea', text);
  await screen.slide('[data-send]');
}

async function focusState(screen: Screen): Promise<{ kept: boolean; focused: boolean; rebuilds: string | null; reason: string | null }> {
  return screen.page.evaluate(() => {
    const marked = (window as unknown as { tappedField?: HTMLInputElement }).tappedField;
    const tail = document.querySelector('[data-tail]');
    return {
      kept: marked?.isConnected === true,
      focused: marked !== undefined && document.activeElement === marked,
      rebuilds: tail?.getAttribute('data-tail-rebuilds') ?? null,
      reason: tail?.getAttribute('data-tail-rebuild') ?? null,
    };
  });
}

/** The note box against the pane's rows that the page is told it shows: the
 * part of `[data-tail]` inside the visible viewport. */
async function noteShown(screen: Screen, selector: string): Promise<{ ok: boolean; seen: string }> {
  return screen.page.evaluate((sel) => {
    const r = document.querySelector(sel)!.getBoundingClientRect();
    const pane = document.querySelector('[data-tail]') as HTMLElement;
    const inner = pane.getBoundingClientRect().top + pane.clientTop;
    const vv = window.visualViewport!;
    const top = Math.max(inner, vv.offsetTop);
    const bottom = Math.min(inner + pane.clientHeight, vv.offsetTop + vv.height);
    return {
      ok: r.top >= top - 1 && r.bottom <= bottom + 1,
      seen: `note box at [${Math.round(r.top)}, ${Math.round(r.bottom)}], pane rows shown [${Math.round(top)}, ${Math.round(bottom)}]`,
    };
  }, selector);
}

async function fromEnd(screen: Screen): Promise<number> {
  return screen.page.$eval('[data-tail]', (n) => n.scrollHeight - n.scrollTop - n.clientHeight);
}

const CARD = '[data-approval="walkthrough-req-6"]';
const NOTE = `${CARD} input[data-answer-note]`;

/** Ask the fixture for the three-question card and tap its note box, as a
 * finger does. Returns the focus state the tap left. */
async function askAndTapNote(screen: Screen): Promise<Awaited<ReturnType<typeof focusState>>> {
  // The fixture takes a message once its shim is up; retry until it echoes.
  await screen.waitFor(async () => {
    await say(screen, 'still there');
    try { await screen.waitForText('echo: still there', 4_000); return true; } catch { return false; }
  }, 'the resident to answer', 40_000);
  await say(screen, 'ask-three-questions');
  await screen.waitForSelector(NOTE, 30_000);

  await screen.page.locator(NOTE).first().scrollIntoViewIfNeeded();
  await screen.nextFrame();
  const box = await screen.box(NOTE);
  await screen.page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
  await screen.page.evaluate((sel) => {
    (window as unknown as { tappedField?: Element | null }).tappedField = document.querySelector(sel);
  }, NOTE);
  const tapped = await focusState(screen);
  expect(tapped.focused, 'the tap put the caret in the note box').toBe(true);
  return tapped;
}

/** Under the keyboard the note box comes inside the pane's visible rows. The
 * pane moves once it settles after the tap, through its position owner. */
async function noteRevealed(screen: Screen): Promise<void> {
  await screen.waitFor(async () => (await noteShown(screen, NOTE)).ok, 'the note box inside the pane\'s visible rows above the keyboard')
    .catch(async (e: Error) => { throw new Error(`${e.message}\n${(await noteShown(screen, NOTE)).seen}`); });
}

runIf('question-focus: a tapped note box keeps the caret through the keyboard and another resident speaking', async () => {
  await deviceStory('question-focus', async (stack, screen) => {
    const asker = await stack.startResident('asker');
    const other = await stack.startResident('chatter');
    const dir = path.join(stack.dir, 'work', 'asker');
    mkdirSync(dir, { recursive: true });
    writeFileSync(path.join(dir, 'plan.txt'), 'the plan\n');

    await screen.open();
    await screen.tap('asker');
    await screen.waitForSelector('[data-chat]', 30_000);

    // Look at a file the resident wrote and come back, as the operator
    // reading a resident's work does.
    await screen.page.locator('[data-open-files]').first().tap();
    await screen.waitForSelector('[data-entry="plan.txt"]');
    await screen.tap('plan.txt');
    await screen.waitForSelector('[data-file-back]');
    await screen.page.locator('[data-file-back]').first().tap();
    await screen.waitForSelector('[data-files-back="chat"]');
    await screen.page.locator('[data-files-back="chat"]').first().tap();
    await screen.waitForSelector('[data-open-last-file]');

    const tapped = await askAndTapNote(screen);

    await screen.raiseKeyboard(KEYBOARD_PX);
    await noteRevealed(screen);
    const raised = await focusState(screen);
    expect(raised, 'the keyboard opening redrew the trace or moved the caret').toEqual(tapped);
    await screen.shot('question-focus-keyboard', { fullPage: false });

    await screen.page.keyboard.type('after the freeze');
    const maps = await mapsSeen(screen);
    await stack.emitRecord(other, 'meanwhile, elsewhere');
    await screen.waitFor(async () => (await mapsSeen(screen)) > maps, 'an activity map after the other resident spoke', 20_000);
    await screen.nextFrame();
    const after = await focusState(screen);
    expect(after.rebuilds, `the trace was redrawn (${after.reason ?? 'no reason'}) under the note box`).toBe(tapped.rebuilds);
    expect(after.kept, 'the note box being typed in was taken off the screen').toBe(true);
    expect(after.focused, 'the note box lost the caret, which closes the keyboard on a phone').toBe(true);
    expect(await screen.page.locator(NOTE).first().inputValue()).toBe('after the freeze');

    // Replies reach the pane while the box is being typed in, more than the
    // keyboard going down gives back: the pane, lifted to show the box, does
    // not follow them.
    for (let i = 0; i < REPLIES_WHILE_TYPING; i++) await stack.emitRecord(asker, `while typing ${i}`);
    await screen.waitForText(`echo: while typing ${REPLIES_WHILE_TYPING - 1}`, 30_000);
    expect((await focusState(screen)).focused, 'the replies took the caret out of the note box').toBe(true);

    // The answer goes, the keyboard goes down, and the reply that follows is
    // followed: the pane is back at its newest.
    await screen.page.locator(`${CARD} [data-answer]`).first().tap();
    await screen.waitForSelector('[data-approval-resolved="walkthrough-req-6"]', 30_000);
    await screen.lowerKeyboard();
    await stack.emitRecord(asker, 'the reply after the answer');
    await screen.waitForText('the reply after the answer', 30_000);
    await screen.waitFor(async () => (await fromEnd(screen)) < EDGE_PX, 'the pane following the newest output after the answer');
  }, {}, { initScript: countMaps });
}, 240_000);

runIf('question-focus: a reader who scrolls back while answering keeps their place when the keyboard goes down', async () => {
  await deviceStory('question-focus-reader-scrolls-back', async (stack, screen) => {
    const asker = await stack.startResident('asker');
    await stack.waitForResidentSession(asker);
    for (let i = 0; i < 30; i++) await stack.emitRecord(asker, `earlier ${i}`);
    await screen.open();
    await screen.tap('asker');
    await screen.waitForText('echo: earlier 29', 30_000);
    await askAndTapNote(screen);
    await screen.raiseKeyboard(KEYBOARD_PX);
    await noteRevealed(screen);
    await screen.waitForScrollSettle('[data-tail]');

    // The reader goes back up the conversation to re-read something, then
    // puts the keyboard away.
    await screen.page.$eval('[data-tail]', (n) => { n.scrollTop -= 600; });
    await screen.waitForScrollSettle('[data-tail]');
    const reading = await screen.scrollTop('[data-tail]');
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await screen.lowerKeyboard();
    await screen.waitForScrollSettle('[data-tail]');
    await screen.frames(RELOCK_FRAMES + 1);
    expect(await fromEnd(screen), 'the keyboard going down took the reader to the newest').toBeGreaterThan(EDGE_PX);
    expect(await screen.scrollTop('[data-tail]'), 'the place being read moved').toBe(reading);
  });
}, 240_000);

/** How far a focused `.field`'s ring reaches outside it: a 2px outline at a
 * 2px offset (`.field:focus-within` in `app.css`). Written here rather than
 * taken from the lock, so a reveal that leaves too little room fails. */
const RING_PX = 4;

/** The ring of the `.field` holding `selector` against the pane's rows the
 * page is told it shows. */
async function ringShown(screen: Screen, selector: string): Promise<{ ok: boolean; seen: string }> {
  return screen.page.evaluate(({ sel, ring }) => {
    const r = document.querySelector(sel)!.closest('.field')!.getBoundingClientRect();
    const pane = document.querySelector('[data-tail]') as HTMLElement;
    const inner = pane.getBoundingClientRect().top + pane.clientTop;
    const vv = window.visualViewport!;
    const top = Math.max(inner, vv.offsetTop);
    const bottom = Math.min(inner + pane.clientHeight, vv.offsetTop + vv.height);
    return {
      ok: r.top - ring >= top - 0.5 && r.bottom + ring <= bottom + 0.5,
      seen: `ring at [${r.top - ring}, ${r.bottom + ring}], pane rows shown [${top}, ${bottom}]`,
    };
  }, { sel: selector, ring: RING_PX });
}

// At the Home Screen app's size a 397 reading leaves the pane about 61px
// under the bar, the switch, the composer and Stop. The note box's field is
// about 51px, so its ring fits only with less than the lock's full margin.
runIf('question-focus: at the Home Screen size the note box shows its whole ring above a 397 keyboard', async () => {
  await deviceStory('question-focus-ring', async (stack, screen) => {
    const asker = await stack.startResident('asker');
    await stack.waitForResidentSession(asker);
    for (let i = 0; i < 30; i++) await stack.emitRecord(asker, `earlier ${i}`);
    await screen.open();
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
    await screen.tap('asker');
    await screen.waitForText('echo: earlier 29', 30_000);
    await askAndTapNote(screen);
    await screen.applyReading({ height: 397, offsetTop: 0, scalePct: 100 });
    await screen.waitFor(async () => (await ringShown(screen, NOTE)).ok, 'the note box\'s ring inside the pane above the keyboard')
      .catch(async (e: Error) => { throw new Error(`${e.message}\n${(await ringShown(screen, NOTE)).seen}`); });
    await screen.waitForScrollSettle('[data-tail]');
    expect((await ringShown(screen, NOTE)).ok, (await ringShown(screen, NOTE)).seen).toBe(true);
    // Nothing is hidden to make the room.
    for (const sel of ['[data-chat]', '[data-send]', '.stop-slot', '[data-session-top]']) {
      expect(await screen.page.$eval(sel, (n) => n.getClientRects().length > 0), `${sel} is drawn`).toBe(true);
    }
    await screen.shot('question-focus-ring', { fullPage: false });

    // The keyboard goes down with the box left: the pane is back at its newest.
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await screen.lowerKeyboard();
    await screen.waitFor(async () => (await fromEnd(screen)) < EDGE_PX, 'the pane back at its newest with the keyboard down');
    await screen.shot('question-focus-ring-lowered', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 240_000);
