// The in-app PDF viewer in WebKit at iPhone metrics. pdf.js draws each page
// into a canvas inside a frame sandboxed with `allow-scripts` alone, so this
// engine can measure what it cannot for a PDF framed as itself: ink on the
// pages near the screen, the last page reached by scrolling and then drawn,
// how many canvases are alive while a long paper scrolls, and a zoom that
// redraws at twice the raster. A pass here is confirmed in simulator (WebKit,
// iPhone metrics). Pinch feel, momentum scrolling in a frame and canvas memory
// on iOS are the phone's to confirm.
// A timeout can leave `deviceStory` suspended before its `finally` runs.
// The `afterEach` hook stops the daemons and resident in that case.
import { test, expect, afterEach } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import type { Frame } from 'playwright';
import { deviceStory, deviceReady, teardownLiveDeviceStory, HOME_SCREEN, type Screen } from './screen.js';
import type { Stack } from '../walkthrough/server.js';
import { deviceCanRun } from './prerequisites.js';
import { A4, PDF_PAGE_HEIGHT, PDF_PAGE_WIDTH, pdfFixture, type PageSize } from '../helpers/pdf-fixture.js';
import { openFiles } from './reader-fixtures.js';
import { FINGER_IDS, pinch, swipe } from './fingers.js';
import { BUDGET_CAPS, drawScale, planPages } from '../../src/pdf-viewer/viewer.js';
import { CANVAS_BYTES_BOUND, PAGE_PIXELS_BOUND, canvasPeak, trackCanvasPeak } from './canvas-peak.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));


// A page saved under a PDF filename must never render or execute its script.
const PAGE_WITH_A_SCRIPT = `<!doctype html><meta charset=utf-8>
<title>Findings</title>
<body style="font:16px system-ui">
<h1>Findings</h1>
<p>a paragraph a model wrote</p>
<script>console.log('SCRIPT-RAN')</script>
</body>`;

// Write after `startResident` creates the working directory. The explorer reads
// files on demand, not from a launch-time snapshot. Keep the helper local:
// importing a test file runs its stories again.
function seed(stackDir: string, resident: string, files: Record<string, string>): void {
  const work = path.join(stackDir, 'work', resident);
  for (const [rel, body] of Object.entries(files)) {
    const full = path.join(work, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, body);
  }
}


// Record the app's fetches of a preview capability, and any download: a
// download would mean the view had been handed to the engine's own viewer.
function watchPreviewRequests(screen: Screen): string[] {
  const seen: string[] = [];
  screen.page.on('response', (r) => {
    if (r.url().includes('/preview/')) seen.push(r.url());
  });
  screen.page.on('download', (d) => seen.push(d.url()));
  return seen;
}

// Each stack provisions its own CA, so the Node client disables certificate
// trust checking. Text decoding preserves this ASCII PDF fixture exactly.
function getPreview(url: string): Promise<{ status: number; contentType: string; body: string }> {
  return new Promise((resolve, reject) => {
    const req = https.request(url, { rejectUnauthorized: false }, (res) => {
      let body = '';
      res.on('data', (c) => { body += c; });
      res.on('end', () => resolve({
        status: res.statusCode!,
        contentType: String(res.headers['content-type'] ?? ''),
        body,
      }));
    });
    req.on('error', reject);
    req.end();
  });
}


runIf('a page under a PDF name is never shown: the screen explains why', async () => {
  await deviceStory('preview-pdf-only', async (stack, screen) => {
    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'notreally.pdf': PAGE_WITH_A_SCRIPT });
    // Create the page before registering listeners, and register before tapping
    // the file so no preview request is missed.
    await screen.open();
    await screen.resize(414, 896);
    const requested = watchPreviewRequests(screen);

    await screen.tap('alpha');
    await openFiles(screen);
    await screen.waitForText('notreally.pdf');
    await screen.page.locator('[data-entry="notreally.pdf"] .rowhit').tap();

    await screen.waitForSelector('[data-preview-state="refused"]');
    expect(await screen.page.locator('[data-preview-status]').textContent())
      .toBe('This file could not be shown as a document.');

    expect(requested, 'no token was minted, so nothing may be asked for').toEqual([]);
    expect(await screen.page.locator('iframe').count(), 'a page is never framed').toBe(0);
    expect(await screen.page.locator('[data-scripts-switch]').count()).toBe(0);
    expect(await screen.page.locator('[data-preview-source]').count()).toBe(0);
    expect(screen.page.url()).not.toContain('/preview/');
    expect(screen.consoleMessages()).not.toContain('SCRIPT-RAN');
    expect(await screen.page.locator('body').innerText()).not.toContain('Findings');

    // Capture the full Home Screen-sized view for inspection of navigation,
    // file metadata and the unanswered message.
    await screen.assertNoOverflow();
    await screen.shot('preview-pdf-only');

    for (const width of [320, 375, 390, 414]) {
      await screen.resize(width, 896);
      const b = await screen.box('[data-preview-back]');
      expect(b.height, `${width}px: the way back is ${b.height}px tall`).toBeGreaterThanOrEqual(44);
      expect(b.width, `${width}px: the way back is ${b.width}px wide`).toBeGreaterThanOrEqual(44);
      await screen.assertNoOverflow();
      if (width === 320) await screen.shot('preview-pdf-only-320');
    }
    await screen.resize(414, 896);

    await screen.page.locator('[data-preview-back]').tap();
    await screen.waitForSelector('[data-files-shell]');
    expect(await screen.page.locator('[data-entry="notreally.pdf"]').count()).toBe(1);
    await screen.shot('preview-pdf-only-back');
  });
}, 180000);

