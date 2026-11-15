// @vitest-environment jsdom
//
// A resident's web app, opened from the phone as an app — driven end to end
// against a real `tunneld`, a real `tunel-cp` and a real resident, with the app
// itself a real process the control plane starts.
//
// Every half of this feature landed with tests of its own: a manifest read
// from a hand-made folder, a launcher handed a hand-made launch, a supervisor
// driven with a fake launcher and a moved clock, a relay dialled by a test
// client, and a screen rendered from a hand-made state. These stories are
// where the halves meet: a folder on a real disk, its `tunel-app.toml` (or a
// lone page) tapped in the explorer, a process started under `--no-systemd` (which selects
// `ChildAppLauncher`), and what the app answers read back as bytes through
// `tunneld`'s own TLS relay on the app's own origin.
//
// **jsdom does not load a frame's content**, so "opened and served" is two
// assertions, as in `stories-preview.test.ts`: the screen is asked what its
// frame points at, and the relay is then asked what that origin answers with.
// What the page looks like inside the frame, and whether what it stores
// survives, is the device layer's question (`pwa/test/device/stories-apps.test.ts`).
//
// **Every stack here claims its own app ports** (`appPorts`), and the daemons
// read them from `TUNEL_TEST_APP_PORTS`. Where a story asserts on the frame
// the claim comes from the top of the compiled range (`FRAMED`), because the
// phone frames nothing else; see `reserveAppPortRange` for that trade.
//
// Helpers are copied from `stories-preview.test.ts` rather than imported:
// importing from a test file loads it and runs its stories a second time.
import { test, expect } from 'vitest';
import { cpSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** Enough for the one story that runs two apps, with room for a port the map
 *  hands out and a stop has not yet released. */
const APP_PORTS = 4;

/** A stack whose app ports the phone will frame: taken from the top of the
 *  compiled range, because the phone checks that range and has no test seam
 *  (the trade is written on `reserveAppPortRange`). For every story that
 *  asserts on the frame. */
const FRAMED = { appPorts: APP_PORTS, framableAppPorts: true } as const;

/** A stack whose app ports are clear of the compiled range. Its apps start,
 *  are checked and relay exactly as in production; the phone only refuses to
 *  frame them, so it serves the stories whose app never reaches a frame. */
const UNFRAMED = { appPorts: APP_PORTS } as const;

const FIXTURES = path.join(__dirname, 'fixtures', 'apps');

/* ---------------------------------------------------------------------------
 * The stack and the disk
 * ------------------------------------------------------------------------- */

/** Copies app fixtures into a resident's own working directory, before the
 *  resident exists — `startResident` creates the same directory and adds
 *  `agents/mandate.md` beside whatever is already there. All of them, always:
 *  the slow and unframable variants run `../serve-app/server.mjs`, so they
 *  only work beside it. */
function seedApps(stack: Stack, resident: string): string {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  cpSync(FIXTURES, dir, { recursive: true });
  return dir;
}

/** The app processes running in `folder`, read off the processes themselves. */
function appsIn(stack: Stack, folder: string): number {
  return stack.appProcesses().filter((p) => p.cwd === folder).length;
}

/* ---------------------------------------------------------------------------
 * Asking the relay directly
 * ------------------------------------------------------------------------- */

/** One GET of `/` on an app's own origin, through `tunneld`'s relay.
 *
 *  `rejectUnauthorized: false` for the reason `stories-preview.test.ts` gives:
 *  each stack provisions its own certificate authority, so the certificate
 *  matches the origin and is untrusted rather than wrong. The relay serves
 *  that same certificate on every app port. */
function getApp(origin: string): Promise<{ status: number; body: string }> {
  const u = new URL(origin);
  return new Promise((resolve, reject) => {
    const req = https.request(
      { hostname: u.hostname, port: u.port, path: '/', rejectUnauthorized: false },
      (res) => {
        let body = '';
        res.on('data', (c) => { body += c; });
        res.on('end', () => resolve({ status: res.statusCode!, body }));
      },
    );
    req.on('error', reject);
    req.end();
  });
}

/* ---------------------------------------------------------------------------
 * Driving the screen
 * ------------------------------------------------------------------------- */

/** Seats the phone's document on the stack's own HTTPS origin.
 *
 *  The phone decides whether to frame an app by comparing the app's origin
 *  with the page's own (`isFramableAppOrigin`): same host, a port in the app
 *  range, never the page's own origin. jsdom's document sits on
 *  `http://localhost:3000`, so left alone every app here would read "not one
 *  tunel opens" — a true sentence about a page no phone ever loads. `Phone`
 *  replaces `window.location` with a plain object for its navigation
 *  stand-in, so this restates that object's fields as a page loaded from the
 *  stack would have them. */
function seatOnStack(stack: Stack): void {
  const u = new URL(stack.httpsUrl);
  Object.assign(window.location, {
    href: `${u.origin}/`, origin: u.origin, protocol: u.protocol,
    host: u.host, hostname: u.hostname, port: u.port, pathname: '/',
  });
}

async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}

