// Keep viewport stubs separate from ordinary geometry stories. They reproduce
// iPhone viewport conditions that this simulator cannot generate through
// real pinch or resume gestures. Separation prevents a stubbed condition
// from being mistaken for a reproduced phone gesture.
import { test, expect, afterEach } from 'vitest';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, stubViewport, HOME_SCREEN, IPHONE_11_KEYBOARD, type Screen } from './screen.js';
import { DEVICE_DIST, type Stack } from '../walkthrough/server.js';
import { deviceCanRun } from './prerequisites.js';
import { EDIT_MAX_BYTES, moveReader, openFiles, proseFixture, seed, settled } from './reader-fixtures.js';
import { pdfFixture } from '../helpers/pdf-fixture.js';
import { killFound } from '../helpers/found-process.js';
import { EDGE_PX } from '../../src/views/session-tail.js';
import { OFFSET_HOLD_MS, RELOCK_FRAMES } from '../../src/views/viewport-lock.js';

// A timeout can leave `deviceStory` suspended in an await before its `finally`
// runs. This hook provides teardown then. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

// Use a simulated visible height well below the 715px layout viewport.
// This distinguishes sizing against visible area from sizing against CSS height.
const PRETEND_VISIBLE_H = 380;

// The lock follows an offset only once it has stood for `OFFSET_HOLD_MS`,
// timed by the frames' own timestamps. A story that measures under an offset
// first waits for the lock to have written it (`offsetWritten`), so no story
// assumes a frame rate.

/** Wait until the lock has written the offset the viewport now reports, on
 * whichever element it holds, then for one drawn frame after it. Zero is
 * written at once. */
async function offsetWritten(screen: Screen, what: string): Promise<void> {
  await screen.waitFor(() => screen.page.evaluate(() => {
    const y = window.visualViewport!.offsetTop;
    if (y === 0) return true;
    return ['#app', '#app > .session-column', '#app > .files-column']
      .some((sel) => document.querySelector<HTMLElement>(sel)?.style.transform === `translateY(${y}px)`);
  }), `the lock to write the offset ${what}`);
  await screen.nextFrame();
}

// Stub the reported visual height (offset 0, scale 1), leaving app rendering
// intact. A visible viewport shorter than the layout viewport reproduces the
// distinction needed after resume or pinch. This engine cannot generate it
// directly: mobile WebKit rejects `mouse.wheel`, touchscreen supports only
// taps, and changing viewport meta scale was measured to leave client height,
// visual height and scale unchanged.
// The resulting geometry checks whether the app follows the reported visual
// viewport. They do not establish that phone resume or pinch behavior is fixed.
async function pretendVisibleViewportShrinks(screen: Screen, height: number): Promise<void> {
  await screen.applyReading({ height, offsetTop: 0, scalePct: 100 });
}

async function paneMetrics(screen: Screen) {
  return screen.page.$eval('[data-tail]', (node) => {
    const el = node as HTMLElement;
    const r = el.getBoundingClientRect();
    return {
      clientHeight: el.clientHeight,
      scrollHeight: el.scrollHeight,
      top: r.top,
      bottom: r.bottom,
      scrollable: el.scrollHeight > el.clientHeight,
      layoutViewport: document.documentElement.clientHeight,
    };
  });
}

runIf('the trace pane is sized by what the reader can see, not by the CSS viewport', async () => {
  await deviceStory('pane-follows-visible-viewport', async (stack, screen) => {
    const modelId = await stack.startResident('viewy');
    await screen.open();
    await screen.tap('viewy');
    // Force overflow so a pane that merely fits a short conversation cannot pass.
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 40; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.waitForText('line 39', 30_000);

    // First check the matching-viewport case to reject solutions that collapse
    // the pane or disable scrolling.
    const rest = await paneMetrics(screen);
    const visibleAtRest = await screen.page.evaluate(() => window.visualViewport!.height);
    expect(rest.layoutViewport).toBe(visibleAtRest);
    // The pane gets space remaining after fixed controls. Require a substantial
    // visible scroll area without duplicating the layout calculation.
    expect(rest.clientHeight).toBeGreaterThan(visibleAtRest * 0.25);
    expect(rest.bottom).toBeLessThanOrEqual(visibleAtRest + 1);
    expect(rest.scrollable).toBe(true);

    // Keep CSS height at 715px while reported visual height becomes 380px.
    // A `55vh` pane remeasures on layout-viewport changes, but measures the wrong
    // viewport here: about 393px instead of the visible-height-based 209px.
    await pretendVisibleViewportShrinks(screen, PRETEND_VISIBLE_H);
    const shrunk = await paneMetrics(screen);

    // Require unchanged layout height so shrinking the entire page cannot
    // explain the result.
    expect(shrunk.layoutViewport).toBe(rest.layoutViewport);

    // The `.session-column > *{flex:none}` rule keeps other children at their
    // sizes, so the pane must shrink with the visible viewport.
    expect(shrunk.clientHeight).toBeLessThan(rest.clientHeight);
    // Require nonzero height so hiding the pane cannot satisfy the shrink check.
    expect(shrunk.clientHeight).toBeGreaterThan(0);
    // A pane ending below the visible region also puts its newest records and
    // the composer and Stop below the visible screen.
    expect(shrunk.bottom).toBeLessThanOrEqual(PRETEND_VISIBLE_H);

    // Require native scrolling to work after the resize, beyond reporting a height.
    expect(shrunk.scrollable).toBe(true);
    const before = await screen.scrollTop('[data-tail]');
    // Two equal samples can occur before keyboard-scroll animation starts, as
    // measured across identical calls on the same build. Poll for movement
    // rather than relying on `scrollBy`'s early stable return value.
    await screen.scrollBy('[data-tail]', -600);
    await expect
      .poll(() => screen.scrollTop('[data-tail]'), { timeout: 5_000, interval: 100 })
      .toBeLessThan(before);

    await screen.shot('pane-follows-visible-viewport');
  });
}, 180_000);

async function columnMetrics(screen: Screen) {
  return screen.page.evaluate((edge) => {
    const rect = (sel: string) => {
      const e = document.querySelector(sel);
      if (!e) throw new Error(`no ${sel} on screen`);
      return e.getBoundingClientRect();
    };
    const tail = document.querySelector('[data-tail]') as HTMLElement;
    return {
      barTop: rect('[data-session-top]').top,
      barBottom: rect('[data-session-top]').bottom,
      columnTop: rect('[data-session]').top,
      columnBottom: rect('[data-session]').bottom,
      // Measure the control edge as well as the column. A contained column can
      // still leave the reported grey gap beneath its last control.
      stopBottom: rect('.stop-slot').bottom,
      tailHeight: tail.clientHeight,
      tailScrollable: tail.scrollHeight > tail.clientHeight,
      tailAtBottom: tail.scrollHeight - tail.scrollTop - tail.clientHeight < edge,
      visible: window.visualViewport!.height,
    };
  }, EDGE_PX);
}

// The operator reported a header above the visible screen and a grey gap
// between the sliders and keyboard. Require the header at the visible top
// and the Stop slot at the keyboard boundary.
runIf('the keyboard leaves the top anchored to the top and the sliders on the keyboard', async () => {
  await deviceStory('keyboard-anchored', async (stack, screen) => {
    const modelId = await stack.startResident('typey');
    await screen.open();
    await screen.tap('typey');
    // Force conversation overflow so pane sizing cannot pass incidentally
    // with only two short records.
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 30; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.waitForText('line 29', 30_000);

    const rest = await columnMetrics(screen);
    expect(rest.columnTop).toBeGreaterThanOrEqual(-1);
    expect(rest.columnTop).toBeLessThanOrEqual(1);
    expect(Math.abs(rest.columnBottom - rest.visible)).toBeLessThanOrEqual(2);
    expect(Math.abs(rest.stopBottom - rest.visible)).toBeLessThanOrEqual(2);
    expect(rest.tailScrollable).toBe(true);

    // Simulate both the 336px reduction in visual height and iOS scrolling
    // to expose the focused composer using its focus-time geometry.
    await screen.page.focus('[data-chat]');
    const vis = await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
    await offsetWritten(screen, 'under the keyboard');
    const typing = await columnMetrics(screen);
    await screen.shot('keyboard-anchored', { fullPage: false });

    expect(
      typing.barTop,
      `the top of the screen is ${Math.round(vis.visibleTop - typing.barTop)}px beyond the top of the phone`,
    ).toBeGreaterThanOrEqual(vis.visibleTop - 1);
    expect(typing.barTop).toBeLessThanOrEqual(vis.visibleTop + 2);

    // Measure the Stop slot edge against the keyboard boundary. The column
    // rectangle alone cannot detect an internal gap beneath the controls.
    expect(
      typing.stopBottom,
      `${Math.round(vis.visibleBottom - typing.stopBottom)}px of dead space between the sliders and the keyboard`,
    ).toBeGreaterThanOrEqual(vis.visibleBottom - 2);
    expect(
      typing.stopBottom,
      `the controls run ${Math.round(typing.stopBottom - vis.visibleBottom)}px under the keyboard`,
    ).toBeLessThanOrEqual(vis.visibleBottom + 2);

    // Shrinking the pane must preserve scrolling and the bottom-pinned view
    // of newest records.
    expect(typing.tailHeight).toBeGreaterThan(40);
    expect(typing.tailScrollable).toBe(true);
    expect(typing.tailAtBottom, 'the pane shrank away from the newest records').toBe(true);

    // Remove home-indicator clearance when the keyboard covers that edge. Check
    // computed padding rather than an implementation flag. WebKit resolves safe-area
    // insets to zero here, so only removal of the slot's 12px is measured. The
    // phone reported about 34px of grey space. Its inset contribution requires
    // a phone check.
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'the slot still reserves bottom clearance while the keyboard covers it — grey band between the sliders and the keys',
    ).toBe(0);

    // Dismissing the keyboard must restore full-screen anchoring.
    await screen.lowerKeyboard();
    const after = await columnMetrics(screen);
    // An indicator-covered flag left set would silently remove that spacing.
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'the bottom clearance did not come back with the keyboard gone',
    ).toBeGreaterThanOrEqual(12);

    // Pinch zoom reduces reported height by scale without covering the home
    // indicator. Preserve clearance instead of classifying that shrink as a keyboard.
    const layoutH = await screen.page.evaluate(() => document.documentElement.clientHeight);
    await screen.applyReading({ height: layoutH / 2, offsetTop: 0, scalePct: 200 });
    expect(
      parseFloat(await screen.computed('.stop-slot', 'padding-bottom')),
      'a pinch was mistaken for a keyboard and the clearance removed',
    ).toBeGreaterThanOrEqual(12);
    await screen.lowerKeyboard();
    expect(after.columnTop).toBeGreaterThanOrEqual(-1);
    expect(after.columnTop).toBeLessThanOrEqual(1);
    expect(Math.abs(after.columnBottom - after.visible)).toBeLessThanOrEqual(2);
    expect(Math.abs(after.stopBottom - after.visible)).toBeLessThanOrEqual(2);
    expect(after.tailScrollable).toBe(true);
  });
}, 180_000);

