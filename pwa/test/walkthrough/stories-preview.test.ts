// @vitest-environment jsdom
//
// A PDF a resident wrote, minted as a capability and served as its own HTTP
// response — driven end to end against a real `tunneld`, a real `tunel-cp`
// and a real resident.
//
// Every half of this feature landed with tests of its own: a signed action
// parsed from a hand-made payload, an opener called with a hand-made root, a
// descriptor handed to a listener a test built, a route asked for a token a
// test put in the store, and a screen rendered from a hand-made view. Not one
// of them had put a real file in front of a phone. These stories are where the
// halves meet: a file is written to a real disk, tapped in the explorer, and
// what comes back is checked as bytes over the real HTTPS surface.
//
// **jsdom navigates nowhere**, so "handed to the viewer and served" is always
// two assertions and never one. The phone is asked where the app sent this
// view; the tunnel is then asked, over its own TLS, what that URL answers
// with. A story that only read the URL would pass against a token nothing
// could redeem. What a real engine does with the navigation is the device
// layer's question and is asked there
// (`pwa/test/device/stories-preview.test.ts`).
//
// **Only a PDF is previewed, and the file's first bytes decide.** A page a
// model saved under a PDF name gets no token at all (`preview-pdf-only`), and
// a tap on a `.html` row opens it as an app (`stories-apps.test.ts`).
//
// Its own file rather than more of `stories-files.test.ts`, because vitest runs
// files in parallel — so `openTheFiles` is copied here deliberately. Importing
// it from a test file would load that file and run its stories a second time.
import { test, expect } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { startStack, binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { testWindow } from '../helpers/test-window.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/* ---------------------------------------------------------------------------
 * Asking the tunnel directly
 * ------------------------------------------------------------------------- */

/** The host and port of a `https://host:port` origin, as `https.request`
 *  wants them.
 *
 *  `Stack` exposes a URL and not a port — the port is chosen inside
 *  `startStack` and never handed out separately — so this reads it back off
 *  the origin rather than a story inventing one that would be some other
 *  server's. */
function urlParts(origin: string): { hostname: string; port: string } {
  const u = new URL(origin);
  return { hostname: u.hostname, port: u.port };
}

/** One GET against the stack's own HTTPS surface, with the status, the body
 *  and the headers it answered with.
 *
 *  `node:https` rather than `fetch`, and `rejectUnauthorized: false` rather
 *  than a trusted CA: each stack provisions its own certificate authority into
 *  its own scratch directory, so the certificate genuinely matches the origin
 *  being dialled and is untrusted rather than wrong. The headers are the point
 *  of using a raw request at all — the preview route is the one response on
 *  this surface that carries a policy of its own, and a body alone cannot show
 *  that. */
function getThroughTunnel(stack: Stack, pathname: string): Promise<{
  status: number; body: string; headers: Record<string, string | string[] | undefined>;
}> {
  // The body is decoded as text, which is exact for the fixtures here: every
  // byte of `minimalPdf` is ASCII.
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

/* ---------------------------------------------------------------------------
 * Driving the screen
 * ------------------------------------------------------------------------- */

/** Opens a session and then its files, the way a thumb does: the row in the
 *  list, then the folder button in the conversation's own header.
 *
 *  Copied from `stories-files.test.ts` — see this file's header for why every
 *  helper here is a copy rather than an import. */
async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}

/** Taps a row in the listing, once the listing has one.
 *
 *  The wait is not optional. `openTheFiles` returns when the explorer's shell
 *  is on screen, and the shell is drawn while the listing is still out — the
 *  screen reads `Loading…` for a round trip after it. Tapping straight after
 *  the shell appears is a race that two of these stories lost on the first run
 *  of this file. */
async function tapEntry(phone: Phone, name: string): Promise<void> {
  await phone.until(`${name} is listed`, () => phone.$(`[data-entry="${name}"]`), 15000);
  phone.tap(`[data-entry="${name}"] .rowhit`);
}

/** Waits for the app to send this view to a document for the `nth` time, and
 *  returns where it sent it.
 *
 *  A PDF is handed to the engine's own viewer the moment its token arrives,
 *  and the preview screen is closed before the view leaves — so the
 *  navigation the phone recorded is the only place the token can be read. */
async function navigatedTo(phone: Phone, nth: number): Promise<string> {
  await phone.until(
    `the view is sent to a document (${nth})`,
    () => phone.navigations.length >= nth,
    15000,
  );
  expect(phone.navigations.length, 'one navigation per answer, not one per frame received').toBe(nth);
  const nav = phone.navigations[nth - 1]!;
  expect(nav.url).toMatch(/^\/preview\/[0-9a-f]{64}$/);
  // **`assign`, never `replace`.** They differ in exactly one way — whether
  // the entry this app is sitting on survives — and that entry is the whole
  // of the way back.
  expect(nav.via, 'the app must stay in history').toBe('assign');
  return nav.url;
}

/** Asserts that `url` serves exactly `pdf`, as a PDF. The bytes on the disk
 *  come back through the descriptor handoff and out of a route that never saw
 *  the path they were read from. */
async function servesThePdf(stack: Stack, url: string, pdf: string): Promise<void> {
  const r = await getThroughTunnel(stack, url);
  expect(r.status).toBe(200);
  expect(r.headers['content-type']).toBe('application/pdf');
  expect(r.body).toBe(pdf);
}

/** Writes one file into a resident's own working directory and returns the
 *  directory, before the resident that owns it exists — `startResident`
 *  creates the same directory and adds `agents/mandate.md` beside whatever is
 *  already there. */
function seed(stack: Stack, resident: string, files: Record<string, string>): string {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  for (const [name, body] of Object.entries(files)) writeFileSync(path.join(dir, name), body);
  return dir;
}

/* ---------------------------------------------------------------------------
 * The stories
 * ------------------------------------------------------------------------- */

runIf('only a real PDF is previewed, whatever a file is named', async () => {
  await story('preview-pdf-only', async (stack) => {
    // A page a model saved under a PDF name, beside a real PDF. The name
    // decides which screen a tap opens; the file's own first bytes decide
    // whether there is anything to show, and the server is the only end that
    // has seen them.
    const pdf = minimalPdf('paper');
    seed(stack, 'alpha', { 'notreally.pdf': '<!doctype html><h1>Findings</h1>', 'paper.pdf': pdf });
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'notreally.pdf');
    // The server mints nothing for it and a refused preview has no shape on
    // the wire, so what the phone reaches is its own preview deadline
    // (`previewAnswerTimeoutMs`), and the state that deadline has always
    // produced. The wait below is for that deadline to fire.
    await phone.until(
      'the preview deadline fires and the screen says nothing came back',
      () => phone.$('[data-preview-state="unanswered"]'),
      25000,
    );
    // No token arrived, so nothing was opened and nothing is offered: the
    // view went nowhere, no document is framed, and there is no control
    // pointing at one.
    expect(phone.navigations, 'a file that is not a PDF sends the view nowhere').toEqual([]);
    expect(phone.$('iframe'), 'a page is never framed on this origin').toBe(null);
    expect(phone.$('[data-preview-open]')).toBe(null);
    expect(phone.$('[data-scripts-switch]')).toBe(null);
    expect(phone.$('[data-preview-source]')).toBe(null);

    // The explorer is still underneath, on the folder the tap was made in.
    phone.tap('[data-preview-back]');
    await phone.until('the explorer is back', () => phone.$('[data-files-shell]'), 10000);
    expect(phone.$('[data-entry="notreally.pdf"]')).not.toBe(null);

    // The real PDF, with an engine that will not navigate, so the screen the
    // operator is left on can be read: it shows Open, pointing at a token
    // that serves the file.
    phone.refuseNavigation = true;
    await tapEntry(phone, 'paper.pdf');
    await phone.until('Open is on screen', () => phone.$('[data-preview-open]'), 15000);
    const out = phone.$('[data-preview-open]') as HTMLAnchorElement;
    expect(out.textContent).toBe('Open');
    const href = out.getAttribute('href')!;
    expect(href).toMatch(/^\/preview\/[0-9a-f]{64}$/);
    await servesThePdf(stack, href, pdf);
  });
}, 120000);