/** Climbs to the session's root. The explorer reopens where this session's
 *  explorer was last, and that place is stored per session on the device's
 *  storage — which every phone in one document shares. */
async function toTheRoot(phone: Phone): Promise<void> {
  await phone.until('the listing is drawn', () => phone.$('[data-entry]'), 15000);
  while (phone.$('[data-files-up]')) {
    const before = (phone.$('[data-files-path]') as HTMLInputElement).value;
    phone.tap('[data-files-up]');
    await phone.until('the folder above is drawn', () =>
      (phone.$('[data-files-path]') as HTMLInputElement).value !== before && phone.$('[data-entry]'), 15000);
  }
}

async function tapEntry(phone: Phone, name: string): Promise<void> {
  await phone.until(`${name} is listed`, () => phone.$(`[data-entry="${name}"]`), 15000);
  phone.tap(`[data-entry="${name}"] .rowhit`);
}

/** Opens a folder in the explorer and taps its manifest's row: a tap on
 *  `tunel-app.toml` opens the folder as an app, as a tap on a page opens the
 *  page. There is no other control for it. */
async function openFolderAsApp(phone: Phone, folder: string): Promise<void> {
  await tapEntry(phone, folder);
  await tapEntry(phone, 'tunel-app.toml');
  await phone.until('the app screen is up', () => phone.$('[data-app-shell]'), 10000);
}

/** Where the app frame points, or null while there is none. */
function framedAt(phone: Phone): string | null {
  const frame = phone.$('iframe[data-app-frame]') as HTMLIFrameElement | null;
  return frame ? frame.getAttribute('src') : null;
}

/** The app screen's one status line, if it shows one. */
function statusLine(phone: Phone): { state: string; text: string } | null {
  const line = phone.$('[data-app-status]');
  return line ? { state: line.getAttribute('data-app-state') ?? '', text: line.textContent ?? '' } : null;
}

/** Waits for the frame and answers the origin it was given. The deadline is
 *  shorter than the phone's own (`appOpenTimeoutMs`, sized for the worst case
 *  of stops and probes, none of which a story's app incurs): a ready app
 *  answers well inside it, and one that does not is what the story is about. */
async function waitForFrame(phone: Phone): Promise<string> {
  // Ends on any line but the pending one, so a refusal or an origin the
  // phone will not frame fails here, quoting itself, rather than at the
  // deadline.
  await phone.until('the app is framed', () => {
    const line = statusLine(phone);
    return framedAt(phone) ?? (line !== null && line.state !== 'pending');
  }, 45000);
  const src = framedAt(phone);
  if (src === null) throw new Error(`the app was not framed; it says: ${statusLine(phone)?.text}`);
  return src.replace(/\/$/, '');
}

/* ---------------------------------------------------------------------------
 * The stories
 * ------------------------------------------------------------------------- */

runIf('app-static-opens: a static folder opens as an app on its own origin, served through the relay', async () => {
  await story('app-static-opens', async (stack) => {
    seedApps(stack, 'alpha');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await openFolderAsApp(phone, 'static-app');

    const origin = await waitForFrame(phone);
    // Its own origin: the stack's host, a port in the range this stack
    // claimed, and never the page's own origin, where the device keys live.
    const u = new URL(origin);
    expect(u.hostname).toBe(new URL(stack.httpsUrl).hostname);
    expect(Number(u.port)).toBeGreaterThanOrEqual(stack.appPorts!.lo);
    expect(Number(u.port)).toBeLessThanOrEqual(stack.appPorts!.hi);
    expect(origin).not.toBe(stack.httpsUrl);
    // The manifest's name, from the answer, not the folder's.
    expect(phone.$('[data-app-title]')?.textContent).toBe('Static fixture');
    const frame = phone.$('iframe[data-app-frame]')!;
    expect(frame.getAttribute('sandbox')).toBe(
      'allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads');

    // The bytes on the disk, through `tunneld`'s TLS relay to the static
    // server the control plane started on the loopback partner.
    const r = await getApp(origin);
    expect(r.status).toBe(200);
    expect(r.body).toContain('STATIC-FIXTURE-HEADING');
    expect(appsIn(stack, path.join(stack.dir, 'work', 'alpha', 'static-app'))).toBe(1);
  }, FRAMED);
}, 120000);