// Every screen hands its root to the conversation's viewport lock, and only
// that root carries the lock's writes. The stubs change what the page is told
// and nothing else, so this shows that every screen receives the
// conversation's writes. It does not show that those writes repair a phone
// after a turn: that is confirmed in simulator (WebKit, iPhone metrics) at
// most, and the phone check decides it.
type Locked = { root: string; height: string; transform: string; covered: boolean };

/** Only the places a lock write could be: the page, the frame, the root, and
 * a column child of the root. */
function lockedOn(screen: Screen): Promise<Locked[]> {
  return screen.page.evaluate(() =>
    ['html', 'body', '#app', '#app > .session-column', '#app > .files-column']
      .map((sel) => [sel, document.querySelector<HTMLElement>(sel)] as const)
      .filter(([, n]) => n && (n.style.height !== '' || n.style.transform !== '' || n.hasAttribute('data-bottom-covered')))
      .map(([sel, n]) => ({ root: sel, height: n!.style.height, transform: n!.style.transform, covered: n!.hasAttribute('data-bottom-covered') })));
}

const OFFSET = 59;
const HOME_H = 896;
// The phone's taller-layout case at this screen's size: offset 59, visible
// height the rest of the screen.
const UNDER_OFFSET = (root: string): Locked[] =>
  [{ root, height: `${HOME_H - OFFSET}px`, transform: `translateY(${OFFSET}px)`, covered: false }];

async function centre(screen: Screen, selector: string): Promise<{ x: number; y: number }> {
  return screen.page.evaluate((sel) => {
    const e = document.querySelector(sel);
    if (!e) throw new Error(`no ${sel} on screen`);
    const r = e.getBoundingClientRect();
    return { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 };
  }, selector);
}

/** Under the keyboard stub with `focus` focused, then under the offset stub,
 * `root` alone carries the writes, and they are the conversation's: the
 * visible height, the pan as a translation, and the covered bottom only under
 * the keyboard. The control `focus` names lies inside the rows the phone is
 * modeled to show. Leaves the offset in place for the caller. */
async function lockedLikeTheConversation(screen: Screen, label: string, root: string, focus: string): Promise<void> {
  await screen.page.focus(focus);
  const seen = await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
  await offsetWritten(screen, `${label} under a keyboard`);
  expect(await lockedOn(screen), `${label} under a keyboard`).toEqual([{
    root, height: `${seen.visibleBottom - seen.visibleTop}px`,
    transform: seen.visibleTop === 0 ? '' : `translateY(${seen.visibleTop}px)`, covered: true,
  }]);
  const field = await screen.page.evaluate((sel) => {
    const r = document.querySelector(sel)!.getBoundingClientRect();
    return { top: r.top, bottom: r.bottom };
  }, focus);
  expect(field.top, `${label}: ${focus} is above the rows the keyboard leaves`).toBeGreaterThanOrEqual(seen.visibleTop - 1);
  expect(field.bottom, `${label}: ${focus} is under the keyboard`).toBeLessThanOrEqual(seen.visibleBottom + 1);
  await screen.lowerKeyboard();
  await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await screen.leaveViewportOffset(OFFSET, HOME_H - OFFSET);
  await offsetWritten(screen, `${label} under an offset`);
  expect(await lockedOn(screen), `${label} under an offset`).toEqual(UNDER_OFFSET(root));
}

type Rect = [number, number, number, number];

/** The bar and its Back, rounded to whole pixels. */
function barRects(screen: Screen): Promise<{ bar: Rect | null; back: Rect | null }> {
  return screen.page.evaluate(() => {
    const rect = (e: Element | null): [number, number, number, number] | null => {
      if (!e) return null;
      const r = e.getBoundingClientRect();
      return [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)];
    };
    const bars = Array.from(document.querySelectorAll('#app [data-session-top]'))
      .filter((b) => b.getClientRects().length > 0);
    const bar = bars[0] ?? null;
    return { bar: rect(bar), back: bar ? rect(bar.querySelector(':scope > .back-btn')) : null };
  });
}

/** Scroll every scroller on the screen, `#app` included, to its end. The
 * first position each had is kept on the page for `restoreScrollers`. */
function scrollersToEnd(screen: Screen): Promise<number> {
  return screen.page.evaluate(() => {
    const w = window as unknown as { __kept?: Map<HTMLElement, number> };
    const kept = w.__kept ??= new Map();
    const scrollers = [document.querySelector('#app') as HTMLElement,
      ...Array.from(document.querySelectorAll<HTMLElement>('#app *'))]
      .filter((e) => e.scrollHeight > e.clientHeight);
    for (const e of scrollers) {
      if (!kept.has(e)) kept.set(e, e.scrollTop);
      e.scrollTop = e.scrollHeight;
    }
    return scrollers.length;
  });
}

async function restoreScrollers(screen: Screen): Promise<void> {
  await screen.page.evaluate(() => {
    const w = window as unknown as { __kept?: Map<HTMLElement, number> };
    for (const [e, top] of w.__kept ?? []) e.scrollTop = top;
    delete w.__kept;
  });
  await screen.nextFrame();
}

/** The conversation's bar on every screen: `[0, 0, width, 45]`, with Back
 * (where the screen has one) at x 6, y 0. It stays there with every scroller
 * on the screen at its end, under a keyboard reading of 397 with the
 * scrollers at their end again, and once the reading is lowered with them
 * left where they are. The scrollers are put back before returning. */
async function barLikeTheConversation(screen: Screen, label: string, hasBack = true): Promise<void> {
  const width = screen.page.viewportSize()!.width;
  const check = async (when: string) => {
    const { bar, back } = await barRects(screen);
    expect.soft(bar, `${label} ${when}: the bar`).toEqual([0, 0, width, 45]);
    if (hasBack) expect.soft(back?.slice(0, 2), `${label} ${when}: Back`).toEqual([6, 0]);
  };
  await check('at rest');
  let n = await scrollersToEnd(screen);
  await screen.nextFrame();
  await check(`with ${n} scrollers at their end`);
  await screen.applyReading({ height: 397, offsetTop: 0, scalePct: 100 });
  n = await scrollersToEnd(screen);
  await screen.nextFrame();
  await check(`under a keyboard reading of 397, ${n} scrollers at their end`);
  await screen.lowerKeyboard();
  await check('with the keyboard lowered and the scrollers left');
  await restoreScrollers(screen);
}

/** The same found conversation the diagnostics story opens: a transcript the
 * fake harness reports as its own child. */
const FOUND_SESSION = '3b9f2c1e-7a4d-4e8b-9c0f-5a6b7c8d9e01';