runIf('a preview is redeemable a second time, and a restart is not a second try', async () => {
  await deviceStory('preview-reload', async (stack, screen) => {
    const pdf = pdfFixture(1, 'paper');
    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'paper.pdf': pdf });
    await screen.open();
    const requested = watchPreviewRequests(screen);

    await screen.tap('alpha');
    await openFiles(screen);
    await screen.waitForText('paper.pdf');
    await screen.page.locator('[data-entry="paper.pdf"] .rowhit').tap();
    await expect.poll(
      () => requested.length,
      { timeout: 15000, message: 'the app never fetched the document' },
    ).toBeGreaterThan(0);
    const url = requested[0]!;
    expect(url).toMatch(/\/preview\/[0-9a-f]{64}$/);

    // Reloads and viewer range requests reuse a token. Fetch it twice more
    // to catch a token incorrectly consumed by the first request.
    for (const attempt of ['a second request', 'a third request']) {
      const r = await getPreview(url);
      expect(r.status, attempt).toBe(200);
      expect(r.contentType, attempt).toBe('application/pdf');
      expect(r.body, attempt).toBe(pdf);
    }

    // App navigation is in memory. Only each session's last explorer directory
    // is persisted, so reloading returns to the session list without fetching the
    // preview again. The operator must reopen the file.
    const before = requested.length;
    await screen.reload();
    await screen.waitForSelector('[data-resident]');
    expect(await screen.count('[data-preview-shell]')).toBe(0);
    expect(requested.length).toBe(before);
  });
}, 180000);


/** The viewer's frame, through the browser's frame tree: the sandbox makes its
 *  document unreachable from the app's own scripts. */
async function viewer(screen: Screen): Promise<Frame> {
  await screen.waitForSelector('iframe[data-pdf-frame]');
  const handle = await screen.page.$('iframe[data-pdf-frame]');
  const frame = await handle!.contentFrame();
  expect(frame, 'the viewer frame has a document').not.toBe(null);
  return frame!;
}

interface Drawn {
  readonly n: number; readonly top: number; readonly bottom: number;
  /** The raster's width in pixels, and how many sampled pixels are dark. */
  readonly canvas: { readonly width: number; readonly ink: number } | null;
}

/** Every page placeholder, where it is in the frame's screen, and what its
 *  canvas holds. Ink is read from the pixels, never from the element's
 *  presence: a blank canvas is still a canvas. */
async function pages(f: Frame): Promise<{ screen: number; scrollY: number; end: number; pages: Drawn[] }> {
  return await f.evaluate(() => {
    const out: { n: number; top: number; bottom: number; canvas: { width: number; ink: number } | null }[] = [];
    for (const el of Array.from(document.querySelectorAll<HTMLElement>('.page'))) {
      const r = el.getBoundingClientRect();
      const c = el.querySelector('canvas');
      let canvas: { width: number; ink: number } | null = null;
      if (c && c.width > 0 && c.height > 0) {
        // The fixture's black square is in each page's top left third.
        const d = c.getContext('2d')!.getImageData(0, 0, Math.ceil(c.width / 2), Math.ceil(c.height / 3)).data;
        let ink = 0;
        for (let i = 0; i < d.length; i += 4 * 5) if (d[i]! < 60 && d[i + 1]! < 60 && d[i + 2]! < 60 && d[i + 3]! > 200) ink += 1;
        canvas = { width: c.width, ink };
      }
      out.push({ n: Number(el.dataset.page), top: r.top, bottom: r.bottom, canvas });
    }
    return {
      screen: innerHeight, scrollY, end: document.documentElement.scrollHeight - innerHeight, pages: out,
    };
  });
}

const onScreen = (p: Drawn, screen: number) => p.bottom > 0 && p.top < screen;
const live = (ps: readonly Drawn[]) => ps.filter((p) => p.canvas !== null).length;

async function visibleDrawn(screen: Screen, f: Frame, what: string): Promise<Awaited<ReturnType<typeof pages>>> {
  let last: Awaited<ReturnType<typeof pages>> | null = null;
  await screen.waitFor(async () => {
    last = await pages(f);
    const shown = last.pages.filter((p) => onScreen(p, last!.screen));
    return shown.length > 0 && shown.every((p) => p.canvas !== null && p.canvas.ink > 0);
  }, what);
  return last!;
}

const PAGES = 40;

