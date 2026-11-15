// A PDF a resident wrote, on a real engine at iPhone metrics.
//
// The walkthrough proves the halves meet: a token is minted, the app sends
// this view to it, and the URL answers with the file's bytes and the route's
// own headers. What it cannot do is run an engine: jsdom navigates nowhere
// and lays nothing out, so "what does the operator actually see", and "what
// does a real engine do with that navigation", have no answer there.
//
// This file answers those, and is careful about which of them it can answer.
// **This engine draws no PDF.** WebKit on Linux has no viewer and turns the
// navigation into a download, so nothing here is evidence that a PDF is drawn,
// scrolls or zooms; a phone showed that. What is measured here is everything
// around it: that the view is sent to a minted token, what that token serves,
// what the screen is left on, and what a file that is *not* a PDF leaves on
// screen.
//
// `afterEach(teardownLiveDeviceStory)` is not optional: a device test file
// without it leaks a real `tunneld`, a real `tunel-cp` and a real resident
// every time a story times out, which is exactly when `deviceStory`'s own
// `finally` does not run.
import { test, expect, afterEach } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/* ---------------------------------------------------------------------------
 * The fixtures
 * ------------------------------------------------------------------------- */

/** A page a model saved under a PDF name: a heading, and a script that would
 *  say so if it ever ran. It is not a PDF, so nothing may ever lay the first
 *  out or run the second. */
const PAGE_WITH_A_SCRIPT = `<!doctype html><meta charset=utf-8>
<title>Findings</title>
<body style="font:16px system-ui">
<h1>Findings</h1>
<p>a paragraph a model wrote</p>
<script>console.log('SCRIPT-RAN')</script>
</body>`;

/** A one-page PDF with something visibly on the page, built here rather than
 *  checked in.
 *
 *  Two properties it needs and a minimal `%PDF` header does not have. It has
 *  to be **valid enough for a viewer to open** — a real cross-reference table
 *  whose offsets are computed from the bytes, not zeroes — because "the PDF
 *  did not render" is worth nothing as a finding if the fixture was malformed.
 *  And it has to **paint something**: a page with no content stream renders as
 *  a white rectangle, which no screenshot can tell from a frame that rendered
 *  nothing at all. So it draws a black square over most of the page, using no
 *  font, since a missing font is one more way a page can come out blank for a
 *  reason that is not the question being asked. Every byte is ASCII, so the
 *  string is the file. */
function onePagePdf(): string {
  const content = '0 0 0 rg\n20 20 160 160 re\nf\n';
  const bodies = [
    '<< /Type /Catalog /Pages 2 0 R >>',
    '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R >>',
    `<< /Length ${content.length} >>\nstream\n${content}endstream`,
  ];
  let out = '%PDF-1.4\n';
  const offsets: number[] = [];
  bodies.forEach((body, i) => {
    offsets.push(out.length);
    out += `${i + 1} 0 obj\n${body}\nendobj\n`;
  });
  const startxref = out.length;
  out += `xref\n0 ${bodies.length + 1}\n0000000000 65535 f \n`;
  for (const off of offsets) out += `${String(off).padStart(10, '0')} 00000 n \n`;
  out += `trailer\n<< /Size ${bodies.length + 1} /Root 1 0 R >>\nstartxref\n${startxref}\n%%EOF\n`;
  return out;
}

/** Seeds one resident's own working directory. Written after the launch:
 *  `startResident` creates the directory itself, and the explorer reads the
 *  filesystem on demand rather than from anything captured at launch.
 *
 *  Copied from `stories-reader.test.ts` rather than imported, for the reason
 *  every helper in every device and walkthrough story file is a copy:
 *  importing out of a test file loads it, and its stories then run a second
 *  time — more real stacks in a worker already running one. */
function seed(stackDir: string, resident: string, files: Record<string, string>): void {
  const work = path.join(stackDir, 'work', resident);
  for (const [rel, body] of Object.entries(files)) {
    const full = path.join(work, rel);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, body);
  }
}

/* ---------------------------------------------------------------------------
 * Reaching the preview
 * ------------------------------------------------------------------------- */

/** Opens the explorer the way a finger does: the folder button in the session
 *  header. A locator `.tap()` and not `Screen.tap`, which takes visible text —
 *  the button's only content is an SVG glyph. Copied from
 *  `stories-reader.test.ts`. */