runIf('every screen is sized and placed by the same lock as the conversation', async () => {
  await deviceStory('one-lock-every-screen', async (stack, screen) => {
    const owner = await stack.startResident('turny');
    await stack.waitForResidentSession(owner);
    seed(stack.dir, 'turny', { 'paper.pdf': pdfFixture(2, 'paper'), 'notes.txt': 'a short note\n' });
    const project = path.join(stack.dir, 'projects', '-x-y');
    mkdirSync(project, { recursive: true });
    const sample = JSON.parse(readFileSync(path.join(__dirname, '../walkthrough/fixtures/found-transcript.jsonl'), 'utf8').split('\n')[1]!);
    writeFileSync(path.join(project, `${FOUND_SESSION}.jsonl`), JSON.stringify({
      ...sample, cwd: path.join(stack.dir, 'work', 'turny'), sessionId: FOUND_SESSION,
    }) + '\n');
    const pidFile = path.join(stack.dir, 'found-one-lock.pid');
    try {
      await stack.emitRecord(owner, `found ${FOUND_SESSION} ${pidFile}`);

      // Pairing, before the device is enrolled: drawn by main(), locked there.
      await screen.open({ unpaired: true });
      expect(screen.page.viewportSize()).toEqual({ width: 414, height: HOME_H });
      await screen.leaveViewportOffset(OFFSET, HOME_H - OFFSET);
      await offsetWritten(screen, 'pairing under an offset');
      expect(await lockedOn(screen), 'pairing under an offset').toEqual(UNDER_OFFSET('#app'));
      await screen.lowerKeyboard();
      await screen.page.locator('[data-pair-fallback]').tap();
      await screen.waitForSelector('[data-pairing="paste"]');
      await screen.page.locator('[data-pair-name]').fill('Spare iPad');
      await screen.page.locator('[data-pair-text]').fill(stack.pairUrl());
      await screen.page.locator('[data-pair-submit]').tap();
      await screen.page.waitForSelector('[data-pairing]', { state: 'detached' });
      await screen.waitForSelector('[data-open-settings]');
      const page = screen.page;

      // The conversation, whose writes every other screen must equal.
      await screen.tap('turny');
      await screen.waitForSelector('[data-chat]');
      await barLikeTheConversation(screen, 'the conversation');
      await lockedLikeTheConversation(screen, 'the conversation', '#app > .session-column', '[data-chat]');
      await screen.lowerKeyboard();

      // A found conversation has the conversation's class.
      await page.locator('[data-session-pane="spawned"]').tap();
      await page.locator('[data-open-found]').first().tap();
      await page.locator('[data-found-tail]').waitFor();
      await barLikeTheConversation(screen, 'a found conversation');
      await lockedLikeTheConversation(screen, 'a found conversation', '#app > .session-column', '[data-back]');
      await screen.lowerKeyboard();
      await page.locator('[data-back]').tap();
      await page.locator('[data-pane="spawned"]').waitFor();
      await page.locator('[data-back]').tap();
      await page.locator('[data-pane="conversation"]').waitFor();

      // The explorer, with its path field focused for the keyboard.
      await openFiles(screen);
      await barLikeTheConversation(screen, 'the explorer');
      await lockedLikeTheConversation(screen, 'the explorer', '#app > .files-column', '[data-files-path]');
      await screen.lowerKeyboard();

      // The PDF preview: Back is tapped where it is drawn under the offset.
      await screen.waitForText('paper.pdf');
      await page.locator('[data-entry="paper.pdf"] .rowhit').tap();
      await screen.waitForSelector('[data-preview-back]');
      await barLikeTheConversation(screen, 'the PDF preview');
      await lockedLikeTheConversation(screen, 'the PDF preview', '#app > .files-column', '[data-preview-back]');
      let at = await centre(screen, '[data-preview-back]');
      await page.touchscreen.tap(at.x, at.y);
      await screen.waitForSelector('[data-files-shell]');
      await screen.lowerKeyboard();

      // The editor, its text focused.
      await screen.waitForText('notes.txt');
      await screen.tap('notes.txt');
      await screen.waitForSelector('[data-editor-host] .cm-content');
      await barLikeTheConversation(screen, 'the editor');
      await lockedLikeTheConversation(screen, 'the editor', '#app > .files-column', '[data-editor-host] .cm-content');
      await screen.lowerKeyboard();
      await page.locator('[data-file-back]').tap();
      await screen.waitForSelector('[data-files-shell]');
      await page.locator('[data-files-back]').tap();
      await screen.waitForSelector('[data-session]');
      await page.locator('[data-back]').tap();
      await screen.waitForSelector('[data-open-settings]');

      // The workspace list holds no text field; a focused control raises the stub.
      await barLikeTheConversation(screen, 'the workspace list', false);
      await lockedLikeTheConversation(screen, 'the workspace list', '#app > .session-column', '[data-open-settings]');
      await screen.lowerKeyboard();

      // Settings: Back is tapped where it is drawn under the offset.
      await page.locator('[data-open-settings]').tap();
      await screen.waitForSelector('[data-settings-back]');
      await barLikeTheConversation(screen, 'Settings');
      await lockedLikeTheConversation(screen, 'Settings', '#app > .session-column', '[data-settings-back]');
      await screen.shot('settings-under-offset', { fullPage: false });
      at = await centre(screen, '[data-settings-back]');
      await page.touchscreen.tap(at.x, at.y);
      await screen.waitForSelector('[data-open-settings]');
      await screen.lowerKeyboard();

      // The launch browser, its launch name focused.
      await page.locator('[data-new-resident]').first().tap();
      await screen.waitForSelector('[data-resident-name]');
      await barLikeTheConversation(screen, 'the launch browser');
      await lockedLikeTheConversation(screen, 'the launch browser', '#app > .session-column', '[data-resident-name]');
      await screen.lowerKeyboard();
      await page.locator('[data-close-browser]').tap();
      await screen.waitForSelector('[data-open-settings]');

      // Back on the conversation, `#app` was left clean.
      await screen.tap('turny');
      await screen.waitForSelector('[data-chat]');
      const last = await lockedOn(screen);
      expect(last.map((l) => l.root)).toEqual(['#app > .session-column']);
    } finally {
      killFound(pidFile);
    }
  }, { foundScan: true }, HOME_SCREEN);
}, 240_000);

/** A marker word's place in `pane`, read from the text itself: each match of
 * `pattern` inside `scope`, as a Range, with its first line's top relative to
 * the pane's top edge and the line height there. */
interface Marker { word: string; top: number; line: number }
async function markers(screen: Screen, pane: string, scope: string, pattern: string): Promise<Marker[]> {
  return screen.page.evaluate(({ pane, scope, pattern }) => {
    const p = document.querySelector(pane) as HTMLElement;
    const edge = p.getBoundingClientRect().top + p.clientTop;
    const found: { word: string; top: number; line: number }[] = [];
    for (const root of p.querySelectorAll(scope)) {
      const walk = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
      for (let n = walk.nextNode() as Text | null; n; n = walk.nextNode() as Text | null) {
        for (const m of n.data.matchAll(new RegExp(pattern, 'g'))) {
          const range = document.createRange();
          range.setStart(n, m.index);
          range.setEnd(n, m.index + m[0].length);
          const rect = range.getClientRects()[0];
          if (!rect) continue;
          const line = parseFloat(getComputedStyle(n.parentElement!).lineHeight) || rect.height;
          found.push({ word: m[0], top: rect.top - edge, line });
        }
      }
    }
    return found;
  }, { pane, scope, pattern });
}

/** Scroll `pane` so `word` is on its first line, a pixel or two below the
 * top, and wait for the scroll to settle. Returns the marker as placed. */
async function bringToTop(screen: Screen, pane: string, scope: string, pattern: string, word: string): Promise<Marker> {
  const find = async () => (await markers(screen, pane, scope, pattern)).find((m) => m.word === word);
  const was = await find();
  if (!was) throw new Error(`${word} is not drawn in ${pane}`);
  await screen.page.$eval(pane, (node, delta) => new Promise<void>((resolve) => {
    const el = node as HTMLElement;
    const before = el.scrollTop;
    el.addEventListener('scroll', () => resolve(), { once: true });
    el.scrollTop += delta;
    if (el.scrollTop === before) resolve();
  }), was.top - 2);
  await screen.waitForScrollSettle(pane);
  const first = (await markers(screen, pane, scope, pattern)).filter((m) => m.top >= 0).sort((a, b) => a.top - b.top)[0];
  expect(first?.word, `${word} is the first marker at the top of ${pane}`).toBe(word);
  expect(first!.top, `${word} is on the first line`).toBeLessThan(first!.line);
  return first!;
}

/** After a turn: `was.word` is again within two lines of the pane's top. */
async function keptAt(screen: Screen, pane: string, scope: string, pattern: string, was: Marker): Promise<boolean> {
  const m = (await markers(screen, pane, scope, pattern)).find((x) => x.word === was.word);
  return m !== undefined && m.top >= -was.line && m.top <= 2 * was.line;
}

async function fromEnd(screen: Screen, pane: string): Promise<number> {
  return screen.page.$eval(pane, (n) => n.scrollHeight - n.scrollTop - n.clientHeight);
}

const FILLER = 'The reader keeps reading while the phone turns and the text wraps again at its new width, '
  + 'line after line, so a long sentence like this one takes several lines on a narrow screen and fewer on a wide one';

/** One reply in three parts that re-wrap by different amounts: prose, a code
 * block that scrolls sideways and does not wrap, and prose whose paragraphs
 * open with a bold lead and carry their marker in the plain prose below it. */