runIf('a forty-page PDF is drawn in the app: ink near the screen, the last page by scrolling, bounded canvases, zoom', async () => {
  await deviceStory('preview-pdf', async (stack, screen) => {
    await stack.startResident('delta');
    const pdf = pdfFixture(PAGES, 'paper');
    seed(stack.dir, 'delta', { 'paper.pdf': pdf });
    await screen.open();
    const requested = watchPreviewRequests(screen);

    await screen.tap('delta');
    await openFiles(screen);
    await screen.waitForText('paper.pdf');
    // Hold the document back so the wait before the first page can be seen.
    let release: () => void = () => {};
    const held = new Promise<void>((resolve) => { release = resolve; });
    await screen.page.route('**/preview/**', async (route) => { await held; await route.continue(); });
    await screen.page.locator('[data-entry="paper.pdf"] .rowhit').tap();

    const f = await viewer(screen);
    await screen.waitForSelector('[data-pdf-loading]');
    const box = await screen.page.locator('[data-pdf-loading]').boundingBox();
    const body = await screen.page.locator('.preview-body').boundingBox();
    expect(Math.abs((box!.x + box!.width / 2) - (body!.x + body!.width / 2)), 'the word is centred across the area').toBeLessThan(2);
    expect(Math.abs((box!.y + box!.height / 2) - (body!.y + body!.height / 2)), 'and down it').toBeLessThan(2);
    await screen.shot('preview-pdf-loading', { fullPage: false });
    expect(await screen.page.locator('.pathglyph').innerText()).toBe('~/');
    expect(await screen.count('[data-preview-size]')).toBe(0);
    release();
    await screen.waitFor(async () => (await screen.count('[data-pdf-loading]')) === 0, 'the word goes once the first pages are drawn');
    expect(await screen.page.locator('iframe[data-pdf-frame]').getAttribute('sandbox')).toBe('allow-scripts');
    // Laid out: every page has its place before any is drawn.
    await screen.waitFor(async () => (await pages(f)).pages.length === PAGES, `${PAGES} pages laid out`);
    const first = await visibleDrawn(screen, f, 'the pages on screen drawn with ink');
    expect(first.pages[0]!.canvas!.ink, 'the first page has ink').toBeGreaterThan(0);
    // A page is as wide as the frame, less its margins, at the screen's density.
    const dpr = await f.evaluate(() => devicePixelRatio);
    const fitted = first.pages[0]!;
    expect(fitted.bottom - fitted.top, 'pages keep their shape')
      .toBeCloseTo(((414 - 16) * PDF_PAGE_HEIGHT) / PDF_PAGE_WIDTH, 0);
    const rasterAt1 = first.pages[0]!.canvas!.width;
    expect(Math.abs(rasterAt1 - Math.floor((414 - 16) * dpr))).toBeLessThanOrEqual(1);
    expect(requested.filter((u) => u.includes('/preview/'))).toHaveLength(1);
    expect(screen.page.url()).not.toContain('/preview/');

    // The full Home Screen-sized view: Back, the path with its size, the paper.
    await target(screen, '[data-preview-back]');
    await screen.assertNoOverflow();
    await screen.shot('preview-pdf', { fullPage: false });

    // Scroll to the end two screens at a time. The canvases near the screen are
    // drawn, those far from it are let go: a long paper never holds every page.
    // The viewer draws within [-1, 2] screens and releases every other page,
    // so at most three screens of pages, plus a page cut at each end, hold a
    // canvas.
    const pageHeight = fitted.bottom - fitted.top + 8;
    const bound = Math.ceil((3 * first.screen) / pageHeight) + 2;
    let most = live(first.pages);
    let state = first;
    for (let step = 0; state.scrollY < state.end - 1; step += 1) {
      expect(step, 'the end is reached within a bounded number of screens').toBeLessThan(PAGES);
      await f.evaluate(() => scrollBy(0, 2 * innerHeight));
      state = await visibleDrawn(screen, f, `the pages on screen drawn after scroll ${step + 1}`);
      most = Math.max(most, live(state.pages));
    }
    const last = state.pages[PAGES - 1]!;
    expect(onScreen(last, state.screen), 'the last page is on screen').toBe(true);
    expect(last.canvas?.ink ?? 0, 'and drawn').toBeGreaterThan(0);
    expect(live(state.pages.slice(0, 5)), 'the first pages were let go').toBe(0);
    expect(most, `at most ${bound} live canvases while scrolling ${PAGES} pages`).toBeLessThanOrEqual(bound);
    await screen.shot('preview-pdf-end', { fullPage: false });

    // Zoom: a pinch to twice the size. A page on screen is drawn again at
    // twice the size, with ink, at as many pixels as a page may have: a cap
    // from the device's screen, not the frame.
    const rasterAt2 = await rasterWidth(f, 2);
    // The cap is one and a half screens of the device's pixels, so on this
    // screen a page at twice the size is sharper than unzoomed but not at
    // twice its raster.
    expect(rasterAt2, 'sharper than unzoomed').toBeGreaterThan(rasterAt1);
    await pinch(f, { mid: await middle(f), ratio: 2, moves: 10, end: 'lift' });
    await screen.waitFor(async () => {
      const z = await pages(f);
      return z.pages.some((p) => onScreen(p, z.screen) && p.canvas !== null && p.canvas.ink > 0
        && Math.abs(p.canvas.width - rasterAt2) <= 2);
    }, 'a page on screen redrawn at the zoomed raster');
    await screen.shot('preview-pdf-zoom2', { fullPage: false });

    // Back is drawn in the app, so the way out is on screen and lands on the folder.
    await screen.page.locator('[data-preview-back]').tap();
    await screen.waitForSelector('[data-files-shell]');
    expect(await screen.count('iframe')).toBe(0);
    expect(await screen.page.locator('[data-entry="paper.pdf"]').count()).toBe(1);
  }, {}, HOME_SCREEN);
}, 300000);

