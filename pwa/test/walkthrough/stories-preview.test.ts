// @vitest-environment jsdom
//
// These stories tap files in the explorer and verify PDF bytes over the real HTTPS route,
// across signed requests, file opening, descriptor handoff, token storage and the app's
// own fetch. Isolated tests of those components cannot establish that the complete route
// serves a file.
//
// A PDF is drawn in the app, by pdf.js in a frame sandboxed with `allow-scripts` alone.
// jsdom loads no frame, so these stories answer for the viewer: they post its `ready`
// from the frame's own window, then check that the app fetched the capability itself
// and transferred exactly the file's bytes into that frame. The view never leaves the
// app: `location.assign` is never called. Drawing, scrolling and zoom are measured in
// WebKit in `pwa/test/device/stories-preview.test.ts`.
//
// Only PDF content receives a preview token. The first bytes determine its kind, even
// under a misleading filename. HTML rows open as apps in `stories-apps.test.ts`. Separate
// files let vitest run stories in parallel. Importing helpers from a test file would run
// that file's stories twice.
import { test, expect, vi } from 'vitest';
import { mkdirSync, writeFileSync, readFileSync, unlinkSync, truncateSync } from 'node:fs';
import { PREVIEW_MAX_BYTES } from '../../src/views/reader-limits.js';
import https from 'node:https';
import path from 'node:path';
import { startStack, binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { pdfFixture } from '../helpers/pdf-fixture.js';
import { Phone } from './phone.js';
import { openTheFiles } from './flows.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));


/** Derive the port from the stack's origin, since `startStack` allocates it and exposes no
 * separate port field. */
function urlParts(origin: string): { hostname: string; port: string } {
  const u = new URL(origin);
  return { hostname: u.hostname, port: u.port };
}

/** The helper uses `node:https` to inspect the preview route's response headers as well as
 * its body.
 * Each stack creates a private CA, so `rejectUnauthorized: false` permits that untrusted
 * issuer. The certificate still matches the requested origin. */
function getThroughTunnel(stack: Stack, pathname: string): Promise<{
  status: number; body: string; headers: Record<string, string | string[] | undefined>;
}> {
  // Text decoding preserves every fixture byte because `pdfFixture` contains only ASCII.
  return new Promise((resolve, reject) => {
    const req = https.request(
      { ...urlParts(stack.httpsUrl), path: pathname, rejectUnauthorized: false },
      (res) => {
        let body = '';
        res.on('data', (c) => { body += c; });
        res.on('end', () => resolve({ status: res.statusCode!, body, headers: res.headers }));
      },
    );
    req.on('error', reject);
    req.end();
  });
}


/** The explorer shell appears before its listing arrives. Wait for the entry: tapping
 * immediately after `openTheFiles` raced the listing in two observed failures. */
async function tapEntry(phone: Phone, name: string): Promise<void> {
  await phone.until(`${name} is listed`, () => phone.$(`[data-entry="${name}"]`), 15000);
  phone.tap(`[data-entry="${name}"] .rowhit`);
}

async function drawnInApp(phone: Phone, previous: Element | null = null): Promise<{
  url: string; bytes: string; frame: HTMLIFrameElement;
}> {
  await phone.until('the viewer frame is on screen', () => {
    const f = phone.$('iframe[data-pdf-frame]');
    return f !== null && f !== previous;
  }, 15000);
  const frame = phone.$('iframe[data-pdf-frame]') as HTMLIFrameElement;
  // Scripts only: with same-origin as well, the viewer would run as the app.
  expect(frame.getAttribute('sandbox')).toBe('allow-scripts');
  expect(frame.getAttribute('src')).toBe('/pdf-viewer.html');
  const win = frame.contentWindow!;
  const post = vi.spyOn(win, 'postMessage');
  const fetched: string[] = [];
  const real = globalThis.fetch;
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    fetched.push(String(input));
    return real(input, init);
  }) as typeof fetch;
  try {
    window.dispatchEvent(new MessageEvent('message', { data: { t: 'ready' }, source: win }));
    await phone.until('the bytes are handed to the viewer', () => post.mock.calls.length > 0, 15000);
  } finally {
    globalThis.fetch = real;
  }
  expect(fetched).toHaveLength(1);
  const url = fetched[0]!;
  expect(url).toMatch(/^\/preview\/[0-9a-f]{64}$/);
  const [message, target, transfer] = post.mock.calls[0]! as unknown as [
    { t: string; bytes: ArrayBuffer }, string, ArrayBuffer[],
  ];
  expect(message.t).toBe('pdf');
  expect(target).toBe('*');
  expect(transfer).toEqual([message.bytes]);
  expect(phone.navigations, 'the view never leaves the app').toEqual([]);
  return { url, bytes: Buffer.from(message.bytes).toString('latin1'), frame };
}