runIf('a second preview retires the first token', async () => {
  await story('preview-supersede', async (stack) => {
    const a = minimalPdf('alpha');
    const b = minimalPdf('beta');
    expect(a).not.toBe(b);
    seed(stack, 'beta', { 'a.pdf': a, 'b.pdf': b });
    const modelId = await stack.startResident('beta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'a.pdf');
    const first = await navigatedTo(phone, 1);
    await servesThePdf(stack, first, a);

    // The screen was closed before the view left, so the folder is what is
    // on screen and the second row can be tapped from it.
    await phone.until('the listing is back', () => phone.$('[data-entry="b.pdf"]'), 10000);
    await tapEntry(phone, 'b.pdf');
    const second = await navigatedTo(phone, 2);
    expect(second).not.toBe(first);

    // One live token per session: the second mint retires the first, and
    // retiring it closes the descriptor it named. A store that only forgot the
    // name would answer 404 here too, which is why the second URL is asked as
    // well — a 404 for both would be a store that had lost the newcomer.
    expect((await getThroughTunnel(stack, first)).status).toBe(404);
    await servesThePdf(stack, second, b);
  });
}, 90000);

runIf('a token outlives its window and is refused', async () => {
  // The expiry is an option to `startStack`, not a field poked onto the stack
  // afterwards: by the time the story body runs, `tunneld` is already up with
  // its config written, and a later assignment reaches nothing.
  //
  // Two seconds, not the two minutes that ship. The shipped windows are what a
  // document paged over several minutes and a web view evicted across a lock
  // need, and are reasoned about where they are declared; a story cannot wait
  // them out, and shortening the constants so it could would leave every test
  // measuring a window the server does not have.
  //
  // Two seconds rather than the few hundred milliseconds that would also
  // demonstrate it, because `dies_at` is set at the **mint** and never moves:
  // the live check below has to complete inside the whole window, and what it
  // costs is a daemon round trip, a 25ms poll interval and a fresh TLS
  // handshake against a certificate this stack minted moments ago. Under a
  // full gate that adds up, and when it slips the story fails as
  // `expected 404 to be 200` — which reads as an expiry regression rather than
  // as a stopwatch that was too short.
  await story('preview-expiry', async (stack) => {
    const pdf = minimalPdf('alpha');
    seed(stack, 'gamma', { 'a.pdf': pdf });
    const modelId = await stack.startResident('gamma');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'a.pdf');
    const src = await navigatedTo(phone, 1);

    // Live first, expired after — in that order and in one story, because a
    // 404 on its own is what a token that was never minted answers with too.
    await servesThePdf(stack, src, pdf);
    // Longer than the window, and measured from after the live check rather
    // than from the mint — a successful redemption moves the idle window, and
    // only the cap is what this waits out.
    await testWindow(2500, 'longer than the 2000 ms lifetime this stack configures');
    expect((await getThroughTunnel(stack, src)).status).toBe(404);
  }, { previewExpiryMs: 2000 });
}, 90000);