function longReply(): string {
  const mark = (n: number) => `MARK-${String(n).padStart(2, '0')}`;
  const first = Array.from({ length: 6 }, (_, i) => `${mark(i + 1)} ${FILLER}.`);
  const code = Array.from({ length: 12 }, (_, i) => `${mark(i + 7)} const value_${i} = compute_the_${i}_value(with_a_long_argument, and_another_one, and_one_more);`);
  const second = Array.from({ length: 6 }, (_, i) => `**Lead ${i + 1}.** ${FILLER}, ${mark(i + 19)} ${FILLER}.`);
  return [first.join('\n\n'), `\`\`\`\n${code.join('\n')}\n\`\`\``, second.join('\n\n')].join('\n\n');
}

const TAIL = '[data-tail]';
const REPLY = '[data-role="assistant"] .tbubble';
const MARK = 'MARK-\\d\\d';
const READER = '[data-reader-scroll]';
const LINE = 'paragraph \\d+ of';

runIf('a turn keeps the text being read in a conversation and in a file', async () => {
  await deviceStory('turn-keeps-place', async (stack, screen) => {
    const modelId = await stack.startResident('turny');
    await stack.waitForResidentSession(modelId);
    const prose = proseFixture(EDIT_MAX_BYTES + 64 * 1024);
    seed(stack.dir, 'turny', { 'notes.md': prose });
    for (let i = 0; i < 30; i++) await stack.emitRecord(modelId, `short record ${i}`);
    await stack.emitRecord(modelId, longReply());
    await screen.open();
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: HOME_H });
    await screen.tap('turny');
    await screen.waitFor(async () => (await markers(screen, TAIL, REPLY, MARK)).length === 24, 'the long reply drawn with its 24 markers');

    // A marker in the second prose part, several lines below its bold lead.
    const turns = async (pane: string, scope: string, pattern: string, was: Marker, label: string) => {
      await screen.resize(896, 414);
      await screen.waitFor(() => keptAt(screen, pane, scope, pattern, was), `${was.word} within two lines of the top in landscape`);
      await screen.shot(`${label}-landscape`, { fullPage: false });
      await screen.waitForScrollSettle(pane);
      await screen.resize(414, HOME_H);
      await screen.waitFor(() => keptAt(screen, pane, scope, pattern, was), `${was.word} within two lines of the top back in portrait`);
      await screen.shot(`${label}-portrait-again`, { fullPage: false });
      await screen.waitForScrollSettle(pane);
    };
    const was = await bringToTop(screen, TAIL, REPLY, MARK, 'MARK-21');
    await screen.shot('conversation-portrait', { fullPage: false });
    await turns(TAIL, REPLY, MARK, was, 'conversation');
    // The marker after the code block: the bubble's padding and the code's
    // own width must not decide which text is held.
    await turns(TAIL, REPLY, MARK, await bringToTop(screen, TAIL, REPLY, MARK, 'MARK-19'), 'conversation-after-code');

    // At the newest: it stays at the newest both ways.
    await screen.page.$eval(TAIL, (n) => { n.scrollTop = n.scrollHeight; });
    await screen.waitForScrollSettle(TAIL);
    expect(await fromEnd(screen, TAIL)).toBeLessThan(EDGE_PX);
    for (const [w, h] of [[896, 414], [414, HOME_H]] as const) {
      await screen.resize(w, h);
      await screen.waitFor(async () => (await fromEnd(screen, TAIL)) < EDGE_PX, `the newest at the end at ${w}x${h}`);
      await screen.waitForScrollSettle(TAIL);
      expect(await fromEnd(screen, TAIL), `still at the newest at ${w}x${h}`).toBeLessThan(EDGE_PX);
    }

    // The file reader: a line in its second loaded window.
    await openFiles(screen);
    await screen.waitForText('notes.md');
    await screen.tap('notes.md');
    await screen.waitForSelector('[data-reader-text]');
    for (let i = 0; i < 20 && (await screen.count('[data-reader-window]')) < 2; i += 1) {
      await moveReader(screen, 4000);
      await settled(screen);
    }
    expect(await screen.count('[data-reader-window]'), 'a second window of the file is loaded').toBeGreaterThanOrEqual(2);
    const second = await screen.page.$$eval('[data-reader-window]', (nodes) => {
      const lines = nodes[1]!.querySelectorAll('.lt');
      return /paragraph \d+ of/.exec(lines[Math.floor(lines.length / 2)]!.textContent ?? '')![0];
    });
    const read = await bringToTop(screen, READER, '[data-reader-window]', LINE, second);
    await screen.shot('file-portrait', { fullPage: false });
    await turns(READER, '[data-reader-window]', LINE, read, 'file');
  }, {}, HOME_SCREEN);
}, 240_000);

// A focused text box is brought above the keyboard on every screen by the
// shared lock. The keyboard and the offsets are stubs of what the phone
// reported (`raiseKeyboard`, `leaveViewportOffset`), so a pass is confirmed in
// simulator (WebKit, iPhone metrics), not on device.

/** How far a focused field's ring reaches outside the input: a `.field`'s
 * 1.5px border, then a 2px outline at a 2px offset. Written here rather than
 * taken from the lock, so a lock margin too small to show the ring fails. */
const FOCUS_RING_PX = 6;

/** The focused field against the rows the page is told it shows now, below
 * its screen's bar: the whole box inside them with its focus ring clear of
 * either edge when it fits with the ring, else the whole box, or its top when
 * the box is taller than the rows. */
async function inBand(screen: Screen, selector: string): Promise<{ ok: boolean; seen: string }> {
  return screen.page.evaluate(({ sel, margin }) => {
    // Kept on the page, so a later call can read the band in the same task
    // as a write of its own (`bandNow`).
    const band = (s: string): { ok: boolean; seen: string } => {
      const box = document.querySelector(s);
      if (!box) throw new Error(`no ${s} on screen`);
      const r = box.getBoundingClientRect();
      let top = window.visualViewport!.offsetTop;
      let bottom = top + window.visualViewport!.height;
      const bar = box.closest('.session-column, .files-column')?.querySelector(':scope > [data-session-top]');
      if (bar) top = Math.max(top, bar.getBoundingClientRect().bottom);
      const rows = `visible rows below the bar [${top}, ${bottom}]`;
      if (r.height + 2 * margin <= bottom - top) { top += margin; bottom -= margin; }
      const topIn = r.top >= top - 1 && r.top <= bottom;
      const ok = r.height > bottom - top ? topIn : topIn && r.bottom <= bottom + 1;
      return { ok, seen: `${s} at [${Math.round(r.top)}, ${Math.round(r.bottom)}], ${rows}, needed inside [${top}, ${bottom}]` };
    };
    (window as unknown as { revealBand: typeof band }).revealBand = band;
    return band(sel);
  }, { sel: selector, margin: FOCUS_RING_PX });
}

async function expectInBand(screen: Screen, selector: string, label: string): Promise<void> {
  await offsetWritten(screen, label);
  await screen.waitFor(async () => (await inBand(screen, selector)).ok, `${label}: ${selector} in the visible rows`)
    .catch(async (e: Error) => { throw new Error(`${e.message}\n${(await inBand(screen, selector)).seen}`); });
}

/** The focused field's scrolling body, the element the lock writes a reveal
 * to on these screens. */
function bodyTop(screen: Screen, selector: string): Promise<number> {
  return screen.page.$eval(selector, (n) => n.closest<HTMLElement>('.screen-body')!.scrollTop);
}

/** Focus `selector`, raise the keyboard, and check the field is in the rows
 * left above it. Then a phone moving the body back after the reveal (a late
 * push-back), which the lock must correct, and the phone's later reading,
 * the same height at offset 0, and the same check. Then a second focus whose
 * keyboard reading arrives after the focus frames are spent, with the lock's
 * first write dropped, as a phone may drop it with no scroll event after it.
 * A box that already lies above the keyboard (`low` false) is not moved, so
 * it has no write to push back or drop: those two parts are left out for it.
 * Ends with the keyboard down and nothing focused. */