runIf('app-serve-saves-on-back: Back stops a serve app the way a service is stopped, so it saves first', async () => {
  await story('app-serve-saves-on-back', async (stack) => {
    const work = seedApps(stack, 'alpha');
    const folder = path.join(work, 'serve-app');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await openFolderAsApp(phone, 'serve-app');

    const origin = await waitForFrame(phone);
    expect((await getApp(origin)).body).toContain('SERVE-FIXTURE-HEADING');
    expect(appsIn(stack, folder)).toBe(1);
    expect(existsSync(path.join(folder, 'saved', 'stopped.txt'))).toBe(false);

    phone.tap('[data-app-back]');
    // Back lands where the app was opened from.
    await phone.until('the explorer is back', () => phone.$('[data-files-shell]') && !phone.$('[data-app-shell]'), 10000);
    // SIGTERM, and the grace to act on it: the file is what the app wrote on
    // being told to stop. A SIGKILL leaves no file.
    await phone.until('the app saved on its way out', () => existsSync(path.join(folder, 'saved', 'stopped.txt')), 15000);
    await phone.until('the app process is gone', () => appsIn(stack, folder) === 0, 15000);
    expect(readFileSync(path.join(folder, 'saved', 'stopped.txt'), 'utf8')).toMatch(/^stopped at /);
  }, FRAMED);
}, 120000);

runIf('app-refuses-framing: an app that forbids frames is refused in words, and stopped', async () => {
  await story('app-refuses-framing', async (stack) => {
    const work = seedApps(stack, 'alpha');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await openFolderAsApp(phone, 'no-frame-app');

    // Ends on any line but the pending one, so a different outcome fails
    // here quoting itself rather than at the phone's deadline.
    await phone.until('the open has an outcome', () => {
      const line = statusLine(phone);
      return framedAt(phone) !== null || (line !== null && line.state !== 'pending');
    }, 45000);
    expect(statusLine(phone)?.state).toBe('refused');
    expect(statusLine(phone)!.text).toContain('This app refuses to be shown inside tunel.');
    expect(framedAt(phone)).toBe(null);
    // Started to be checked, and stopped on the answer: nothing is left
    // running for a frame that will never be drawn.
    await phone.until('no app process remains', () => appsIn(stack, path.join(work, 'no-frame-app')) === 0, 15000);
  }, UNFRAMED);
}, 120000);

runIf('app-html-file-opens: a tap on a page with no manifest opens it as an app', async () => {
  await story('app-html-file-opens', async (stack) => {
    const work = seedApps(stack, 'alpha');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'pages');
    // The row itself: the operator's "simply tapping the file opens the app
    // view". No preview screen, no reader, on the way.
    await tapEntry(phone, 'page.html');
    await phone.until('the app screen is up', () => phone.$('[data-app-shell]'), 10000);
    expect(phone.$('[data-preview-shell]')).toBe(null);

    const origin = await waitForFrame(phone);
    // Named after the page, and its root is the page.
    expect(phone.$('[data-app-title]')?.textContent).toBe('page');
    const r = await getApp(origin);
    expect(r.status).toBe(200);
    expect(r.body).toContain('SINGLE-PAGE-HEADING');
    expect(appsIn(stack, path.join(work, 'pages'))).toBe(1);
  }, FRAMED);
}, 120000);