async function openFiles(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-open-files]');
  await screen.page.locator('[data-open-files]').first().tap();
  await screen.waitForSelector('[data-files-shell]');
}

/** Every `/preview/` URL the page asks for, whether the engine answers it as
 *  a response or turns it into a download, from before anything is tapped.
 *
 *  This engine has no PDF viewer and downloads one, and which of the two
 *  events it raises for that is its own business, so both are recorded. */
function watchPreviewRequests(screen: Screen): string[] {
  const seen: string[] = [];
  screen.page.on('response', (r) => {
    if (r.url().includes('/preview/')) seen.push(r.url());
  });
  screen.page.on('download', (d) => seen.push(d.url()));
  return seen;
}

/** One GET of a preview URL against the stack's own HTTPS surface, from this
 *  test process rather than from the page: the status, the content type and
 *  the body.
 *
 *  `rejectUnauthorized: false` because each stack provisions its own
 *  certificate authority, so the certificate is untrusted rather than wrong.
 *  The body is decoded as text, which is exact for `onePagePdf`. */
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

/* ---------------------------------------------------------------------------
 * The stories
 * ------------------------------------------------------------------------- */

runIf('a page under a PDF name is never shown: the screen says nothing came back', async () => {
  await deviceStory('preview-pdf-only', async (stack, screen) => {
    await stack.startResident('alpha');
    seed(stack.dir, 'alpha', { 'notreally.pdf': PAGE_WITH_A_SCRIPT });
    // Opened before the watcher, which needs a page to listen on, and before
    // the tap, so no request the app makes can be missed.
    await screen.open();
    await screen.resize(414, 896);
    const requested = watchPreviewRequests(screen);

    await screen.tap('alpha');
    await openFiles(screen);
    await screen.waitForText('notreally.pdf');
    await screen.page.locator('[data-entry="notreally.pdf"] .rowhit').tap();

    // The server mints nothing for a file that does not begin as a PDF, and a
    // refused preview has no shape on the wire. So the phone reaches its own
    // preview deadline, and the state that deadline has always produced. The
    // wait is for that deadline to fire.
    await screen.waitForSelector('[data-preview-state="unanswered"]', 30000);

    // Nothing was fetched, nothing is framed, nothing is offered, and the
    // page a model wrote was neither laid out nor run on this origin.
    expect(requested, 'no token was minted, so nothing may be asked for').toEqual([]);
    expect(await screen.page.locator('iframe').count(), 'a page is never framed').toBe(0);
    expect(await screen.page.locator('[data-preview-open]').count()).toBe(0);
    expect(await screen.page.locator('[data-scripts-switch]').count()).toBe(0);
    expect(await screen.page.locator('[data-preview-source]').count()).toBe(0);
    expect(screen.page.url()).not.toContain('/preview/');
    expect(screen.consoleMessages()).not.toContain('SCRIPT-RAN');
    expect(await screen.page.locator('body').innerText()).not.toContain('Findings');

    // The whole screen, at the Home Screen app's size, for the controller to
    // look at: the way back, the file's name, its path and size, and the one
    // sentence.
    await screen.assertNoOverflow();
    await screen.shot('preview-pdf-only');

    // The one control on it is finger-sized at every width the app is held
    // to, and nothing runs off the edge.
    for (const width of [320, 375, 390, 414]) {
      await screen.resize(width, 896);
      const b = await screen.box('[data-preview-back]');
      expect(b.height, `${width}px: the way back is ${b.height}px tall`).toBeGreaterThanOrEqual(44);
      expect(b.width, `${width}px: the way back is ${b.width}px wide`).toBeGreaterThanOrEqual(44);
      await screen.assertNoOverflow();
      // The narrowest width, photographed while the screen is at it.
      if (width === 320) await screen.shot('preview-pdf-only-320');
    }
    await screen.resize(414, 896);

    // The explorer is still underneath, on the folder the tap was made in.
    await screen.page.locator('[data-preview-back]').tap();
    await screen.waitForSelector('[data-files-shell]');
    expect(await screen.page.locator('[data-entry="notreally.pdf"]').count()).toBe(1);
    await screen.shot('preview-pdf-only-back');
  });
}, 180000);

