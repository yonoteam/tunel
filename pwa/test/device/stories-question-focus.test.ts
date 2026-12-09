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
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

/** A phone keyboard's height, within the range `KEYBOARD_MIN_PX` describes. */
const KEYBOARD_PX = 300;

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

runIf('question-focus: a tapped note box keeps the caret through the keyboard and another resident speaking', async () => {
  await deviceStory('question-focus', async (stack, screen) => {
    await stack.startResident('asker');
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

    // The fixture takes a message once its shim is up; retry until it echoes.
    await screen.waitFor(async () => {
      await say(screen, 'still there');
      try { await screen.waitForText('echo: still there', 4_000); return true; } catch { return false; }
    }, 'the resident to answer', 40_000);

    const card = '[data-approval="walkthrough-req-6"]';
    const note = `${card} input[data-answer-note]`;
    await say(screen, 'ask-three-questions');
    await screen.waitForSelector(note, 30_000);

    await screen.page.locator(note).first().scrollIntoViewIfNeeded();
    await screen.nextFrame();
    const box = await screen.box(note);
    await screen.page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
    await screen.page.evaluate((sel) => {
      (window as unknown as { tappedField?: Element | null }).tappedField = document.querySelector(sel);
    }, note);
    const tapped = await focusState(screen);
    expect(tapped.focused, 'the tap put the caret in the note box').toBe(true);

    await screen.raiseKeyboard(KEYBOARD_PX);
    const raised = await focusState(screen);
    expect(raised, 'the keyboard opening redrew the trace or moved the caret').toEqual(tapped);
    await screen.shot('question-focus-keyboard');

    await screen.page.keyboard.type('after the freeze');
    const maps = await mapsSeen(screen);
    await stack.emitRecord(other, 'meanwhile, elsewhere');
    await screen.waitFor(async () => (await mapsSeen(screen)) > maps, 'an activity map after the other resident spoke', 20_000);
    await screen.nextFrame();
    const after = await focusState(screen);
    expect(after.rebuilds, `the trace was redrawn (${after.reason ?? 'no reason'}) under the note box`).toBe(tapped.rebuilds);
    expect(after.kept, 'the note box being typed in was taken off the screen').toBe(true);
    expect(after.focused, 'the note box lost the caret, which closes the keyboard on a phone').toBe(true);
    expect(await screen.page.locator(note).first().inputValue()).toBe('after the freeze');
    await screen.lowerKeyboard();
  }, {}, { initScript: countMaps });
}, 240_000);