runIf('app-source-and-back: the App switch off reads the tapped page over the app; on keeps the frame; Back stops it', async () => {
  await story('app-source-and-back', async (stack) => {
    const work = seedApps(stack, 'alpha');
    const folder = path.join(work, 'pages');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await tapEntry(phone, 'pages');
    await tapEntry(phone, 'page.html');
    await phone.until('the app screen is up', () => phone.$('[data-app-shell]'), 10000);
    const origin = await waitForFrame(phone);
    const frame = phone.$('iframe[data-app-frame]');

    // The App switch, on at opening. Off: the page's text, read through the
    // real reader, over the app.
    const appSwitch = (): HTMLInputElement => phone.$('[data-app-switch]') as HTMLInputElement;
    expect(appSwitch().checked).toBe(true);
    expect(phone.$('[data-app-source]')).toBe(null);
    phone.tap('[data-app-switch]');
    await phone.until('the source is on screen', () =>
      phone.$('[data-app-source-pane] [data-reader="pages/page.html"]')
      && phone.$('[data-app-source-pane]')!.textContent!.includes('<h1>SINGLE-PAGE-HEADING</h1>'), 15000);
    // The app is hidden, not stopped and not torn down.
    expect((phone.$('[data-app-shell]') as HTMLElement).hidden).toBe(true);
    expect(phone.$('iframe[data-app-frame]')).toBe(frame);
    expect(appsIn(stack, folder)).toBe(1);
    // Nothing of the read reached the listing underneath.
    expect(phone.$('[data-files-shell]')).toBe(null);
    // Off, the one switch, above the reader; no second Back.
    expect(appSwitch().checked).toBe(false);
    expect(phone.$('[data-app-source-pane] [data-app-switch]')).toBe(appSwitch());
    expect(phone.$('[data-app-source-back]')).toBe(null);

    // On again: the same frame node, on the same origin.
    phone.tap('[data-app-switch]');
    await phone.until('the app is back', () => phone.$('[data-app-source-pane]') === null, 10000);
    expect((phone.$('[data-app-shell]') as HTMLElement).hidden).toBe(false);
    expect(appSwitch().checked).toBe(true);
    expect(phone.$('iframe[data-app-frame]')).toBe(frame);
    expect(framedAt(phone)!.replace(/\/$/, '')).toBe(origin);
    expect(appsIn(stack, folder)).toBe(1);

    // Off again, and Back from there: Back leaves the app whichever way the
    // switch is — the folder listing, and the app stopped.
    phone.tap('[data-app-switch]');
    await phone.until('the source is on screen again', () => phone.$('[data-app-source-pane] [data-reader]'), 15000);
    phone.tap('[data-app-back]');
    await phone.until('the listing is back', () =>
      phone.$('[data-files-shell]') && phone.$('[data-entry="page.html"]') && !phone.$('[data-app-shell]'), 10000);
    expect(phone.$('[data-app-source-pane]')).toBe(null);
    await phone.until('the app process is gone', () => appsIn(stack, folder) === 0, 15000);
  }, FRAMED);
}, 120000);

runIf('app-one-at-a-time: opening a second app stops the first', async () => {
  await story('app-one-at-a-time', async (stack) => {
    const work = seedApps(stack, 'alpha');
    const modelId = await stack.startResident('alpha');
    // Two devices, because one phone cannot have two app screens: leaving one
    // already stops its app. A second device opening another app is the case
    // only the one-at-a-time rule answers.
    const first = new Phone(stack);
    await first.open();
    seatOnStack(stack);
    await openTheFiles(first, modelId);
    await openFolderAsApp(first, 'static-app');
    const firstOrigin = await waitForFrame(first);
    expect(appsIn(stack, path.join(work, 'static-app'))).toBe(1);

    const second = new Phone(stack);
    await second.open();
    seatOnStack(stack);
    await openTheFiles(second, modelId);
    await toTheRoot(second);
    await openFolderAsApp(second, 'serve-app');
    const secondOrigin = await waitForFrame(second);

    // Each folder keeps a port of its own, and only the newer app runs.
    expect(secondOrigin).not.toBe(firstOrigin);
    expect(appsIn(stack, path.join(work, 'static-app'))).toBe(0);
    expect(appsIn(stack, path.join(work, 'serve-app'))).toBe(1);
    expect(stack.appProcesses()).toHaveLength(1);
    expect((await getApp(secondOrigin)).body).toContain('SERVE-FIXTURE-HEADING');
    // The first app was stopped as a service is, not killed: the second's
    // open waited for it, so its folder's port is free and answers nothing.
    await expect(getApp(firstOrigin)).rejects.toThrow();
  }, FRAMED);
}, 150000);