async function staysAboveTheKeyboard(screen: Screen, selector: string, shot: string, low = true): Promise<void> {
  const before = await bodyTop(screen, selector);
  await screen.page.focus(selector);
  const seen = await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
  await expectInBand(screen, selector, `${selector} under the keyboard`);
  await screen.shot(`${shot}-keyboard`, { fullPage: false });
  if (!low) {
    expect(await bodyTop(screen, selector), `${selector} lies above the keyboard and was moved`).toBe(before);
    await screen.lowerKeyboard();
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    return;
  }

  // The late push-back: the relock frames are spent, then the body goes back
  // to where it was before the focus. Moved and read in one call, so the
  // lock's correction a frame later cannot race the read.
  await screen.frames(RELOCK_FRAMES + 1);
  const pushed = await screen.page.evaluate(({ sel, top }) => {
    const box = document.querySelector<HTMLElement>(sel)!;
    box.closest<HTMLElement>('.screen-body')!.scrollTop = top;
    const band = (window as unknown as { revealBand: (s: string) => { ok: boolean; seen: string } }).revealBand(sel);
    return { ...band, focused: document.activeElement === box };
  }, { sel: selector, top: before });
  expect(pushed.ok, `the push-back left ${selector} in view: ${pushed.seen}`).toBe(false);
  expect(pushed.focused, `${selector} lost focus when pushed back`).toBe(true);
  await screen.frames(RELOCK_FRAMES + 1);
  await expectInBand(screen, selector, `${selector} after a late push-back`);
  await screen.shot(`${shot}-pushed-back`, { fullPage: false });
  expect(await screen.page.$eval(selector, (n) => document.activeElement === n), `${selector} still focused`).toBe(true);

  await screen.leaveViewportOffset(0, seen.visibleBottom - seen.visibleTop);
  await expectInBand(screen, selector, `${selector} under the keyboard at offset 0`);
  await screen.lowerKeyboard();
  await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());

  // A lost write: the keyboard reading comes once the focus frames are spent
  // (on the phone about 150 ms after focus), as one viewport `scroll` and no
  // document scroll, and the phone drops the lock's first write to the body.
  await screen.page.$eval(selector, (n, top) => { n.closest<HTMLElement>('.screen-body')!.scrollTop = top; }, before);
  await screen.page.focus(selector);
  await screen.frames(RELOCK_FRAMES + 1);
  await screen.page.evaluate((sel) => {
    const body = document.querySelector(sel)!.closest<HTMLElement>('.screen-body')!;
    const native = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop')!;
    const w = window as unknown as {
      dropped: { ok: boolean; seen: string }[];
      revealBand: (s: string) => { ok: boolean; seen: string };
    };
    w.dropped = [];
    Object.defineProperty(body, 'scrollTop', {
      configurable: true,
      get(this: Element) { return native.get!.call(this); },
      set(this: Element, value: number) {
        if (w.dropped.length === 0) { w.dropped.push(w.revealBand(sel)); return; }
        native.set!.call(this, value);
      },
    });
  }, selector);
  await screen.leaveViewportOffset(0, seen.visibleBottom - seen.visibleTop);
  await expectInBand(screen, selector, `${selector} after its first reveal write was dropped`);
  await screen.shot(`${shot}-dropped-write`, { fullPage: false });
  const dropped = await screen.page.evaluate((sel) => {
    const body = document.querySelector(sel)!.closest<HTMLElement>('.screen-body')!;
    delete (body as unknown as { scrollTop?: number }).scrollTop;
    return (window as unknown as { dropped: { ok: boolean; seen: string }[] }).dropped;
  }, selector);
  expect(dropped.length, 'the reveal writes dropped').toBe(1);
  expect(dropped[0]!.ok, `${selector} was already in view when its write was dropped: ${dropped[0]!.seen}`).toBe(false);
  await screen.lowerKeyboard();
  await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
}

async function openLaunch(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-new-resident]');
  await screen.page.locator('[data-new-resident]').first().tap();
  await screen.waitForSelector('[data-new-dir]');
}

/** Record every `scrollTop` write made on an element holding the focused
 * field, which is where a reveal writes. A pane's follow-to-newest writes on
 * the trace, which holds no field outside a card, and is not counted. */
async function recordRevealWrites(screen: Screen): Promise<void> {
  await screen.page.evaluate(() => {
    const w = window as unknown as { revealWrites: string[]; revealWritesHooked?: boolean };
    w.revealWrites = [];
    if (w.revealWritesHooked) return;
    w.revealWritesHooked = true;
    const native = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop')!;
    Object.defineProperty(Element.prototype, 'scrollTop', {
      configurable: true,
      get(this: Element) { return native.get!.call(this); },
      set(this: Element, value: number) {
        const focused = document.activeElement;
        if (focused && focused !== document.body && this.contains(focused)) {
          w.revealWrites.push(`${this.tagName.toLowerCase()}.${this.className} = ${value}`);
        }
        native.set!.call(this, value);
      },
    });
  });
}

async function revealWrites(screen: Screen): Promise<string[]> {
  return screen.page.evaluate(() => (window as unknown as { revealWrites: string[] }).revealWrites);
}

runIf('a_field_low_on_settings_stays_above_the_keyboard', async () => {
  await deviceStory('settings-field-above-keyboard', async (_stack, screen) => {
    await screen.open();
    await screen.page.locator('[data-open-settings]').tap();
    await screen.waitForSelector('[data-rename]');
    await screen.page.locator('[data-rename]').first().tap();
    await screen.waitForSelector('[data-rename-input]');
    await staysAboveTheKeyboard(screen, '[data-rename-input]', 'settings-rename');
  }, {}, HOME_SCREEN);
}, 180_000);

runIf('the_launch_fields_stay_above_the_keyboard', async () => {
  await deviceStory('launch-fields-above-keyboard', async (stack, screen) => {
    await stack.startResident('launchy');
    await screen.open();
    await openLaunch(screen);
    // Name lies above the keyboard at this size: the lock has nothing to move.
    await staysAboveTheKeyboard(screen, '[data-resident-name]', 'launch-name', false);
    await staysAboveTheKeyboard(screen, '[data-new-dir]', 'launch-new-dir');
  }, {}, HOME_SCREEN);
}, 180_000);

runIf('focus_moving_between_fields_under_a_raised_keyboard_reveals_the_second', async () => {
  await deviceStory('launch-focus-moves', async (stack, screen) => {
    await stack.startResident('launchy');
    await screen.open();
    await openLaunch(screen);
    await screen.page.focus('[data-resident-name]');
    await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
    await expectInBand(screen, '[data-resident-name]', 'the name field under the keyboard');
    // The keyboard stays up: the viewport reports nothing new.
    await screen.page.focus('[data-new-dir]');
    await expectInBand(screen, '[data-new-dir]', 'New folder, focused next under the same keyboard');
    await screen.lowerKeyboard();
  }, {}, HOME_SCREEN);
}, 180_000);

runIf('a_focused_field_stays_visible_across_a_turn', async () => {
  await deviceStory('launch-field-across-a-turn', async (stack, screen) => {
    await stack.startResident('launchy');
    await screen.open();
    await openLaunch(screen);
    await screen.page.focus('[data-new-dir]');
    // The bands the phone reported with New folder focused while it turned:
    // the portrait keyboard, a transient shorter than the field, the
    // landscape keyboard, back to portrait at an offset, then the offset gone.
    // The transient is shorter than the bar, which stays at the column's top,
    // so no field below the bar can show in it; the readings after it must
    // bring the field back.
    await screen.leaveViewportOffset(0, 397);
    await expectInBand(screen, '[data-new-dir]', 'portrait keyboard, 397');
    await screen.leaveViewportOffset(0, 42);
    await screen.resize(HOME_H, 414);
    await screen.leaveViewportOffset(0, 101);
    await expectInBand(screen, '[data-new-dir]', 'landscape keyboard, 101');
    await screen.shot('launch-new-dir-landscape', { fullPage: false });
    await screen.resize(414, HOME_H);
    await screen.leaveViewportOffset(59, 397);
    await expectInBand(screen, '[data-new-dir]', 'portrait again, 397 at offset 59');
    await screen.leaveViewportOffset(0, 397);
    await expectInBand(screen, '[data-new-dir]', 'portrait again, 397 at offset 0');
    await screen.lowerKeyboard();
  }, {}, HOME_SCREEN);
}, 180_000);

/** New folder focused under the keyboard and revealed, then the reader
 * touches (`pointerdown`, not blurring it) or wheels the screen and scrolls
 * the body away by hand: the lock leaves it there. A keyboard size change
 * and back still reveals it once, as a size change always has. A second hand
 * scroll with no touch is left too, with a nudge and the relock frames after
 * it. Ends with the keyboard down and nothing focused. */
async function handScrollIsLeft(screen: Screen, gesture: 'pointerdown' | 'wheel'): Promise<void> {
  const body = '#app > .session-column > .screen-body';
  const field = '[data-new-dir]';
  const focused = (): Promise<boolean> => screen.page.$eval(field, (n) => document.activeElement === n);
  await screen.page.focus(field);
  const seen = await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
  await expectInBand(screen, field, `${gesture}: New folder under the keyboard on the launch screen`);
  await screen.page.$eval(body, (n, kind) => {
    n.dispatchEvent(kind === 'wheel'
      ? new WheelEvent('wheel', { bubbles: true, cancelable: true, deltaY: -120 })
      : new PointerEvent('pointerdown', { bubbles: true, cancelable: true, pointerId: 1, isPrimary: true }));
  }, gesture);
  expect(await focused(), `the ${gesture} took focus from New folder`).toBe(true);
  const away = await screen.page.$eval(body, (n, sel) => {
    n.scrollTop = 0;
    const band = (window as unknown as { revealBand: (s: string) => { ok: boolean } }).revealBand(sel);
    return { top: n.scrollTop, ok: band.ok };
  }, field);
  expect(away.ok, `${gesture}: the hand scroll took New folder out of view`).toBe(false);
  await screen.frames(RELOCK_FRAMES + 1);
  expect(await screen.scrollTop(body), `${gesture}: the hand scroll was pulled back`).toBe(away.top);

  await recordRevealWrites(screen);
  const h = seen.visibleBottom - seen.visibleTop;
  await screen.leaveViewportOffset(0, h - 40);
  await screen.leaveViewportOffset(0, h);
  await expectInBand(screen, field, `${gesture}: New folder after a keyboard size change`);
  expect(await revealWrites(screen), `${gesture}: a size change did not reveal New folder`).not.toEqual([]);

  const again = await screen.page.$eval(body, (n, sel) => {
    n.scrollTop = 0;
    const w = window as unknown as { revealWrites: string[]; revealBand: (s: string) => { ok: boolean } };
    w.revealWrites = [];
    return { top: n.scrollTop, ok: w.revealBand(sel).ok };
  }, field);
  expect(again.ok, `${gesture}: the second hand scroll took New folder out of view`).toBe(false);
  await screen.page.evaluate(() => window.dispatchEvent(new Event('scroll')));
  await screen.frames(RELOCK_FRAMES + 1);
  expect(await revealWrites(screen), `${gesture}: the second hand scroll was pulled back`).toEqual([]);
  expect(await screen.scrollTop(body)).toBe(again.top);
  expect(await focused(), `${gesture}: New folder lost focus`).toBe(true);
  await screen.lowerKeyboard();
  await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
}