runIf('a PDF sends this view to the engine\u2019s own viewer, never a frame', async () => {
  await story('preview-pdf', async (stack) => {
    // Two real one-page PDFs, with different bytes so that which one a URL
    // serves can be told.
    const pdf = minimalPdf('paper');
    const notes = minimalPdf('notes');
    seed(stack, 'delta', { 'paper.pdf': pdf, 'notes.pdf': notes });
    const modelId = await stack.startResident('delta');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    // **A PDF is never framed.** On the operator's phone a framed PDF is its
    // first page and nothing more — no scroll, no zoom — so this view goes to
    // the engine's own viewer, which does both. Their phone confirmed the
    // scroll and the zoom; that the *way back* works is unconfirmed and is not
    // what any assertion here claims.
    await tapEntry(phone, 'paper.pdf');
    const url = await navigatedTo(phone, 1);

    // Fetched rather than merely compared: a URL that is a correct-looking
    // string and a 404 is a tap that fails after the screen has gone.
    const opened = await getThroughTunnel(stack, url);
    expect(opened.status).toBe(200);
    expect(opened.headers['content-type']).toBe('application/pdf');
    expect(opened.body).toBe(pdf);
    // The route's own policy, not the app's, and with no `sandbox`: on a
    // top-level document that directive disables the viewer that draws it.
    const csp = String(opened.headers['content-security-policy']);
    expect(csp).toContain("default-src 'none'");
    expect(csp).not.toContain("frame-ancestors 'none'");
    expect(csp.split(';').map((d) => d.trim().split(/\s+/)[0])).not.toContain('sandbox');
    expect(opened.headers['cache-control']).toBe('no-store');
    expect(opened.headers['x-content-type-options']).toBe('nosniff');
    // Shown, not downloaded: `attachment` here would hand the operator a file
    // save dialog instead of the document they tapped.
    expect(opened.headers['content-disposition']).toBe('inline');
    // A reload is a second GET of the same URL, and a viewer pages a document
    // by range, so a token spent by its first request draws nothing.
    await servesThePdf(stack, url, pdf);

    // **The screen is closed before the view leaves, and that ordering is what
    // makes the way back useful.** A document restored from the engine's page
    // cache comes back as it was left; left as the preview screen, the swipe
    // back would land on a screen for a document just finished with rather
    // than on the folder it was opened from.
    expect(phone.$('iframe'), 'a PDF must not be framed').toBe(null);
    expect(phone.$('[data-preview-shell]'), 'the preview screen closes before the view goes').toBe(null);
    expect(phone.$('[data-files-shell]'), 'the folder is the document left behind').not.toBe(null);
    expect(phone.$('[data-preview-note]'), 'and nothing said about limits').toBe(null);

    // And a second document from the same folder is a second hand-off, to a
    // token of its own that serves that file and not the first.
    await tapEntry(phone, 'notes.pdf');
    const second = await navigatedTo(phone, 2);
    expect(second).not.toBe(url);
    await servesThePdf(stack, second, notes);
  });
}, 90000);