runIf('app-back-while-starting: Back before the app is ready cancels the open and leaves nothing running', async () => {
  await story('app-back-while-starting', async (stack) => {
    const work = seedApps(stack, 'alpha');
    const folder = path.join(work, 'slow-serve-app');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await openFolderAsApp(phone, 'slow-serve-app');

    // Started, and still starting: the app has run far enough to be told to
    // save, and the screen says it is starting. Waiting for its own marker
    // rather than for the process makes this the cancellation of a running
    // start — a process signalled before node has run its file dies of the
    // default action and saves nothing, which is no claim about the stop.
    await phone.until('the slow app has started', () =>
      appsIn(stack, folder) === 1 && existsSync(path.join(folder, 'saved', 'started.txt')), 15000);
    expect(statusLine(phone)?.state).toBe('pending');
    phone.tap('[data-app-back]');

    // Gone well before the fixture would listen (`--delay-ms` in its manifest)
    // and before the ready deadline would stop it anyway — so only the Back
    // can have stopped it.
    await phone.until('the starting app was stopped', () => appsIn(stack, folder) === 0, 8000);
    // Stopped as a service is, so it saved.
    expect(existsSync(path.join(folder, 'saved', 'stopped.txt'))).toBe(true);
    // And no frame was ever drawn: the explorer is what is on screen.
    expect(phone.$('[data-app-shell]')).toBe(null);
    expect(framedAt(phone)).toBe(null);
  }, UNFRAMED);
}, 120000);

runIf('app-survives-cp-restart: a restart leaves no app behind, and a return reopens it', async () => {
  await story('app-survives-cp-restart', async (stack) => {
    const work = seedApps(stack, 'alpha');
    const folder = path.join(work, 'static-app');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await openFolderAsApp(phone, 'static-app');
    const origin = await waitForFrame(phone);
    const before = stack.appProcesses().find((p) => p.cwd === folder);
    expect(before).toBeDefined();
    const generation = phone.$('iframe[data-app-frame]')!.getAttribute('data-app-generation');

    // What a deploy does. The app is in a process group of its own, so the
    // old control plane's death does not take it; the new one finds it in
    // the launcher's record and stops it before it opens anything.
    const linksBefore = stack.cpLinks();
    await stack.restartControlPlane();
    expect(stack.cpLinks()).toBe(linksBefore + 1);
    await phone.until('the app left by the old control plane is stopped', () => appsIn(stack, folder) === 0, 20000);

    // The operator comes back to the page. The link to `tunneld` never
    // dropped, so this is the return that reopens the app on screen.
    document.dispatchEvent(new Event('visibilitychange'));
    await phone.until('the reopened app is running', () => appsIn(stack, folder) === 1, 45000);
    // A fresh process, so the frame reloads: its generation moved.
    await phone.until('the frame was reloaded', () =>
      phone.$('iframe[data-app-frame]')?.getAttribute('data-app-generation') !== generation, 15000);
    expect(stack.appProcesses().find((p) => p.cwd === folder)!.pgid).not.toBe(before!.pgid);
    // The same folder keeps its port across the restart (`apps.json`).
    expect(await waitForFrame(phone)).toBe(origin);
    expect((await getApp(origin)).body).toContain('STATIC-FIXTURE-HEADING');
  }, FRAMED);
}, 150000);