runIf('a_visible_focused_field_gets_no_reveal', async () => {
  await deviceStory('visible-field-no-reveal', async (stack, screen) => {
    const modelId = await stack.startResident('quiet');
    await stack.waitForResidentSession(modelId);
    seed(stack.dir, 'quiet', { 'notes.txt': 'a short note\n' });
    for (let i = 0; i < 30; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.open();
    await screen.tap('quiet');
    await screen.waitForText('line 29', 30_000);
    await recordRevealWrites(screen);

    // The composer: no write on anything holding it, and the trace still
    // keeps its newest records in view.
    await screen.page.focus('[data-chat]');
    await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
    await screen.frames(RELOCK_FRAMES + 1);
    expect(await revealWrites(screen), 'the composer was moved').toEqual([]);
    expect(await fromEnd(screen, TAIL), 'the pane shrank away from the newest records').toBeLessThan(EDGE_PX);
    await screen.lowerKeyboard();

    // The explorer's path field.
    await openFiles(screen);
    await recordRevealWrites(screen);
    await screen.page.focus('[data-files-path]');
    await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
    await screen.frames(RELOCK_FRAMES + 1);
    expect(await revealWrites(screen), 'the path field was moved').toEqual([]);
    await screen.lowerKeyboard();

    // The editor: its text is not a field the lock reveals.
    await screen.waitForText('notes.txt');
    await screen.tap('notes.txt');
    await screen.waitForSelector('[data-editor-host] .cm-content');
    await recordRevealWrites(screen);
    await screen.page.focus('[data-editor-host] .cm-content');
    await screen.raiseKeyboard(IPHONE_11_KEYBOARD);
    await screen.frames(RELOCK_FRAMES + 1);
    expect(await revealWrites(screen), 'the editor was moved').toEqual([]);
    await screen.lowerKeyboard();
    await screen.page.locator('[data-file-back]').tap();
    await screen.waitForSelector('[data-files-shell]');
    await screen.page.locator('[data-files-back]').tap();
    await screen.waitForSelector('[data-session]');
    await screen.page.locator('[data-back]').tap();

    // A field the reader scrolled away by hand, after a touch or a wheel
    // with the field focused, is left there.
    await openLaunch(screen);
    await handScrollIsLeft(screen, 'pointerdown');
    await handScrollIsLeft(screen, 'wheel');
  }, {}, HOME_SCREEN);
}, 240_000);

// After a keyboard had been used in landscape, a phone was recorded reporting
// a visible height of 0, keeping it after the keyboard went and across the
// turn back to portrait, then offset 59 and offset 0. The height and the
// offsets are stubs of those readings; the turns are real resizes. A pass is
// confirmed in simulator (WebKit, iPhone metrics), not on device.

/** The parts of a screen held by the lock that the operator sees. */
interface Held { column: string; header: string; bottom: string; pane: string; field: string }

const CONVERSATION: Held = {
  column: '#app > .session-column', header: '[data-session-top]', bottom: '.stop-slot', pane: TAIL, field: '[data-chat]',
};
const EDITOR: Held = {
  column: '#app > .files-column', header: '[data-editor-screen] > [data-session-top]', bottom: '[data-edit-bar]',
  pane: '[data-editor-host] .cm-scroller', field: '[data-editor-host] .cm-content',
};

async function heldMetrics(screen: Screen, held: Held) {
  return screen.page.evaluate((s) => {
    const rect = (sel: string) => {
      const e = document.querySelector(sel);
      if (!e) throw new Error(`no ${sel} on screen`);
      return e.getBoundingClientRect();
    };
    const column = rect(s.column);
    return {
      layout: document.documentElement.clientHeight,
      columnTop: column.top,
      columnHeight: column.height,
      headerTop: rect(s.header).top,
      bottom: rect(s.bottom).bottom,
      pane: (document.querySelector(s.pane) as HTMLElement).clientHeight,
      sameColumn: document.querySelector(s.column) === (window as unknown as { heldColumn?: Element }).heldColumn,
    };
  }, held);
}

/** The phone's reported visible height becomes `h`, at offset 0 and scale 1. */
const visibleHeightIs = (screen: Screen, h: number) => screen.applyReading({ height: h, offsetTop: 0, scalePct: 100 });

/** The keyboard put down in landscape: focus leaves, and the phone keeps
 * reporting 0. `lowerKeyboard` would restore the native height, so it is not
 * used here. */
async function blurKeepingZero(screen: Screen): Promise<void> {
  await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
  await screen.nextFrame();
}

/** Back in portrait with the height still 0, the recorded offsets 59 then 0,
 * then the lock's frames: the column fills the portrait layout, the header at
 * its top and the bottom controls on its bottom edge, the pane as tall as it
 * was before the turns, and the same column throughout. */
async function backInPortrait(screen: Screen, held: Held, before: { pane: number }, label: string): Promise<void> {
  await screen.resize(414, HOME_H);
  await screen.leaveViewportOffset(OFFSET, 0);
  await screen.leaveViewportOffset(0, 0);
  await screen.frames(RELOCK_FRAMES + 1);
  const m = await heldMetrics(screen, held);
  expect(m.sameColumn, `${label}: the column was replaced`).toBe(true);
  expect(m.layout).toBe(HOME_H);
  expect(m.columnHeight, `${label}: the column kept a landscape height`).toBe(m.layout);
  expect(Math.abs(m.columnTop), `${label}: column top`).toBeLessThanOrEqual(1);
  expect(Math.abs(m.headerTop), `${label}: the header is ${m.headerTop}px from the top`).toBeLessThanOrEqual(1);
  expect(Math.abs(m.bottom - m.layout), `${label}: the bottom controls end at ${m.bottom}, the screen at ${m.layout}`).toBeLessThanOrEqual(2);
  expect(Math.abs(m.pane - before.pane), `${label}: the pane is ${m.pane}px, it was ${before.pane}px`).toBeLessThanOrEqual(1);
  await screen.shot(label, { fullPage: false });
}

/** Both recorded paths on the same mounted column, then the valid-reading
 * check. `usable` shows the screen still works after each path. */
async function zeroHeightTurns(screen: Screen, held: Held, name: string, usable: () => Promise<void>): Promise<void> {
  await screen.page.evaluate((sel) => {
    (window as unknown as { heldColumn?: Element }).heldColumn = document.querySelector(sel)!;
  }, held.column);
  const before = await heldMetrics(screen, held);
  expect(before.columnHeight).toBe(HOME_H);

  // A short positive reading while the keyboard rises in portrait, then the
  // landscape layout, then 0.
  await screen.page.focus(held.field);
  await visibleHeightIs(screen, 86);
  await screen.resize(HOME_H, 414);
  await visibleHeightIs(screen, 0);
  await blurKeepingZero(screen);
  await backInPortrait(screen, held, before, `${name}-zero-after-86`);
  await usable();

  // Landscape at its layout height, the keyboard raised there, then 0.
  await screen.lowerKeyboard();
  await screen.resize(HOME_H, 414);
  await screen.frames(RELOCK_FRAMES + 1);
  expect((await heldMetrics(screen, held)).columnHeight, 'landscape at the layout height').toBe(414);
  await screen.page.focus(held.field);
  await visibleHeightIs(screen, 0);
  await blurKeepingZero(screen);
  await backInPortrait(screen, held, before, `${name}-zero-after-layout`);
  await usable();

  // The next keyboard reading equals the last valid pair, 414 at offset 0,
  // and still sizes the column.
  await screen.page.focus(held.field);
  await screen.leaveViewportOffset(0, 414);
  await screen.frames(RELOCK_FRAMES + 1);
  expect((await heldMetrics(screen, held)).columnHeight, 'a keyboard after the zeros').toBe(414);
}

runIf('a_conversation_fills_portrait_again_after_a_zero_height_in_landscape', async () => {
  await deviceStory('conversation-zero-height', async (stack, screen) => {
    const modelId = await stack.startResident('zeroy');
    await screen.open();
    await screen.tap('zeroy');
    await stack.waitForResidentSession(modelId);
    for (let i = 0; i < 40; i++) await stack.emitRecord(modelId, `line ${i}`);
    await screen.waitForText('line 39', 30_000);
    await zeroHeightTurns(screen, CONVERSATION, 'conversation', async () => {
      const before = await screen.scrollTop(TAIL);
      await screen.scrollBy(TAIL, -600);
      await expect.poll(() => screen.scrollTop(TAIL), { timeout: 5_000, interval: 100 }).toBeLessThan(before);
      await screen.page.$eval(TAIL, (n) => { n.scrollTop = n.scrollHeight; });
      await screen.waitForScrollSettle(TAIL);
    });
  }, {}, HOME_SCREEN);
}, 180_000);

runIf('a_file_in_edit_mode_fills_portrait_again_after_a_zero_height_in_landscape', async () => {
  await deviceStory('editor-zero-height', async (stack, screen) => {
    const modelId = await stack.startResident('zeroy');
    await stack.waitForResidentSession(modelId);
    seed(stack.dir, 'zeroy', { 'notes.txt': Array.from({ length: 60 }, (_, i) => `note line ${i}`).join('\n') + '\n' });
    await screen.open();
    await screen.tap('zeroy');
    await openFiles(screen);
    await screen.waitForText('notes.txt');
    await screen.tap('notes.txt');
    await screen.waitForSelector('[data-editor-host] .cm-content');
    let typed = 0;
    await zeroHeightTurns(screen, EDITOR, 'editor', async () => {
      typed += 1;
      await screen.page.locator('[data-editor-host] .cm-line').first().click();
      await screen.page.keyboard.press('End');
      await screen.page.keyboard.type(` edited ${typed}`);
      await screen.waitFor(async () => (await screen.page.locator('[data-editor-host] .cm-line').first().textContent())
        === `note line 0${Array.from({ length: typed }, (_, i) => ` edited ${i + 1}`).join('')}`, 'the typed text in the first line');
      await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    });
  }, {}, HOME_SCREEN);
}, 180_000);

// The replayer applies each recorded viewport reading through `applyReading`.
// Two landscape-keyboard readings of height 0, the second at the portrait
// layout: the column fills that layout, and the band returned is the layout.
runIf('a_recorded_zero_height_reading_applied_through_applyReading_leaves_the_column_at_the_layout', async () => {
  await deviceStory('apply-reading-zero-height', async (stack, screen) => {
    const modelId = await stack.startResident('zeroy');
    await screen.open({ viewport: { width: 393, height: 793 } });
    await screen.tap('zeroy');
    await stack.waitForResidentSession(modelId);
    await screen.waitForSelector(CONVERSATION.column);
    await screen.applyReading({ height: 0, offsetTop: 0, scalePct: 100, layout: { width: 393, height: 393 } });
    const band = await screen.applyReading({ height: 0, offsetTop: 0, scalePct: 100, layout: { width: 393, height: 793 } });
    await screen.frames(RELOCK_FRAMES + 1);
    const bottom = await screen.page.$eval(CONVERSATION.column, (n) => n.getBoundingClientRect().bottom);
    expect(bottom, 'the column bottom after the zero-height readings').toBe(793);
    expect(band).toEqual({ visibleTop: 0, visibleBottom: 793 });
    // The build's shell id is exactly 12 hex digits (`build-id.test.ts`), a
    // stricter pattern than `buildId`'s own, so a wrong parse cannot agree with itself.
    const id = await screen.buildId();
    expect(id, 'the served build id').toMatch(/^tunel-shell-[0-9a-f]{12}$/);
    expect(readFileSync(path.join(DEVICE_DIST, 'sw.js'), 'utf8')).toContain(`"${id}"`);
    await screen.shot('portrait-after-zero', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 180_000);

// The phone reports an offset for a moment after a turn back to portrait,
// and once more while iOS scrolls the document before the lock scrolls it
// back. The lock follows an offset only once it has stood for
// `OFFSET_HOLD_MS`, counted on frames read with the document's scroll at 0.
// The readings are the recorded ones. A pulse is fed inside one page call
// (`feedInPage`) and lasts its recorded two frames, so the driver's round
// trips cannot stretch it; a phase that must be held past the wait is held
// by the frames' own timestamps, as the lock times it. A pass is confirmed
// in simulator (WebKit, iPhone metrics), not on device.

/** The phone's layout in the recordings, 393 × 793. */
const RECORDED = { width: 393, height: 793 };

/** Every transform written on `#app` or below it, from now on, kept on the
 * page in order. */
async function watchTransforms(screen: Screen): Promise<void> {
  await screen.page.evaluate(() => {
    const w = window as unknown as { transforms: string[] };
    w.transforms = [];
    new MutationObserver((records) => {
      for (const r of records) {
        const t = (r.target as HTMLElement).style.transform;
        if (t !== '') w.transforms.push(t);
      }
    }).observe(document.querySelector('#app')!, { subtree: true, attributes: true, attributeFilter: ['style'] });
  });
}

const transformsSeen = (screen: Screen): Promise<string[]> =>
  screen.page.evaluate(() => (window as unknown as { transforms: string[] }).transforms);

const columnStyle = (screen: Screen): Promise<{ height: string; transform: string }> =>
  screen.page.$eval(CONVERSATION.column, (n) => ({ height: (n as HTMLElement).style.height, transform: (n as HTMLElement).style.transform }));

/** A reading held for `frames` animation frames, or, with `ms`, until
 * the frames' own timestamps cover that long. */
type Phase = { reading: { height: number; offsetTop: number; scale: number; scrollY?: number }; frames?: number; ms?: number };

/** Feeds `phases` inside one page call, each reading stubbed through the
 * device layer's `stubViewport` with `resize` and `scroll` dispatched. A
 * reading is dispatched from a frame callback after the callback that ends
 * it has been requested, so the next reading runs ahead of the lock's read
 * on that frame: a phase of 2 frames is read by the lock on exactly one
 * frame, however long that frame takes. That holds only when the lock is
 * idle as the reading arrives. A lock already reading on every frame (a
 * candidate held back, as under a scrolled document) has its callback queued
 * on the frame the reading arrives in, so it reads it there and on each
 * frame after: a phase that must be read once is then 1 frame long. */
async function feedInPage(screen: Screen, phases: Phase[]): Promise<void> {
  const run = (list: Phase[], stub: typeof stubViewport): Promise<void> => new Promise((resolve) => {
    let at = -1;
    const next = (): void => {
      at += 1;
      if (at === list.length) { resolve(); return; }
      const { reading, frames = 1, ms } = list[at]!;
      let left = frames;
      let since: number | null = null;
      const tick = (now: number): void => {
        since ??= now;
        if (ms !== undefined ? now - since >= ms : --left <= 0) next();
        else requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
      stub({ values: reading, dispatch: ['resize', 'scroll'] });
    };
    requestAnimationFrame(next);
  });
  await screen.page.evaluate(`(${run})(${JSON.stringify(phases)}, ${stubViewport})`);
}

async function openConversationAtTheRecordedSize(stack: Stack, screen: Screen): Promise<void> {
  const modelId = await stack.startResident('pulsy');
  await screen.open({ viewport: RECORDED });
  await screen.tap('pulsy');
  await stack.waitForResidentSession(modelId);
  await screen.waitForSelector(CONVERSATION.column);
}

runIf('the_recorded_offset_pulses_never_move_the_column', async () => {
  await deviceStory('offset-pulses-held-back', async (stack, screen) => {
    await openConversationAtTheRecordedSize(stack, screen);
    await watchTransforms(screen);

    // `39071599`, the two turns back to portrait with the keyboard up:
    // 456/0 at 20667, 397/59 at 21063 (396 ms: 24 frames), 397/0 at 21096
    // (33 ms: 2 frames); 483/0 at 58975, 424/59 at 59346 (371 ms: 22
    // frames), 424/0 at 59370 (24 ms: 2 frames).
    for (const [before, after, gap] of [[456, 397, 24], [483, 424, 22]] as const) {
      await feedInPage(screen, [
        { reading: { height: before, offsetTop: 0, scale: 1 }, frames: gap },
        { reading: { height: after, offsetTop: OFFSET, scale: 1 }, frames: 2 },
        { reading: { height: after, offsetTop: 0, scale: 1 }, frames: RELOCK_FRAMES + 1 },
      ]);
    }
    expect(await transformsSeen(screen), 'the 24 and 33 ms pulses moved the column').toEqual([]);
    expect(await columnStyle(screen), 'the heights were followed').toEqual({ height: '424px', transform: '' });
    await screen.lowerKeyboard();

    // `e82bd5d6`: 57409 `0/59/59` (iOS has scrolled the document by 59),
    // held here twice the wait by the frames' timestamps; 57475 `0/59/0`
    // (the document is back, the offset still reads 59) for 27 ms; 57502
    // `0/0/0`. The lock is still reading on every frame from the scrolled
    // phase, so the tail is 1 frame here, read by it once.
    await feedInPage(screen, [
      { reading: { height: 0, offsetTop: OFFSET, scale: 1, scrollY: OFFSET }, ms: 2 * OFFSET_HOLD_MS },
      { reading: { height: 0, offsetTop: OFFSET, scale: 1, scrollY: 0 }, frames: 1 },
      { reading: { height: 0, offsetTop: 0, scale: 1, scrollY: 0 }, frames: RELOCK_FRAMES + 1 },
    ]);
    expect(await transformsSeen(screen), 'the scrolled phase and the 27 ms after it moved the column').toEqual([]);
    expect(await columnStyle(screen)).toEqual({ height: `${RECORDED.height}px`, transform: '' });
    await screen.shot('offset-pulses-held-back', { fullPage: false });
    await screen.lowerKeyboard();
  }, {}, HOME_SCREEN);
}, 180_000);

runIf('an_offset_that_stands_moves_the_column', async () => {
  await deviceStory('offset-held-followed', async (stack, screen) => {
    await openConversationAtTheRecordedSize(stack, screen);
    const visible = RECORDED.height - OFFSET;

    // An offset of 59 held with a `scroll` event on every frame until the
    // column moves: the events do not keep restarting the wait.
    await screen.applyReading({ height: visible, offsetTop: OFFSET, scalePct: 100 });
    await screen.page.evaluate(() => {
      const w = window as unknown as { scrolling: boolean };
      w.scrolling = true;
      const step = (): void => {
        if (!w.scrolling) return;
        window.visualViewport!.dispatchEvent(new Event('scroll'));
        requestAnimationFrame(step);
      };
      step();
    });
    await offsetWritten(screen, 'held with a scroll event on every frame');
    await screen.page.evaluate(() => { (window as unknown as { scrolling: boolean }).scrolling = false; });
    expect(await columnStyle(screen)).toEqual({ height: `${visible}px`, transform: `translateY(${OFFSET}px)` });
    await screen.lowerKeyboard();
    expect((await columnStyle(screen)).transform, 'zero is written at once').toBe('');

    // The same offset told through `resize` alone, then nothing more: the
    // lock reads on frames until it qualifies.
    await screen.applyReading({ height: visible, offsetTop: OFFSET, scalePct: 100 }, { dispatch: ['resize'] });
    await offsetWritten(screen, 'told through resize alone');
    expect(await columnStyle(screen), 'an offset arriving through resize alone').toEqual({
      height: `${visible}px`, transform: `translateY(${OFFSET}px)`,
    });
    await screen.shot('offset-held-followed', { fullPage: false });
    await screen.lowerKeyboard();
  }, {}, HOME_SCREEN);
}, 180_000);

// A focused editor's caret is kept above the microphone bar when the
// keyboard rises and across a turn: the lock calls the editor's own
// `revealSelection` when the column's size changes. A hand scroll with no
// change of size is left where it was put. The keyboard is a stub of a
// reading; the turns are real resizes. A pass is confirmed in simulator
// (WebKit, iPhone metrics), not on device.

const LONG = 'A sentence long enough to wrap across several rows of the editor at the width of a phone held upright, '
  + 'and then some more words so that it certainly does.';
const TEX = [
  '\\documentclass{article}', '\\begin{document}',
  ...Array.from({ length: 30 }, (_, i) => `Line ${i} of the body.`),
  LONG, '', `${LONG} ${LONG}`, '', 'Selection starts here.', 'and runs over', 'three lines to here.',
  ...Array.from({ length: 10 }, (_, i) => `Tail line ${i}.`), '\\end{document}',
].join('\n') + '\n';

/** Select in the editor's content from `anchor` to `head`, each a line's
 * index and an offset into that line's text; CodeMirror reads the change
 * from the document's selection. */
async function selectInEditor(screen: Screen, anchor: [number, number], head: [number, number]): Promise<void> {
  await screen.page.evaluate(({ anchor, head }) => {
    const lines = Array.from(document.querySelectorAll('[data-editor-host] .cm-line'));
    const point = ([line, at]: [number, number]): [Node, number] => {
      const el = lines[line]!;
      const text = document.createTreeWalker(el, NodeFilter.SHOW_TEXT).nextNode() as Text | null;
      return text ? [text, Math.min(at, text.length)] : [el, 0];
    };
    const [an, ao] = point(anchor);
    const [hn, ho] = point(head);
    (document.querySelector('[data-editor-host] .cm-content') as HTMLElement).focus();
    document.getSelection()!.setBaseAndExtent(an, ao, hn, ho);
  }, { anchor, head });
}

/** The caret (the selection's head) against the editor's scroller and the
 * microphone bar below it. CodeMirror draws the caret of an empty
 * selection; on iOS it leaves a range's head to the native handles, so a
 * range's head is the document selection's focus point. */
async function caretPlace(screen: Screen): Promise<{ ok: boolean; seen: string; scrollTop: number; below: number }> {
  return screen.page.evaluate(() => {
    const focusPoint = (): DOMRect | undefined => {
      const sel = document.getSelection();
      if (!sel || sel.isCollapsed || sel.focusNode === null) return undefined;
      const range = document.createRange();
      range.setStart(sel.focusNode, sel.focusOffset);
      return range.getClientRects()[0];
    };
    const caret = document.querySelector('[data-editor-host] .cm-cursor-primary')?.getBoundingClientRect() ?? focusPoint();
    const scroller = document.querySelector('[data-editor-host] .cm-scroller') as HTMLElement;
    const s = scroller.getBoundingClientRect();
    const bar = document.querySelector('[data-edit-bar]')!.getBoundingClientRect();
    const vv = window.visualViewport!;
    if (!caret) return { ok: false, seen: 'no caret drawn', scrollTop: scroller.scrollTop, below: 0 };
    const bottom = Math.min(bar.top, s.bottom, vv.offsetTop + vv.height);
    return {
      ok: caret.top >= s.top - 0.5 && caret.bottom <= bottom + 0.5,
      seen: `caret at [${caret.top}, ${caret.bottom}], scroller [${s.top}, ${s.bottom}], bar top ${bar.top}, visible to ${vv.offsetTop + vv.height}`,
      scrollTop: scroller.scrollTop,
      // The caret's bottom less the scroller's: negative above it.
      below: caret.bottom - s.bottom,
    };
  });
}

/** Put the caret 60px above the scroller's bottom with nothing covering it,
 * so a keyboard of 397 covers it. */
async function caretLow(screen: Screen): Promise<void> {
  await screen.waitFor(async () => (await caretPlace(screen)).seen !== 'no caret drawn', 'the caret drawn');
  const { below } = await caretPlace(screen);
  await screen.page.$eval('[data-editor-host] .cm-scroller', (n, by) => { n.scrollTop += by; }, below + 60);
  await screen.waitForScrollSettle('[data-editor-host] .cm-scroller');
}

const PORTRAIT_KEYBOARD = 397;
const LANDSCAPE_KEYBOARD = 160;

runIf('a_focused_editor_keeps_its_caret_above_the_microphone_bar_across_a_turn', async () => {
  await deviceStory('editor-caret-above-bar', async (stack, screen) => {
    const modelId = await stack.startResident('texy');
    await stack.waitForResidentSession(modelId);
    seed(stack.dir, 'texy', { 'paper.tex': TEX });
    await screen.open();
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: HOME_H });
    await screen.tap('texy');
    await openFiles(screen);
    await screen.waitForText('paper.tex');
    await screen.tap('paper.tex');
    await screen.waitForSelector('[data-editor-host] .cm-content');
    const line = (text: string) => TEX.split('\n').indexOf(text);

    const cases: [string, [number, number], [number, number]][] = [
      ['a caret at the end of a wrapped line', [line(LONG), LONG.length], [line(LONG), LONG.length]],
      ['a caret on a blank line', [line(LONG) + 1, 0], [line(LONG) + 1, 0]],
      ['the head of a three-line selection', [line('Selection starts here.'), 0], [line('three lines to here.'), 5]],
    ];
    for (const [what, anchor, head] of cases) {
      await selectInEditor(screen, anchor, head);
      await caretLow(screen);
      await screen.applyReading({ height: PORTRAIT_KEYBOARD, offsetTop: 0, scalePct: 100 });
      await screen.resize(HOME_H, 414);
      await screen.applyReading({ height: LANDSCAPE_KEYBOARD, offsetTop: 0, scalePct: 100 });
      await screen.resize(414, HOME_H);
      await screen.applyReading({ height: PORTRAIT_KEYBOARD, offsetTop: 0, scalePct: 100 });
      await screen.waitFor(async () => (await caretPlace(screen)).ok, `${what} above the microphone bar after the turn`)
        .catch(async (e: Error) => { throw new Error(`${e.message}\n${(await caretPlace(screen)).seen}`); });
      await screen.shot(`editor-caret-${cases.findIndex((c) => c[0] === what)}`, { fullPage: false });
      await screen.lowerKeyboard();
    }

    // A hand scroll of the focused editor, the keyboard up and no change of
    // size: a nudge leaves it where it was put.
    await selectInEditor(screen, [line(LONG), 0], [line(LONG), 0]);
    await screen.applyReading({ height: PORTRAIT_KEYBOARD, offsetTop: 0, scalePct: 100 });
    await screen.frames(RELOCK_FRAMES + 1);
    await screen.page.$eval('[data-editor-host] .cm-scroller', (n) => { n.scrollTop = 0; });
    await screen.waitForScrollSettle('[data-editor-host] .cm-scroller');
    const put = await caretPlace(screen);
    expect(put.ok, `the hand scroll took the caret out of view: ${put.seen}`).toBe(false);
    await screen.page.evaluate(() => window.dispatchEvent(new Event('scroll')));
    await screen.frames(RELOCK_FRAMES + 1);
    expect((await caretPlace(screen)).scrollTop, 'a nudge pulled the editor back to its caret').toBe(put.scrollTop);
    await screen.lowerKeyboard();
  }, {}, HOME_SCREEN);
}, 240_000);