runIf('an engine that will not navigate leaves one control and no explanation', async () => {
  await story('preview-pdf-no-navigation', async (stack) => {
    seed(stack, 'eta', { 'paper.pdf': minimalPdf('paper') });
    const modelId = await stack.startResident('eta');
    const phone = new Phone(stack);
    await phone.open();
    phone.refuseNavigation = true;
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'paper.pdf');
    await phone.until('the fallback control', () => phone.$('[data-preview-open]'), 15000);
    const out = phone.$('[data-preview-open]') as HTMLAnchorElement;
    expect(out.getAttribute('href')).toMatch(/^\/preview\/[0-9a-f]{64}$/);
    // **No second context, by hand either.** The control has to do what the
    // automatic path does — send this view — or the operator ends up where
    // they were before, in a viewer with no way back.
    expect(out.getAttribute('target'), 'the fallback must not open a second context').toBe(null);

    // **And the refusal is not retried.** This runs on every event the link
    // delivers; without a one-shot guard each heartbeat would tear this screen
    // down, try again and rebuild it, and a control rebuilt under a finger can
    // be missed mid-tap. The node has to be the same one after more events
    // have arrived.
    const before = out;
    await testWindow(1500, 'several heartbeats arrive in this, and none may rebuild the screen');
    expect(phone.$('[data-preview-open]'), 'the screen is not rebuilt on every event').toBe(before);
    // One control and nothing else: no frame, and no sentence about limits.
    // The operator was explicit that a screen reporting its own incompleteness
    // is not a screen worth drawing.
    expect(phone.$('iframe')).toBe(null);
    expect(phone.$('[data-preview-note]')).toBe(null);
    expect(phone.$('[data-scripts-switch]')).toBe(null);
    expect(phone.navigations, 'a refused navigation is not a navigation').toEqual([]);
  });
}, 90000);



runIf('a stack that was never told where the preview socket is still serves one', async () => {
  await story('preview-derived-socket', async (stack) => {
    // The configuration of a server that has only ever been deployed from a
    // phone: neither daemon was given `preview_socket`, because a deploy
    // bundle allows `bin/*`, `pwa/` and `meta.json` and can carry no config
    // file at all. Both derive it from the control-plane socket they already
    // have to agree on, and this asserts that they derived the *same* one —
    // by making a document come back, which is the only thing that can.
    //
    // A unit test can say the two paths are equal. It cannot say the socket
    // was bound, that a descriptor crossed it, or that the bytes came out of
    // the route at the other end. Nothing else in this suite runs without the
    // key, so without this story the feature is proven only in the one
    // configuration a phone-updated server never has.
    const pdf = minimalPdf('derived');
    seed(stack, 'epsilon', { 'derived.pdf': pdf });
    const modelId = await stack.startResident('epsilon');
    const phone = new Phone(stack);
    await phone.open();
    await openTheFiles(phone, modelId);

    await tapEntry(phone, 'derived.pdf');
    // The failure this guards against is silence: a refused preview has no
    // shape on the wire, so a control plane dialling a path nothing bound
    // reaches the phone as nothing at all. The wait is what turns that into a
    // named failure instead of an empty screen.
    const url = await navigatedTo(phone, 1);
    await servesThePdf(stack, url, pdf);
  }, { derivePreviewSocket: true });
}, 90000);


/** A one-page PDF with something on the page. `label` goes into a comment
 *  line, so two fixtures differ in their bytes and a story can tell which one
 *  a URL served.
 *
 *  Written out here rather than checked in, and the same fixture the device
 *  stories build — copied, as every helper across these files is, because
 *  importing out of a test file runs its stories a second time. A binary in
 *  the tree is a file nobody can read a diff of.
 *
 *  It carries a real cross-reference table, with offsets computed from the
 *  bytes rather than zeroed, and draws a black square using no font. Nothing
 *  in *this* file needs either — the server decides the kind from the first
 *  four bytes and never opens the document — but the device layer photographs
 *  the frame this ends up in, and there a malformed fixture or a page with
 *  nothing painted on it is indistinguishable from an engine that would not
 *  draw it. One fixture, good enough for the stricter of the two questions.
 */
function minimalPdf(label: string): string {
  const content = '0 0 0 rg\n20 20 160 160 re\nf\n';
  const bodies = [
    '<< /Type /Catalog /Pages 2 0 R >>',
    '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R >>',
    `<< /Length ${content.length} >>\nstream\n${content}endstream`,
  ];
  let out = `%PDF-1.4\n% ${label}\n`;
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
