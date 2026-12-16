// Reproduce keyboard dismissal without a `visualViewport` event while fake
// media holds the permission result. Keyboard dismissal without a viewport event
// is confirmed in simulator (WebKit, iPhone metrics). The corresponding iOS
// permission-sheet sequence is inferred, because the real sheet requires a phone.
import { afterEach, expect, test } from 'vitest';
import { ACTION_TIMEOUT, deviceReady, deviceStory, teardownLiveDeviceStory, IPHONE_11_KEYBOARD, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { installDeviceDictationMedia } from './fake-dictation-media.js';
import { RELOCK_FRAMES } from '../../src/views/viewport-lock.js';

// A timeout can leave `deviceStory` suspended in an await before its `finally`
// runs. This hook provides teardown then. The SIGINT handler is registered
// by `deviceStory`. See `pwa/test/device/README.md`.
afterEach(async () => { await teardownLiveDeviceStory(); });
const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Allow focus, blur and settle relock callbacks to finish.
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

// Tap the microphone with permission unanswered after raising the keyboard.
// Let existing relock callbacks finish before simulating keyboard dismissal.
async function keyboardUpMicTapped(screen: Screen, name: string): Promise<void> {
  await screen.open();
  await screen.tap(name);
  await screen.page.locator('[data-chat]').waitFor({ timeout: ACTION_TIMEOUT });
  await screen.page.focus('[data-chat]');
  await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
  // The keyboard can move the button. Target it once stable and wait for
  // getUserMedia to hold the request before simulating the sheet.
  await screen.page.locator('[data-dictate]').click({ timeout: ACTION_TIMEOUT });
  await screen.page.waitForFunction(() => {
    const media = (window as unknown as { __dictationMedia: Partial<Media> }).__dictationMedia;
    return typeof media.grant === 'function' && typeof media.deny === 'function';
  }, undefined, { timeout: ACTION_TIMEOUT });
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

// A repeated microphone permission sheet moved the screen down, and allowing access
// did not restore it. Restore the session column after either permission answer.
// Compare the session column's top and bottom with
// the visible viewport after either permission answer.
for (const answer of ['grant', 'deny'] as const) {
  runIf(`the column returns to the visible region when the permission sheet settles (${answer})`, async () => {
    await deviceStory(`mic-panel-settle-${answer}`, async (stack, screen) => {
      await stack.startResident('alpha');
      await keyboardUpMicTapped(screen, 'alpha');

      await screen.dropKeyboardSilently();
      await screen.frames(DRAINED);
      const shifted = await placement(screen);
      // Require displacement before the permission answer so an earlier relock
      // cannot explain the eventual recovery.
      expect(shifted.top - shifted.vvTop, 'the sheet should have left the column displaced').toBeGreaterThan(100);
      await screen.shot('sheet-up-column-displaced');

      await screen.page.evaluate((a) => {
        (window as unknown as { __dictationMedia: Media }).__dictationMedia[a]();
      }, answer);
      await screen.frames(DRAINED);
      const after = await placement(screen);
      await screen.shot('sheet-answered');
      expectInVisibleRegion(after);
    }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia, initScriptArg: { holdPermission: true } });
  }, 180_000);
}

// Viewport values may update a frame or two after the permission answer,
// without another event. Exercise recovery from that ordering too.
runIf('a viewport that reports late is still caught', async () => {
  await deviceStory('mic-panel-late-viewport', async (stack, screen) => {
    await stack.startResident('alpha');
    await keyboardUpMicTapped(screen, 'alpha');

    // The getters are restored inside the page, two frames after the grant.
    // `Screen.dropKeyboardSilently` would restore them a round trip later,
    // and under load that falls outside the relock window this story tests.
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
  }, { asrMode: 'ordinary' }, { initScript: installDeviceDictationMedia, initScriptArg: { holdPermission: true } });
}, 180_000);