/** The descriptor handoff must preserve file bytes. The HTTP route receives no source
 * pathname. */
async function servesThePdf(stack: Stack, url: string, pdf: string): Promise<void> {
  const r = await getThroughTunnel(stack, url);
  expect(r.status).toBe(200);
  expect(r.headers['content-type']).toBe('application/pdf');
  expect(r.body).toBe(pdf);
}

/** Seed files before launch. The helper `startResident` reuses this directory and adds its
 * mandate without replacing existing files. */
function seed(stack: Stack, resident: string, files: Record<string, string>): string {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  for (const [name, body] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    writeFileSync(path.join(dir, name), body);
  }
  return dir;
}


runIf('only a real PDF is previewed, whatever a file is named', async () => {
  await story('preview-pdf-only', async (stack) => {
    // The filename selects the screen, but only the server can inspect the first bytes
    // and reject HTML saved under a PDF name.
    const pdf = pdfFixture(1, 'paper');
    seed(stack, 'alpha', { 'notreally.pdf': '<!doctype html><h1>Findings</h1>', 'paper.pdf': pdf });
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'notreally.pdf');
    await phone.until('the server refuses non-PDF content with its cause',
      () => phone.$('[data-preview-state="refused"]'));
    expect(phone.screen()).toContain('This file could not be shown as a document.');
    expect(phone.navigations, 'a file that is not a PDF sends the view nowhere').toEqual([]);
    expect(phone.$('iframe'), 'nothing is framed for it').toBe(null);
    expect(phone.$('[data-scripts-switch]')).toBe(null);
    expect(phone.$('[data-preview-source]')).toBe(null);

    phone.tap('[data-preview-back]');
    await phone.until('the explorer is back', () => phone.$('[data-files-shell]'), 10000);
    expect(phone.$('[data-entry="notreally.pdf"]')).not.toBe(null);

    await tapEntry(phone, 'paper.pdf');
    const drawn = await drawnInApp(phone);
    expect(drawn.bytes).toBe(pdf);
    await servesThePdf(stack, drawn.url, pdf);
  });
}, 120000);