// The twelve-page paper at the operator's phone's metrics, scrolled to `page`
// and drawn there.
async function paperAt(stack: Stack, screen: Screen, resident: string, page: number, size: PageSize = A4): Promise<Frame> {
  await stack.startResident(resident);
  seed(stack.dir, resident, { 'paper.pdf': pdfFixture(12, 'paper', size) });
  await screen.open({ viewport: { width: 393, height: 793 } });
  await screen.tap(resident);
  await openFiles(screen);
  await screen.waitForText('paper.pdf');
  await screen.page.locator('[data-entry="paper.pdf"] .rowhit').tap();
  const f = await viewer(screen);
  await screen.waitFor(async () => (await pages(f)).pages.length === 12, 'the pages laid out');
  await f.evaluate((page) => { document.querySelector(`.page[data-page="${page}"]`)!.scrollIntoView(); scrollBy(0, -200); }, page);
  await visibleDrawn(screen, f, `page ${page} drawn`);
  return f;
}

/** The middle of the viewer's screen. */
async function middle(f: Frame): Promise<{ x: number; y: number }> {
  return await f.evaluate(() => ({ x: innerWidth / 2, y: innerHeight / 2 }));
}

/** The raster width a page is drawn at, at `zoom`, in the viewer's frame:
 *  capped by the device's screen, not the frame. */
async function rasterWidth(f: Frame, zoom: number, size: PageSize = A4): Promise<number> {
  const { w, dpr, screenPixels } = await f.evaluate(() => ({
    w: innerWidth, dpr: devicePixelRatio, screenPixels: screen.width * screen.height * devicePixelRatio ** 2,
  }));
  const fit = (w - 16) / size.width;
  return Math.floor(size.width * drawScale(size, zoom * fit, dpr, screenPixels));
}

/** Every canvas in the viewer's frame held at most one page's cap, and all
 *  of them together at most the bound, measured at allocation. */
async function expectCanvasesBounded(f: Frame, what: string): Promise<void> {
  const { peak, live } = await canvasPeak(f);
  console.log(`${what}: canvas peak ${peak} bytes (${(peak / 1048576).toFixed(1)} MiB), live ${live.join(', ')} px`);
  expect(peak, `${what}: the canvases held at most ${CANVAS_BYTES_BOUND} bytes at once`).toBeLessThanOrEqual(CANVAS_BYTES_BOUND);
  for (const px of live) expect(px, `${what}: a page holds at most one cap`).toBeLessThanOrEqual(PAGE_PIXELS_BOUND + 4096);
}

function drawnAt(p: Drawn, width: number): boolean {
  return p.canvas !== null && p.canvas.ink > 0 && Math.abs(p.canvas.width - width) <= 2;
}

/** Waits until every page on screen is drawn `width` px wide with ink, so the
 *  stretched drawing from before a zoom is replaced. */
async function redrawnAt(screen: Screen, f: Frame, width: number): Promise<void> {
  await screen.waitFor(async () => {
    const z = await pages(f);
    const shown = z.pages.filter((p) => onScreen(p, z.screen));
    return shown.length > 0 && shown.every((p) => drawnAt(p, width));
  }, `the pages on screen redrawn ${width} px wide after the pinch`);
}

