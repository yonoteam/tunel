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
import { deviceCanRun } from './prerequisites.js';
import { PDF_PAGE_HEIGHT, PDF_PAGE_WIDTH, pdfFixture } from '../helpers/pdf-fixture.js';
import { openFiles } from './reader-fixtures.js';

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
    // The viewer draws within [-1, 2] screens and releases past [-3, 4], so at
    // most seven screens of pages, plus a page cut at each end, hold a canvas.
    const pageHeight = fitted.bottom - fitted.top + 8;
    const bound = Math.ceil((7 * first.screen) / pageHeight) + 2;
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

    // Zoom: the parent asks, as a pinch ends. A page on screen is drawn again at
    // twice the raster, with ink.
    await screen.page.evaluate(() => {
      const frame = document.querySelector('iframe[data-pdf-frame]') as HTMLIFrameElement;
      frame.contentWindow!.postMessage({ t: 'zoom', scale: 2 }, '*');
    });
    await screen.waitFor(async () => {
      const z = await pages(f);
      return z.pages.some((p) => onScreen(p, z.screen) && p.canvas !== null && p.canvas.ink > 0
        && Math.abs(p.canvas.width - 2 * rasterAt1) <= 2);
    }, 'a page on screen redrawn at twice the raster');
    await screen.shot('preview-pdf-zoom2', { fullPage: false });

    // Back is drawn in the app, so the way out is on screen and lands on the folder.
    await screen.page.locator('[data-preview-back]').tap();
    await screen.waitForSelector('[data-files-shell]');
    expect(await screen.count('iframe')).toBe(0);
    expect(await screen.page.locator('[data-entry="paper.pdf"]').count()).toBe(1);
  }, {}, HOME_SCREEN);
}, 300000);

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
    const bar = await screen.box('[data-editor-screen] > .filesnav');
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