runIf('path-link-opens-explorer: a path in a reply opens the explorer on that file, and a page opens as the app', async () => {
  await story('path-link-opens-explorer', async (stack) => {
    const work = seedApps(stack, 'alpha');
    writeFileSync(path.join(work, 'markdown-report.txt'), 'MARKDOWN-REPORT-FIXTURE\n');
    mkdirSync(path.join(work, 'nowhere'), { recursive: true });
    writeFileSync(path.join(work, 'nowhere', 'missing.txt'), 'EXISTS-UNTIL-TAPPED\n');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);

    await phone.untilTakesMessages(modelId);
    // The fake harness answers every message with `echo: <message>`, so its
    // reply carries the code span back as the resident's own words.
    await stack.emitRecord(modelId,
      `the page is \`static-app/index.html\`, open [the report](${path.join(work, 'markdown-report.txt')}), the server is \`serve-app/server.mjs\` and nothing is at \`nowhere/missing.txt\``);
    await phone.until('the reply links the path', () => phone.$('[data-path-link="static-app/index.html"]'), 15000);
    await phone.until('the reply links the Markdown destination', () => phone.$('[data-path-link="markdown-report.txt"]'), 15000);
    await phone.until('the later-deleted file resolved while it existed', () => phone.$('[data-path-link="nowhere/missing.txt"]'));
    // A plain word in the same reply is not a link.
    expect(phone.all('[data-path-link]').map((b) => b.getAttribute('data-path-link')))
      .not.toContain('the');

    // A page is an app: the link opens it as one, by the row tap's route, with
    // the App switch on. The operator: "the better experience is to open the
    // app first with the toggle on."
    phone.tap('[data-path-link="static-app/index.html"]');
    await phone.until('the page opens as an app', () => phone.$('[data-app-shell]'), 15000);
    expect(phone.$('[data-files-shell]')).toBe(null);
    expect((phone.$('[data-app-switch]') as HTMLInputElement).checked).toBe(true);
    await phone.until('the app is framed', () => phone.$('iframe[data-app-frame]'), 15000);
    await phone.until('the app runs', () => appsIn(stack, path.join(work, 'static-app')) === 1, 15000);
    // Back is where it was opened from — the conversation — and stops it.
    phone.tap('[data-app-back]');
    await phone.until('the conversation is back', () =>
      phone.$('[data-path-link="serve-app/server.mjs"]') && !phone.$('[data-app-shell]'), 10000);
    expect(phone.$('[data-files-shell]')).toBe(null);
    await phone.until('the app process is gone', () => appsIn(stack, path.join(work, 'static-app')) === 0, 15000);

    // The absolute Markdown destination also opens the resident-local file.
    await phone.until('the Markdown label is visible', () =>
      phone.$('[data-path-link="markdown-report.txt"] .path-link-label'), 10000);
    phone.tap('[data-path-link="markdown-report.txt"] .path-link-label');
    await phone.until('the Markdown destination opens the explorer', () => phone.$('[data-files-shell]'), 15000);
    await phone.until('the explorer reads the Markdown destination', () =>
      (phone.$('[data-files-path]') as HTMLInputElement)?.value === 'markdown-report.txt', 15000);
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('markdown-report.txt');
    await phone.until('the explorer shows the Markdown report content', () =>
      phone.screen().includes('MARKDOWN-REPORT-FIXTURE'), 15000);
    expect(phone.screen()).toContain('MARKDOWN-REPORT-FIXTURE');
    while (!phone.$('[data-files-back="chat"]')) {
      phone.tap('[data-files-back]');
      await phone.until('the explorer stepped back after the Markdown link', () =>
        phone.$('[data-files-back="chat"]') || phone.$('[data-entry]'), 10000);
    }
    phone.tap('[data-files-back="chat"]');
    await phone.until('the conversation returns after the Markdown link', () => phone.$('[data-path-link="nowhere/missing.txt"]'), 10000);

    // Any other file: the explorer on it, as before.
    phone.tap('[data-path-link="serve-app/server.mjs"]');
    await phone.until('the explorer shows the file', () =>
      phone.$('[data-files-shell]') && phone.screen().includes('saves on'), 15000);
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('serve-app/server.mjs');
    expect(phone.$('[data-app-shell]')).toBe(null);

    // Back from the file is its folder; back from there is the conversation.
    while (!phone.$('[data-files-back="chat"]')) {
      phone.tap('[data-files-back]');
      await phone.until('the explorer stepped back', () => phone.$('[data-files-back="chat"]') || phone.$('[data-entry]'), 10000);
    }
    phone.tap('[data-files-back="chat"]');
    await phone.until('the conversation is back', () => phone.$('[data-path-link="nowhere/missing.txt"]'), 10000);
    // The link was valid when checked. The tap rechecks the filesystem and
    // keeps its error while showing the nearest existing folder.
    renameSync(path.join(work, 'nowhere', 'missing.txt'), path.join(stack.dir, 'retired-app-link.txt'));
    phone.tap('[data-path-link="nowhere/missing.txt"]');
    await phone.until('the refusal is on the nearest folder', () => phone.$('[data-files-error]')
      && (phone.$('[data-files-path]') as HTMLInputElement)?.value === 'nowhere', 15000);
    expect(phone.$('[data-entry]')).toBe(null);
  }, FRAMED);
}, 120000);