/** Two of the viewer frame's own animation frames. */
async function twoFrames(f: Frame): Promise<void> {
  await f.evaluate(() => new Promise<void>((resolve) => requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
}

type Place = { page: string; fx: number; fy: number };

/** The place at `at`, as a fraction of the page at that height. A point in
 *  a margin, such as the screen's top-left, is a place beside its page. */
async function placeAt(f: Frame, at: { x: number; y: number }): Promise<Place> {
  return await f.evaluate((at) => {
    const all = [...document.querySelectorAll<HTMLElement>('.page')];
    const el = all.find((p) => p.getBoundingClientRect().bottom >= at.y) ?? all[all.length - 1]!;
    const r = el.getBoundingClientRect();
    return { page: el.dataset.page!, fx: (at.x - r.left) / r.width, fy: (at.y - r.top) / r.height };
  }, at);
}

/** How far `place` now is from `at`, in CSS px. */
async function movedFrom(f: Frame, place: Place, at: { x: number; y: number }): Promise<{ dx: number; dy: number }> {
  return await f.evaluate(({ place, at }) => {
    const r = document.querySelector(`.page[data-page="${place.page}"]`)!.getBoundingClientRect();
    return { dx: r.left + place.fx * r.width - at.x, dy: r.top + place.fy * r.height - at.y };
  }, { place, at });
}

// The operator's recording on 12 December: a pinch to 253% on page 7 of a
// paper, at the phone's metrics. The point under the fingers moved 86 px
// when they lifted, and the three pages drawn held 138 MiB before the phone
// closed the app.
runIf('a pinch deep in a paper keeps the text under the fingers, and a zoomed page holds a bounded raster', async () => {
  await deviceStory('preview-pdf-pinch', async (stack, screen) => {
    const f = await paperAt(stack, screen, 'mu', 7);
    const mid = await middle(f);
    const place = await placeAt(f, mid);
    expect(place.page).toBe('7');
    const zoomed = await rasterWidth(f, 2.53);
    await pinch(f, { mid, ratio: 2.53, moves: 40, end: 'lift' });
    await redrawnAt(screen, f, zoomed);
    const moved = await movedFrom(f, place, mid);
    expect(Math.abs(moved.dx), `the text under the fingers moved ${moved.dx} px across`).toBeLessThanOrEqual(2);
    expect(Math.abs(moved.dy), `the text under the fingers moved ${moved.dy} px down`).toBeLessThanOrEqual(2);
    // At most one and a half screens of pixels a page, on the pinned
    // 393x852 screen at 3x: written out, not read from the viewer, so
    // raising the viewer's limit fails here.
    const { live } = await canvasPeak(f);
    for (const px of live) expect(px, 'a page holds at most 4,520,286 pixels').toBeLessThanOrEqual(PAGE_PIXELS_BOUND + 4096);
    await screen.shot('preview-pdf-pinch', { fullPage: false });
  }, {}, { device: 'iPhone 15 Pro', initScript: trackCanvasPeak });
}, 180000);

// The operator's recording on 12 December: 14 of 34 pinches were cancelled
// by the browser, and each one committed the zoom it had reached, so the
// page jumped.
runIf('a pinch the browser cancels leaves the zoom and the page', async () => {
  await deviceStory('preview-pdf-pinch-cancel', async (stack, screen) => {
    const f = await paperAt(stack, screen, 'nu', 7);
    const mid = await middle(f);
    await pinch(f, { mid, ratio: 1.68, moves: 20, end: 'lift' });
    const width = await rasterWidth(f, 1.68);
    await redrawnAt(screen, f, width);
    // The comparison includes off-screen neighbours. Ask for the full span
    // and check that this paper fits even at one canvas cap per page.
    await screen.waitFor(async () => {
      const z = await pages(f);
      const { render, release } = planPages(z.pages, z.screen, z.pages.map(() => 1), Infinity);
      expect(render.length, 'the entire span of this paper fits the canvas budget').toBeLessThanOrEqual(BUDGET_CAPS);
      return render.length > 0 && render.every((i) => drawnAt(z.pages[i]!, width))
        && release.every((i) => z.pages[i]!.canvas === null);
    }, 'all retained pages redrawn at 168% before cancelling the next pinch');
    // Each page's drawing and its laid-out width.
    const widths = async () => {
      const drawn = (await pages(f)).pages.map((p) => p.canvas?.width ?? 0);
      const laid = await f.evaluate(() => [...document.querySelectorAll('.page')].map((el) => Math.round(el.getBoundingClientRect().width)));
      return drawn.map((w, i) => `${w} drawn, ${laid[i]} px laid out`);
    };
    const before = await widths();
    const place = await placeAt(f, mid);
    await pinch(f, { mid, ratio: 1.75, moves: 1, end: 'cancel' });
    await twoFrames(f);
    expect(await widths(), 'every drawing as it was before the cancelled pinch').toEqual(before);
    expect((await placeAt(f, mid)).page, 'the same page under the fingers').toBe(place.page);
    const moved = await movedFrom(f, place, mid);
    expect(Math.abs(moved.dx), `the place under the fingers moved ${moved.dx} px across`).toBeLessThanOrEqual(2);
    expect(Math.abs(moved.dy), `the place under the fingers moved ${moved.dy} px down`).toBeLessThanOrEqual(2);
    expect(await f.evaluate(() => document.getElementById('pages')!.style.transform), 'no scale left on the pages').toBe('');
  }, {}, { device: 'iPhone 15 Pro' });
}, 180000);

// The operator's recording on 12 December: reading page 7, the phone turned
// to landscape and back, and the view was on page 3. The parent sizes are the
// recording's, and the frame is the parent less the app's own bars. Each
// turn keeps the place at the screen's top-left; across the page only where
// the page is wider than the screen, since a fitted page cannot scroll sideways.
runIf('a rotation keeps the page being read', async () => {
  await deviceStory('preview-pdf-rotation', async (stack, screen) => {
    const f = await paperAt(stack, screen, 'omicron', 7);
    await f.evaluate(() => {
      const r = document.querySelector('.page[data-page="7"]')!.getBoundingClientRect();
      scrollBy(0, r.top + r.height / 2 - innerHeight / 2);
    });
    expect((await placeAt(f, await middle(f))).page, 'page 7 at mid-screen').toBe('7');
    const size = () => f.evaluate(() => `${innerWidth}x${innerHeight}`);
    expect(await size()).toBe('393x679');
    const topLeft = { x: 0, y: 0 };
    const turn = async (width: number, height: number, frame: string, across: boolean) => {
      const place = await placeAt(f, topLeft);
      await screen.resize(width, height);
      await screen.waitFor(async () => (await size()) === frame, `the viewer's frame ${frame} at ${width}x${height}`);
      await twoFrames(f);
      const moved = await movedFrom(f, place, topLeft);
      expect(Math.abs(moved.dy), `at ${width}x${height} page ${place.page}'s place at the top-left moved ${moved.dy} px down`).toBeLessThanOrEqual(2);
      if (across) expect(Math.abs(moved.dx), `at ${width}x${height} it moved ${moved.dx} px across`).toBeLessThanOrEqual(2);
    };
    await turn(852, 793, '852x679', false);
    await turn(852, 393, '852x279', false);
    await pinch(f, { mid: await middle(f), ratio: 1.43, moves: 20, end: 'lift' });
    await screen.waitFor(async () => await f.evaluate(() => {
      const w = document.querySelector('.page[data-page="7"]')!.getBoundingClientRect().width;
      return Math.abs(w - (innerWidth - 16) * 1.43) <= 2 && document.getElementById('pages')!.style.transform === '';
    }), 'the pages laid out at 143%');
    await turn(852, 852, '852x738', true);
    await turn(393, 793, '393x679', true);
    await redrawnAt(screen, f, await rasterWidth(f, 1.43));
    await expectCanvasesBounded(f, 'rotation');
    await screen.shot('preview-pdf-rotation', { fullPage: false });
  }, {}, { device: 'iPhone 15 Pro', initScript: trackCanvasPeak });
}, 180000);

// The operator's recording on 12 December: zoomed deep into a paper and
// scrolling, the viewer's canvases reached 102 MiB without the app closing
// and 138 MiB when it closed. Each screen is waited on until it is drawn, so
// every drawing the scroll asks for is made.
async function deepZoomAndScroll(stack: Stack, screen: Screen, resident: string, size: PageSize, what: string): Promise<void> {
  const f = await paperAt(stack, screen, resident, 3, size);
  await pinch(f, { mid: await middle(f), ratio: 1.7, moves: 20, end: 'lift' });
  const at170 = await rasterWidth(f, 1.7, size);
  await redrawnAt(screen, f, at170);
  for (let step = 0; step < 6; step += 1) {
    await f.evaluate(() => scrollBy(0, innerHeight));
    await redrawnAt(screen, f, at170);
  }
  await pinch(f, { mid: await middle(f), ratio: 2.5 / 1.7, moves: 20, end: 'lift' });
  await redrawnAt(screen, f, await rasterWidth(f, 2.5, size));
  await pinch(f, { mid: await middle(f), ratio: 4 / 2.5, moves: 20, end: 'lift' });
  await redrawnAt(screen, f, await rasterWidth(f, 4, size));
  await expectCanvasesBounded(f, what);
}

runIf('deep zoom and scroll', async () => {
  await deviceStory('preview-pdf-deep-zoom', async (stack, screen) => {
    await deepZoomAndScroll(stack, screen, 'pi', A4, 'deep zoom and scroll');
    await screen.shot('preview-pdf-deep-zoom', { fullPage: false });
  }, {}, { device: 'iPhone 15 Pro', initScript: trackCanvasPeak });
}, 240000);

// Short, wide pages, 3.5 times as wide as tall: at 400% six capped drawings
// fit in the drawn span, 108 MB. What holds the bound for them is the pixel
// budget and the release of every page outside it, not the span.
runIf('deep zoom and scroll on short, wide pages', async () => {
  await deviceStory('preview-pdf-deep-zoom-wide', async (stack, screen) => {
    await deepZoomAndScroll(stack, screen, 'rho', { width: 595, height: 170 }, 'deep zoom and scroll on short, wide pages');
    await screen.shot('preview-pdf-deep-zoom-wide', { fullPage: false });
  }, {}, { device: 'iPhone 15 Pro', initScript: trackCanvasPeak });
}, 240000);

// A zoom redraws a page into a new canvas and puts it in the old one's
// place. A finger that landed on the old canvas sends its lift there, to a
// node no longer in the document, so the lift reaches no listener, the
// tracker keeps the finger, and the next touch's first finger makes a pair
// with it: a swipe became a pinch.
runIf('a finger lifting on a replaced canvas still reaches the viewer', async () => {
  await deviceStory('preview-pdf-pinch-replaced', async (stack, screen) => {
    const f = await paperAt(stack, screen, 'xi', 7);
    const mid = await middle(f);
    // `pinch` lifts the second finger first, which ends the pinch and starts the
    // redraw, then the first: the lift that meets the replaced canvas.
    const lastLift = { x: mid.x - 60, y: mid.y };
    await f.evaluate((at) => {
      const w = window as unknown as { __noted: Element; __seen: string[] };
      // Through the page element: a canvas is not a hit target.
      w.__noted = document.elementFromPoint(at.x, at.y)!.closest('.page')!.querySelector('canvas')!;
      w.__seen = [];
      const pagesEl = document.getElementById('pages')!;
      for (const type of ['pointerdown', 'pointerup']) {
        pagesEl.addEventListener(type, (e) => w.__seen.push(`${type} ${(e as PointerEvent).pointerId}`));
      }
    }, lastLift);
    await screen.page.evaluate(() => {
      const w = window as unknown as { __pinches: string[] };
      w.__pinches = [];
      window.addEventListener('message', (e) => {
        const m = e.data as { t?: string; phase?: string } | null;
        if (m?.t === 'pinch') w.__pinches.push(m.phase!);
      });
    });
    await pinch(f, {
      mid, ratio: 1.5, moves: 10, end: 'lift',
      betweenLifts: () => screen.waitFor(
        async () => await f.evaluate(() => !(window as unknown as { __noted: Element }).__noted.isConnected),
        'the canvas under the last finger replaced by the zoom\u2019s redraw',
      ),
    });
    const pinchesBefore = await screen.page.evaluate(() => (window as unknown as { __pinches: string[] }).__pinches.length);
    await swipe(f, { from: { x: mid.x, y: mid.y + 100 }, dy: -150, moves: 5 });
    await screen.nextFrame();
    const seen = await f.evaluate(() => (window as unknown as { __seen: string[] }).__seen);
    const lifted = seen.indexOf(`pointerup ${FINGER_IDS[0]}`);
    const nextDown = seen.indexOf(`pointerdown ${FINGER_IDS[0]}`, seen.indexOf(`pointerdown ${FINGER_IDS[0]}`) + 1);
    expect(lifted, `the last finger\u2019s lift reached the viewer (seen: ${seen.join(', ')})`).toBeGreaterThanOrEqual(0);
    expect(lifted, `before the next touch began (seen: ${seen.join(', ')})`).toBeLessThan(nextDown);
    const after = await screen.page.evaluate((n) => (window as unknown as { __pinches: string[] }).__pinches.slice(n), pinchesBefore);
    expect(after, 'the swipe started no pinch').not.toContain('start');
  }, {}, { device: 'iPhone 15 Pro' });
}, 180000);

// The operator's iPhone runs iOS 18, whose Safari lacks these built-ins, and
// Playwright's WebKit has them. Deleting them before any script loads, in the
// app and in the viewer's frame alike, makes this engine behave like that
// phone for pdf.js. The modern pdf.js build calls them unguarded and cannot
// open a PDF here, the legacy build carries its own copies and can.
// `Promise.withResolvers` stays: Safari 17.4 has it, and the legacy build
// calls it unguarded too.
function removeNewerBuiltIns(): void {
  const gone: [object, string][] = [
    [Math, 'sumPrecise'], [Uint8Array, 'fromBase64'],
    [Uint8Array.prototype, 'toBase64'], [Uint8Array.prototype, 'toHex'], [Uint8Array, 'fromHex'],
    [globalThis, 'Float16Array'], [Math, 'f16round'], [Map.prototype, 'getOrInsertComputed'],
  ];
  for (const [owner, name] of gone) {
    try { delete (owner as Record<string, unknown>)[name]; } catch { /* absent or fixed */ }
    if (name in owner) Object.defineProperty(owner, name, { value: undefined, configurable: true, writable: true });
  }
  // Recorded now, before any page script runs: the legacy pdf.js build puts
  // its own copies back once it loads, so a later look would find them.
  (globalThis as Record<string, unknown>).__stillPresent = gone
    .filter(([owner, name]) => (owner as Record<string, unknown>)[name] !== undefined)
    .map(([, name]) => name);
}

runIf('a PDF is drawn when the engine lacks the built-ins iOS 18 lacks', async () => {
  await deviceStory('preview-pdf-ios18', async (stack, screen) => {
    await stack.startResident('lambda');
    seed(stack.dir, 'lambda', { 'paper.pdf': pdfFixture(2, 'paper') });
    await screen.open();
    await screen.tap('lambda');
    await openFiles(screen);
    await screen.waitForText('paper.pdf');
    await screen.page.locator('[data-entry="paper.pdf"] .rowhit').tap();
    const f = await viewer(screen);
    const present = await f.evaluate(() => (globalThis as Record<string, unknown>).__stillPresent);
    expect(present, 'the built-ins still present in the frame before its scripts ran').toEqual([]);
    const drawn = await visibleDrawn(screen, f, 'the first page drawn with ink');
    expect(drawn.pages[0]!.canvas!.ink).toBeGreaterThan(0);
  }, {}, { device: 'iPhone XR', initScript: removeNewerBuiltIns });
}, 180000);

runIf('a .tex file opens on its PDF in the app, and App off shows its source', async () => {
  await deviceStory('preview-tex', async (stack, screen) => {
    await stack.startResident('kappa');
    seed(stack.dir, 'kappa', {
      'paper/intro.tex': '\\documentclass{article}\n\\begin{document}\n\\section{Introduction}\n\\end{document}\n',
      'paper/intro.pdf': pdfFixture(3, 'intro'),
    });
    await screen.open();
    await screen.tap('kappa');
    await openFiles(screen);
    await screen.waitForText('paper');
    await screen.page.locator('[data-entry="paper"] .rowhit').tap();
    await screen.waitForText('intro.tex');
    await screen.page.locator('[data-entry="intro.tex"] .rowhit').tap();

    const f = await viewer(screen);
    expect(await screen.count('[data-file-body] > iframe[data-pdf-frame]')).toBe(1);
    await visibleDrawn(screen, f, 'the PDF beside the .tex file drawn with ink');
    expect(await screen.page.locator('[data-file-switch]').isChecked()).toBe(true);
    const sw = await target(screen, '[data-editor-screen] .word-switch');
    const bar = await screen.box('[data-editor-screen] > [data-session-top]');
    expect(bar.x + bar.width - (sw.x + sw.width), 'the switch ends at the bar\u2019s right').toBeLessThan(24);
    expect(await screen.page.locator('[data-edit-bar]').isVisible(), 'no bottom bar over the PDF').toBe(false);
    const body = await screen.box('[data-file-body]');
    const frame = await screen.box('iframe[data-pdf-frame]');
    expect(Math.round(frame.height)).toBe(Math.round(body.height));
    const viewportHeight = await screen.page.evaluate(() => innerHeight);
    expect(Math.round(body.y + body.height), 'to the bottom of the screen').toBe(viewportHeight);
    await screen.assertNoOverflow();
    await screen.shot('preview-tex', { fullPage: false });

    await screen.page.locator('[data-editor-screen] .word-switch').tap();
    await screen.waitForSelector('[data-editor-host] .cm-content');
    expect(await screen.count('iframe')).toBe(0);
    await screen.shot('preview-tex-source', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 180000);

async function target(screen: Screen, sel: string): Promise<{ x: number; y: number; width: number; height: number }> {
  const b = await screen.box(sel);
  expect(b.height, `${sel} is ${b.height}px tall`).toBeGreaterThanOrEqual(44);
  expect(b.width, `${sel} is ${b.width}px wide`).toBeGreaterThanOrEqual(44);
  return b;
}

// One path box on every file screen. A long path at rest ends in an ellipsis,
// and with focus the input holds the whole path to edit.
const LONG_NAME = 'a-very-long-file-name-that-runs-past-the-edge-of-the-path-box';

runIf('the path box: a long path ends in an ellipsis at rest and is whole with focus, and the PDF viewer draws the same box read-only', async () => {
  await deviceStory('preview-path-box', async (stack, screen) => {
    await stack.startResident('kappa');
    seed(stack.dir, 'kappa', { [`${LONG_NAME}.txt`]: 'notes\n', [`${LONG_NAME}.pdf`]: pdfFixture(1, 'long') });
    await screen.open();
    await screen.tap('kappa');
    await openFiles(screen);
    await screen.waitForText(`${LONG_NAME}.txt`);
    await screen.tap(`${LONG_NAME}.txt`);
    const editor = '[data-file-path]';
    await screen.waitForSelector(editor);
    const rest = await screen.page.locator(editor).evaluate((e) => {
      const input = e as HTMLInputElement;
      return { overflow: getComputedStyle(input).textOverflow, cut: input.scrollWidth > input.clientWidth };
    });
    expect(rest).toEqual({ overflow: 'ellipsis', cut: true });
    await screen.shot('path-box-editor', { fullPage: false });
    const measure = (input: string) => screen.page.locator(input).evaluate((e) => {
      const r = e.closest('.field')!.getBoundingClientRect();
      return { x: r.x, y: r.y, width: r.width, height: r.height, font: getComputedStyle(e).fontSize };
    });
    const editorBox = await measure(editor);
    await screen.page.locator(editor).focus();
    expect(await screen.page.locator(editor).inputValue()).toBe(`${LONG_NAME}.txt`);
    await screen.page.locator(editor).blur();

    // The PDF viewer draws the same box, read-only: a tap raises no keyboard
    // and typing changes nothing.
    await screen.page.locator('[data-file-back]').tap();
    await screen.waitForText(`${LONG_NAME}.pdf`);
    await screen.page.locator(`[data-entry="${LONG_NAME}.pdf"] .rowhit`).tap();
    const shown = '[data-preview-path]';
    await screen.waitForSelector(shown);
    expect(await measure(shown)).toEqual(editorBox);
    expect(await screen.page.locator(shown).getAttribute('readonly')).toBe('');
    const ring = () => screen.page.locator(shown).evaluate((e) => {
      const cs = getComputedStyle(e.closest('.field')!);
      return { outline: cs.outlineStyle, border: cs.borderTopColor };
    });
    const resting = await ring();
    await screen.page.locator(shown).tap();
    await screen.nextFrame();
    expect(await ring(), 'a tap draws no ring on a box that cannot be typed in').toEqual(resting);
    await screen.page.keyboard.type('x');
    expect(await screen.page.locator(shown).inputValue()).toBe(`${LONG_NAME}.pdf`);
    expect(await screen.page.locator('[data-preview-shell]').count(), 'the viewer stays open').toBe(1);
    await screen.page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await screen.shot('path-box-viewer', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 120_000);