runIf('a preview is redeemable a second time, and a restart is not a second try', async () => {
  await deviceStory('preview-reload', async (stack, screen) => {
    const pdf = onePagePdf();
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
      { timeout: 15000, message: 'the view was never sent to the document' },
    ).toBeGreaterThan(0);
    const url = requested[0]!;
    expect(url).toMatch(/\/preview\/[0-9a-f]{64}$/);

    // A reload is a second GET, and a viewer pages a document by range, so a
    // token spent by its first request would draw nothing. Asserted rather
    // than argued: the same URL is fetched twice more, and each time it is the
    // file, as a PDF, byte for byte.
    for (const attempt of ['a second request', 'a third request']) {
      const r = await getPreview(url);
      expect(r.status, attempt).toBe(200);
      expect(r.contentType, attempt).toBe('application/pdf');
      expect(r.body, attempt).toBe(pdf);
    }

    // What a *page* reload costs, measured rather than assumed. The app keeps
    // its navigation in memory and persists only which directory each
    // session's explorer was last in, so a discarded and relaunched web view
    // comes back to the session list rather than to the document — the token
    // is not asked for again, and the operator taps the file a second time.
    // Stated here because "a preview survives a reload" is otherwise read as a
    // promise this app does not make.
    const before = requested.length;
    await screen.reload();
    await screen.waitForSelector('[data-resident]');
    expect(await screen.count('[data-preview-shell]')).toBe(0);
    expect(requested.length).toBe(before);
  });
}, 180000);

runIf('a PDF sends this view to the viewer, leaving the folder behind it', async () => {
  await deviceStory('preview-pdf', async (stack, screen) => {
    await stack.startResident('delta');
    const pdf = onePagePdf();
    seed(stack.dir, 'delta', { 'paper.pdf': pdf });
    await screen.open();

    await screen.tap('delta');
    await openFiles(screen);
    await screen.waitForText('paper.pdf');

    const fetched: string[] = [];
    screen.page.on('response', (r) => {
      if (r.url().includes('/preview/')) fetched.push(r.url());
    });
    const downloads: string[] = [];
    screen.page.on('download', (d) => downloads.push(d.url()));

    await screen.page.locator('[data-entry="paper.pdf"] .rowhit').tap();
    await expect.poll(
      () => fetched.length + downloads.length,
      { timeout: 15000, message: 'the view was never sent to the document' },
    ).toBeGreaterThan(0);
    expect([...fetched, ...downloads][0], 'sent to a minted token')
      .toMatch(/\/preview\/[0-9a-f]{64}$/);
    // And what that token serves is the file, as a PDF, byte for byte.
    const served = await getPreview([...fetched, ...downloads][0]!);
    expect(served.status).toBe(200);
    expect(served.contentType).toBe('application/pdf');
    expect(served.body).toBe(pdf);

    // **What this engine does with that navigation, asserted rather than
    // assumed.** It has no PDF viewer and turns the navigation into a
    // download, so this document is still the app — which is what makes every
    // assertion below reachable at all. Stated as an expectation rather than a
    // silent branch: an engine that *did* commit the navigation would fail
    // here, naming the reason, instead of skipping past assertions that had
    // quietly stopped applying.
    expect(
      screen.page.url(),
      'this engine downloads a PDF rather than navigating to it; if that has changed, '
      + 'this story needs rewriting rather than reinterpreting',
    ).not.toContain('/preview/');

    // Nothing framed, and the preview screen closed before the view was sent.
    // That ordering is the whole of what makes the way back useful: a document
    // restored from the engine's page cache returns as it was left, and what
    // it is left on has to be the folder rather than a screen for a document
    // just finished with.
    expect(await screen.page.locator('iframe').count(), 'a PDF must not be framed').toBe(0);
    expect(
      await screen.page.locator('[data-preview-shell]').count(),
      'the preview screen closes before the view goes',
    ).toBe(0);
    await screen.waitForSelector('[data-files-shell]');
    expect(
      await screen.page.locator('[data-entry="paper.pdf"]').count(),
      'the folder is the document left behind, so the way back has somewhere to land',
    ).toBe(1);
    await screen.assertNoOverflow();
    await screen.shot('preview-pdf');

    // **The way back itself is not asserted anywhere, and cannot be here.**
    // The operator asked for it after their phone left them in a viewer with
    // no route to the app, and the answer is the engine's own history rather
    // than anything tunel draws — so it needs an engine that commits the
    // navigation, which this one does not. It is theirs to confirm, and the
    // tracker says so rather than this story implying otherwise.
  });
}, 180000);
