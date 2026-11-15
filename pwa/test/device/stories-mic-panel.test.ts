// Device stories about the session column after the microphone's permission
// sheet. The real sheet is phone-only; what it was measured to do to the page
// (confirmed in simulator, WebKit, iPhone metrics; the iOS step is inferred)
// is dismiss the keyboard with no `visualViewport` event at all, which
// `Screen.dropKeyboardSilently` reproduces, while the fake media holds the
// `getUserMedia` answer until the story gives it.
import { afterEach, expect, test } from 'vitest';
import { ACTION_TIMEOUT, deviceReady, deviceStory, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { installDeviceDictationMedia } from './fake-dictation-media.js';
import { RELOCK_FRAMES } from '../../src/views/session.js';

// A vitest timeout rejects the story's promise while `deviceStory`'s own
// `finally` is still parked mid-`await`, so that `finally` never runs and this
// hook is the only teardown that happens; `deviceStory` itself registers the
// SIGINT door. See `pwa/test/device/README.md`.
afterEach(async () => { await teardownLiveDeviceStory(); });
const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** The iPhone 11 portrait keyboard with its suggestion bar — the same number
 *  `viewport.test.ts` raises, for the same reason. */
const IPHONE_11_KEYBOARD = 336;

/** Every relock chain a focus, blur or settle started has run out by then. */
const DRAINED = RELOCK_FRAMES + 2;

type Media = { grant(): void; deny(): void };

async function placement(screen: Screen) {
  return screen.page.evaluate(() => {
    const column = document.querySelector('[data-session]') as HTMLElement | null;
    if (!column) throw new Error('no [data-session] on screen');
    const r = column.getBoundingClientRect();
    const vv = window.visualViewport!;
    return { top: r.top, bottom: r.bottom, vvTop: vv.offsetTop, vvHeight: vv.height };
  });
}

/** Steps shared by both stories: a session open, the composer focused, the
 *  keyboard up, the microphone held with its permission still unanswered,
 *  and every relock that began on the way drained. */
async function keyboardUpMicHeld(screen: Screen, name: string): Promise<void> {
  await screen.open();
  await screen.tap(name);
  await screen.page.locator('[data-chat]').waitFor({ timeout: ACTION_TIMEOUT });
  await screen.page.focus('[data-chat]');
  await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
  const mic = await screen.box('[data-dictate]');
  await screen.page.mouse.move(mic.x + mic.width / 2, mic.y + mic.height / 2);
  await screen.page.mouse.down();
  await screen.frames(DRAINED);
}

function expectInVisibleRegion(p: Awaited<ReturnType<typeof placement>>): void {
  expect(
    Math.abs(p.top - p.vvTop),
    `the column's top is ${Math.round(p.top - p.vvTop)}px from the top of the visible region`,
  ).toBeLessThanOrEqual(1);
  expect(
    Math.abs(p.bottom - (p.vvTop + p.vvHeight)),
    `the column's bottom is ${Math.round(p.bottom - (p.vvTop + p.vvHeight))}px from the bottom of the visible region`,
  ).toBeLessThanOrEqual(2);
}

// Operator, 2026-10-28: "if that permission appears again, the screen goes down again" …
// "tapping allow does not move the screen back up".
// Quantity: column.getBoundingClientRect().top − visualViewport.offsetTop (and the bottom against
// offsetTop + height) after the permission sheet comes and goes.
for (const answer of ['grant', 'deny'] as const) {
  runIf(`the column returns to the visible region when the permission sheet settles (${answer})`, async () => {
    await deviceStory(`mic-panel-settle-${answer}`, async (stack, screen) => {
      await stack.startResident('alpha');
      await keyboardUpMicHeld(screen, 'alpha');

      // The sheet arrives: the keyboard is gone and the page heard nothing.
      await screen.dropKeyboardSilently();
      await screen.frames(DRAINED);
      const shifted = await placement(screen);
      // Precondition: nothing so far has put the column back, so whatever
      // does below is the permission answer and nothing else.
      expect(shifted.top - shifted.vvTop, 'the sheet should have left the column displaced').toBeGreaterThan(100);
      await screen.shot('sheet-up-column-displaced');

      await screen.page.evaluate((a) => {
        (window as unknown as { __dictationMedia: Media }).__dictationMedia[a]();
      }, answer);
      await screen.frames(DRAINED);
      const after = await placement(screen);
      await screen.shot('sheet-answered');
      expectInVisibleRegion(after);
      await screen.page.mouse.up();
    }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia, initScriptArg: { holdPermission: true } });
  }, 180_000);
}

// Same report. iOS may report the viewport's numbers a frame or two after the
// event that changed them, so the answer arrives while the old numbers still
// stand and the new ones land later with no event of their own.
runIf('a viewport that reports late is still caught', async () => {
  await deviceStory('mic-panel-late-viewport', async (stack, screen) => {
    await stack.startResident('alpha');
    await keyboardUpMicHeld(screen, 'alpha');

    await screen.page.evaluate(() => new Promise<void>((resolve) => {
      (window as unknown as { __dictationMedia: Media }).__dictationMedia.grant();
      requestAnimationFrame(() => requestAnimationFrame(() => {
        const vv = window.visualViewport as unknown as Record<string, unknown>;
        delete vv['height'];
        delete vv['offsetTop'];
        delete vv['pageTop'];
        resolve();
      }));
    }));
    await screen.frames(DRAINED);
    const after = await placement(screen);
    await screen.shot('late-viewport-answered');
    expectInVisibleRegion(after);
    await screen.page.mouse.up();
  }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia, initScriptArg: { holdPermission: true } });
}, 180_000);