runIf('a second preview retires the first token', async () => {
  await story('preview-supersede', async (stack) => {
    const a = pdfFixture(1, 'alpha');
    const b = pdfFixture(1, 'beta');
    expect(a).not.toBe(b);
    seed(stack, 'beta', { 'a.pdf': a, 'b.pdf': b });
    const modelId = await stack.startResident('beta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'a.pdf');
    const first = await drawnInApp(phone);
    expect(first.bytes).toBe(a);

    phone.tap('[data-preview-back]');
    await phone.until('the listing is back', () => phone.$('[data-entry="b.pdf"]'), 10000);
    expect(phone.$('iframe'), 'the viewer goes with its screen').toBe(null);
    await tapEntry(phone, 'b.pdf');
    const second = await drawnInApp(phone, first.frame);
    expect(second.url).not.toBe(first.url);
    expect(second.bytes).toBe(b);

    // A second mint retires the session's first token and releases the store's descriptor
    // reference. A store that only deleted the token name would also return 404, so this
    // assertion does not verify descriptor release. Fetch the second URL too: the old
    // URL's 404 alone cannot establish that the new token works.
    expect((await getThroughTunnel(stack, first.url)).status).toBe(404);
    await servesThePdf(stack, second.url, b);
  });
}, 90000);

runIf('a viewer that becomes ready after its token has expired says nothing came back', async () => {
  // Configure expiry through `startStack`: the daemon has already read its config by the
  // time the story runs, so assigning a field afterwards has no effect. Keep production
  // windows long enough for document paging and a web view suspended across a lock.
  // Shorten only this stack's config for the test.
  //
  // Allow two seconds, counted from mint, because `dies_at` is set at mint and never
  // moves. A few hundred milliseconds could expire under gate load before the frame is
  // even on screen.
  await story('preview-expiry', async (stack) => {
    const pdf = pdfFixture(1, 'alpha');
    seed(stack, 'gamma', { 'a.pdf': pdf, 'b.pdf': pdfFixture(1, 'beta') });
    const modelId = await stack.startResident('gamma');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    // A live token first, since an unminted token also returns 404.
    await tapEntry(phone, 'a.pdf');
    const live = await drawnInApp(phone);
    expect(live.bytes).toBe(pdf);
    // Start after the live redemption, which extends the idle window. Waiting beyond the
    // fixed cap guarantees expiry despite that extension.
    await testWindow(2500, 'longer than the 2000 ms lifetime this stack configures');
    expect((await getThroughTunnel(stack, live.url)).status).toBe(404);

    // A frame whose viewer is slower than the token's window: the app's own fetch is
    // refused, and the screen says so rather than staying on a blank frame.
    phone.tap('[data-preview-back]');
    await tapEntry(phone, 'b.pdf');
    await phone.until('the viewer frame is on screen', () => {
      const f = phone.$('iframe[data-pdf-frame]');
      return f !== null && f !== live.frame;
    }, 15000);
    const slow = phone.$('iframe[data-pdf-frame]') as HTMLIFrameElement;
    await testWindow(2500, 'the new token expires before the viewer says it is ready');
    window.dispatchEvent(new MessageEvent('message', { data: { t: 'ready' }, source: slow.contentWindow }));
    await phone.until('the screen says nothing came back', () => phone.$('[data-preview-state="unanswered"]'), 15000);
    expect(phone.$('iframe'), 'no blank frame is left behind').toBe(null);
    expect(phone.navigations).toEqual([]);
  }, { previewExpiryMs: 2000 });
}, 90000);

runIf('a PDF is drawn in the app, from its own bytes, and never leaves it', async () => {
  await story('preview-pdf', async (stack) => {
    // A long paper: forty pages, as a resident's report or a compiled thesis can be.
    const pdf = pdfFixture(40, 'paper');
    const notes = pdfFixture(1, 'notes');
    seed(stack, 'delta', { 'paper.pdf': pdf, 'notes.pdf': notes });
    const modelId = await stack.startResident('delta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'paper.pdf');
    const drawn = await drawnInApp(phone);
    expect(drawn.bytes, 'every byte of the file reaches the viewer').toBe(pdf);
    expect(phone.$('[data-preview-shell]')).not.toBe(null);
    expect(phone.$('[data-preview-back]')).not.toBe(null);
    expect(phone.$('[data-preview-note]'), 'and nothing said about limits').toBe(null);

    // The app fetches it, same origin.
    const opened = await getThroughTunnel(stack, drawn.url);
    expect(opened.status).toBe(200);
    expect(opened.headers['content-type']).toBe('application/pdf');
    expect(opened.body).toBe(pdf);
    const csp = String(opened.headers['content-security-policy']);
    expect(csp).toContain("default-src 'none'");
    expect(opened.headers['cache-control']).toBe('no-store');
    expect(opened.headers['x-content-type-options']).toBe('nosniff');

    // Further events redraw the screen, never the viewer: it holds the reading position.
    await testWindow(1500, 'several heartbeats arrive in this, and none may rebuild the viewer');
    expect(phone.$('iframe[data-pdf-frame]'), 'the same frame').toBe(drawn.frame);

    phone.tap('[data-preview-back]');
    await tapEntry(phone, 'notes.pdf');
    const second = await drawnInApp(phone, drawn.frame);
    expect(second.url).not.toBe(drawn.url);
    expect(second.bytes).toBe(notes);
  });
}, 90000);

runIf('a .tex file opens on its PDF beside it, and only that one', async () => {
  await story('preview-tex', async (stack) => {
    const pdf = pdfFixture(3, 'intro');
    seed(stack, 'kappa', {
      'paper/intro.tex': '\\section{Introduction}\n',
      'paper/intro.pdf': pdf,
      // A PDF of the same name in another folder is not this file's PDF, though the
      // resolver's suffix rule would answer `notes/lonely.pdf` with it.
      'notes/lonely.tex': '\\section{Alone}\n',
      'old/notes/lonely.pdf': pdfFixture(1, 'elsewhere'),
    });
    const modelId = await stack.startResident('kappa');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'paper');
    await tapEntry(phone, 'intro.tex');
    const drawn = await drawnInApp(phone);
    expect(drawn.bytes, 'the sibling PDF, whole').toBe(pdf);
    expect(phone.$('[data-file-body] > iframe[data-pdf-frame]'), 'drawn as the file\u2019s App view').toBe(drawn.frame);
    const sw = phone.$('[data-file-switch]') as HTMLInputElement;
    expect(sw.checked).toBe(true);

    sw.click();
    await phone.until('the editor is on screen', () => phone.$('[data-editor-host]'), 15000);
    expect(phone.$('iframe')).toBe(null);
    (phone.$('[data-file-switch]') as HTMLInputElement).click();
    const again = await drawnInApp(phone, drawn.frame);
    expect(again.url).not.toBe(drawn.url);
    expect(again.bytes).toBe(pdf);

    phone.tap('[data-file-back]');
    await phone.until('the folder is back', () => phone.$('[data-files-shell]'), 10000);
    const field = phone.$('[data-files-path]') as HTMLInputElement;
    field.focus();
    field.value = 'notes/lonely.tex';
    field.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    await phone.until('lonely.tex is in the editor', () => phone.$('[data-editor-screen][data-editor-path="notes/lonely.tex"] [data-editor-host]'), 15000);
    expect(phone.$('[data-file-switch]')?.closest('label')?.isConnected ?? false, 'no switch').toBe(false);
    expect(phone.$('iframe')).toBe(null);
    expect(phone.navigations).toEqual([]);
  });
}, 90000);

runIf('a stack that was never told where the preview socket is still serves one', async () => {
  await story('preview-derived-socket', async (stack) => {
    // A phone deploy bundle can carry only `bin/*`, `pwa/` and `meta.json`, excluding
    // config files. A server without `preview_socket` must therefore work with both
    // daemons deriving it from their shared control-plane socket. Fetching the document
    // verifies binding, descriptor transfer and serving, beyond the equal-path assertion
    // a unit test can make. Other preview stories explicitly configure the socket.
    const pdf = pdfFixture(1, 'derived');
    seed(stack, 'epsilon', { 'derived.pdf': pdf });
    const modelId = await stack.startResident('epsilon');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'derived.pdf');
    // A wrong derived path prevents descriptor transfer and produces no `preview_ready`,
    // so no frame is ever drawn and this wait fails naming it.
    const drawn = await drawnInApp(phone);
    expect(drawn.bytes).toBe(pdf);
  }, { derivePreviewSocket: true });
}, 90000);

runIf('preview refusals explain files changed since listing and an unavailable handoff', async () => {
  await story('preview-refusal-causes', async stack => {
    const work = seed(stack, 'refusals', {'grown.pdf': pdfFixture(1, 'grown'), 'gone.pdf': pdfFixture(1, 'gone'),
      'socket.pdf': pdfFixture(1, 'socket')});
    const id = await stack.startResident('refusals');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, id);
    await phone.until('the original small file is listed', () => phone.$('[data-entry="grown.pdf"]'));
    truncateSync(path.join(work, 'grown.pdf'), PREVIEW_MAX_BYTES + 1);
    await tapEntry(phone, 'grown.pdf');
    await phone.until('the server reports the new size', () => phone.$('[data-preview-state="refused"]'));
    expect(phone.screen()).toContain('This file is too large to show.');
    phone.tap('[data-preview-back]');
    await phone.until('the soon deleted file is listed', () => phone.$('[data-entry="gone.pdf"]'));
    unlinkSync(path.join(work, 'gone.pdf'));
    await tapEntry(phone, 'gone.pdf');
    await phone.until('the deleted file is refused', () => phone.$('[data-preview-state="refused"]'));
    expect(phone.screen()).toContain('Nothing is there any more.');
    phone.tap('[data-preview-back]');
    await phone.until('the valid file is listed', () => phone.$('[data-entry="socket.pdf"]'));
    await stack.withControlPlaneStopped(() => {
      const cfg = path.join(stack.dir, 'cp.toml');
      writeFileSync(cfg, readFileSync(cfg, 'utf8').replace(/^preview_socket = .*$/m,
        `preview_socket = ${JSON.stringify(path.join(stack.dir, 'unbound-preview.sock'))}`));
    });
    await tapEntry(phone, 'socket.pdf');
    await phone.until('the unavailable handoff is refused', () => phone.$('[data-preview-state="refused"]'));
    expect(phone.screen()).toContain('Couldn’t open. Try again.');
  });
}, 120_000);

runIf('a refused PDF beside a tex file shows its cause instead of loading', async () => {
  await story('preview-tex-refused', async stack => {
    seed(stack, 'tex-refused', {'paper.tex': '\\section{Paper}\n', 'paper.pdf': 'plain text'});
    const id = await stack.startResident('tex-refused');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, id);
    await tapEntry(phone, 'paper.tex');
    await phone.until('the tex PDF refusal is shown', () => phone.$('[data-file-pdf-refused]'));
    expect(phone.screen()).toContain('This file could not be shown as a document.');
    expect(phone.$('[data-file-loading]')).toBeNull();
  });
}, 90_000);
