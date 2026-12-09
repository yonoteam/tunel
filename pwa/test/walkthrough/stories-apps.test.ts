// @vitest-environment jsdom
//
// Exercise manifest discovery, app launch through `ChildAppLauncher`, and
// TLS relay through real daemons. Unit tests of these components separately
// cannot establish that the app opens through the explorer.
//
// jsdom does not load iframe content. Check both the frame origin and relay
// response bytes. The device suite checks painting and storage.
//
// Every stack claims its app ports. Frame assertions use `FRAMED`, which
// reserves from the compiled range as required by `isFramableAppOrigin`.
// See `reserveAppPortRange` for the collision risk.
//
// Keep helpers in a plain module or local to this file. Importing a test file
// would register its stories again.
import { test, expect } from 'vitest';
import { cpSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import https from 'node:https';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { editorIn } from '../../src/views/editor-screen.js';
import { Phone } from './phone.js';
import { openTheFiles } from './flows.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The port count allows two apps plus ports allocated but not yet released by a stop. */
const APP_PORTS = 4;

/** Reserve from the compiled range for frame assertions. The phone validates
 * that range without a test override. See `reserveAppPortRange` for collision risks. */
const FRAMED = { appPorts: APP_PORTS, framableAppPorts: true } as const;

/** The unframed settings use noncompiled ports when no frame is required. Launch, probes and relay
 * still run normally, while the phone rejects framing the origin. */
const UNFRAMED = { appPorts: APP_PORTS } as const;

const FIXTURES = path.join(__dirname, 'fixtures', 'apps');


/** Seed before launching. Copy all fixtures because slow and unframable
 * variants run the sibling `../serve-app/server.mjs`. The resident launcher
 * adds its mandate beside the existing files. */
function seedApps(stack: Stack, resident: string): string {
  const dir = path.join(stack.dir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  cpSync(FIXTURES, dir, { recursive: true });
  return dir;
}

function appsIn(stack: Stack, folder: string): number {
  return stack.appProcesses().filter((p) => p.cwd === folder).length;
}


/** Request the app through the tunnel TLS relay. The stack provisions its own
 * CA and serves the matching certificate on every app port, so the request
 * disables trust verification rather than substituting a mismatched certificate. */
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


/** Set the location stand-in to the stack HTTPS origin. The app requires the
 * same host and a distinct compiled app port. jsdom starts at
 * `http://localhost:3000`, which would cause every frame origin to be refused. */
function seatOnStack(stack: Stack): void {
  const u = new URL(stack.httpsUrl);
  Object.assign(window.location, {
    href: `${u.origin}/`, origin: u.origin, protocol: u.protocol,
    host: u.host, hostname: u.hostname, port: u.port, pathname: '/',
  });
}

/** Return to the session root because explorer locations persist per session
 * on each phone's storage map. */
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

/** Tapping the manifest opens its folder as an app, matching the page-row route.
 * There is no separate app-open control. */
async function openFolderAsApp(phone: Phone, folder: string): Promise<void> {
  await tapEntry(phone, folder);
  await tapEntry(phone, 'tunel-app.toml');
  await phone.until('the app screen is up', () => phone.$('[data-app-shell]'), 10000);
}

function framedAt(phone: Phone): string | null {
  const frame = phone.$('iframe[data-app-frame]') as HTMLIFrameElement | null;
  return frame ? frame.getAttribute('src') : null;
}

function statusLine(phone: Phone): { state: string; text: string } | null {
  const line = phone.$('[data-app-status]');
  return line ? { state: line.getAttribute('data-app-state') ?? '', text: line.textContent ?? '' } : null;
}

// Mutation: draw parser detail on the status line without its disclosure.
runIf('app-settings-error: open a broken app, read its explanation, then go back to its files', async () => {
  await story('app-settings-error', async (stack) => {
    const work = seedApps(stack, 'alpha');
    writeFileSync(path.join(work, 'static-app', 'tunel-app.toml'), 'name = [');
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await openTheFiles(phone, modelId);
    await openFolderAsApp(phone, 'static-app');
    await phone.until('the broken settings are refused', () => phone.$('[data-app-state="refused"]'));
    const disclosure = phone.$('[data-app-status] .s-main > details') as HTMLDetailsElement;
    expect(disclosure).not.toBeNull();
    expect(disclosure.open).toBe(false);
    expect(disclosure.querySelector('summary')?.textContent).toBe('The app’s settings file has a mistake.');
    disclosure.open = true;
    disclosure.dispatchEvent(new Event('toggle'));
    expect(disclosure.querySelector('[data-unfold-text]')?.textContent)
      .toContain('The app’s tunel-app.toml could not be read. Fix it, then open the app again.\n\n');
    expect(disclosure.querySelector('[data-unfold-text]')?.textContent).toContain('invalid array\nexpected `]`');
    expect(phone.$('[data-app-back]')?.textContent).toBe('Files');
    phone.tap('[data-app-back]');
    await phone.until('the same folder is back', () => phone.$('[data-entry="tunel-app.toml"]'));
  }, UNFRAMED);
}, 120000);

/** The helper uses a shorter bound than `appOpenTimeoutMs`, which allows worst-case
 * stops and probes not incurred by these fixtures. */
async function waitForFrame(phone: Phone): Promise<string> {
  // End on refusal too so the error includes its sentence immediately
  // instead of reporting a frame timeout.
  await phone.until('the app is framed', () => {
    const line = statusLine(phone);
    return framedAt(phone) ?? (line !== null && line.state !== 'pending');
  }, 45000);
  const src = framedAt(phone);
  if (src === null) throw new Error(`the app was not framed; it says: ${statusLine(phone)?.text}`);
  return src.replace(/\/$/, '');
}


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
    // Require isolation from the page origin that stores device keys.
    const u = new URL(origin);
    expect(u.hostname).toBe(new URL(stack.httpsUrl).hostname);
    expect(Number(u.port)).toBeGreaterThanOrEqual(stack.appPorts!.lo);
    expect(Number(u.port)).toBeLessThanOrEqual(stack.appPorts!.hi);
    expect(origin).not.toBe(stack.httpsUrl);
    // Distinguish the server-provided manifest title from the folder name.
    expect(phone.$('[data-app-title]')?.textContent).toBe('Static fixture');
    const frame = phone.$('iframe[data-app-frame]')!;
    expect(frame.getAttribute('sandbox')).toBe(
      'allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads');

    // Check real relay bytes independently of the jsdom frame attribute.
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
    await phone.until('the explorer is back', () => phone.$('[data-files-shell]') && !phone.$('[data-app-shell]'), 10000);
    // The stop handler writes this file after SIGTERM. SIGKILL cannot produce
    // it, so its presence establishes that the app had time to save.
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

    // End on any nonpending outcome so unexpected refusal fails with its
    // actual sentence instead of a timeout.
    await phone.until('the open has an outcome', () => {
      const line = statusLine(phone);
      return framedAt(phone) !== null || (line !== null && line.state !== 'pending');
    }, 45000);
    expect(statusLine(phone)?.state).toBe('refused');
    expect(statusLine(phone)!.text).toContain('This app can’t be shown here.');
    expect(framedAt(phone)).toBe(null);
    // A failed frame-policy probe must stop the process started for the probe.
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
    await tapEntry(phone, 'page.html');
    await phone.until('the app screen is up', () => phone.$('[data-app-shell]'), 10000);
    expect(phone.$('[data-preview-shell]')).toBe(null);

    const origin = await waitForFrame(phone);
    expect(phone.$('[data-app-title]')?.textContent).toBe('page');
    const r = await getApp(origin);
    expect(r.status).toBe(200);
    expect(r.body).toContain('SINGLE-PAGE-HEADING');
    expect(appsIn(stack, path.join(work, 'pages'))).toBe(1);
  }, FRAMED);
}, 120000);

runIf('app-source-and-back: the App switch off shows the tapped page in the editor over the app; on keeps the frame; Back stops it', async () => {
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

    const appSwitch = (): HTMLInputElement => phone.$('[data-app-switch]') as HTMLInputElement;
    expect(appSwitch().checked).toBe(true);
    expect(phone.$('[data-app-source]')).toBe(null);
    phone.tap('[data-app-switch]');
    await phone.until('the source is on screen', () =>
      editorIn(phone.root, modelId, 'pages/page.html')?.text().includes('<h1>SINGLE-PAGE-HEADING</h1>'), 15000);
    expect(phone.$('[data-app-source-pane] [data-editor-host]')).not.toBe(null);
    expect((phone.$('[data-app-shell]') as HTMLElement).hidden).toBe(true);
    expect(phone.$('iframe[data-app-frame]')).toBe(frame);
    expect(appsIn(stack, folder)).toBe(1);
    expect(phone.$('[data-files-shell]')).toBe(null);
    expect(appSwitch().checked).toBe(false);
    expect(phone.$('[data-app-source-pane] [data-app-switch]')).toBe(appSwitch());
    expect(phone.$('[data-app-source-back]')).toBe(null);

    // Switching back must reuse the frame, preserving page state.
    phone.tap('[data-app-switch]');
    await phone.until('the app is back', () => phone.$('[data-app-source-pane]') === null, 10000);
    expect((phone.$('[data-app-shell]') as HTMLElement).hidden).toBe(false);
    expect(appSwitch().checked).toBe(true);
    expect(phone.$('iframe[data-app-frame]')).toBe(frame);
    expect(framedAt(phone)!.replace(/\/$/, '')).toBe(origin);
    expect(appsIn(stack, folder)).toBe(1);

    phone.tap('[data-app-switch]');
    await phone.until('the source is on screen again', () => editorIn(phone.root, modelId, 'pages/page.html'), 15000);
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
    // Use two devices because leaving one phone's app screen already stops
    // its app. Only concurrent screens exercise the one-app rule.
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

    // Keep folder-to-port identity while only the newly opened app runs.
    expect(secondOrigin).not.toBe(firstOrigin);
    expect(appsIn(stack, path.join(work, 'static-app'))).toBe(0);
    expect(appsIn(stack, path.join(work, 'serve-app'))).toBe(1);
    expect(stack.appProcesses()).toHaveLength(1);
    expect((await getApp(secondOrigin)).body).toContain('SERVE-FIXTURE-HEADING');
    // The second open waits for the first stop, so the old origin must
    // no longer serve a response.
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

    // Wait for the fixture's startup marker, not merely a PID. A signal
    // before Node installs its handler would kill by default and establish
    // nothing about graceful cancellation. The app must still be pending.
    await phone.until('the slow app has started', () =>
      appsIn(stack, folder) === 1 && existsSync(path.join(folder, 'saved', 'started.txt')), 15000);
    expect(statusLine(phone)?.state).toBe('pending');
    phone.tap('[data-app-back]');

    // Require exit before the manifest's `--delay-ms` or readiness deadline,
    // so cancellation can be attributed to Back.
    await phone.until('the starting app was stopped', () => appsIn(stack, folder) === 0, 8000);
    // The saved file establishes graceful stop during startup.
    expect(existsSync(path.join(folder, 'saved', 'stopped.txt'))).toBe(true);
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

    // The app's independent process group outlives the old control plane.
    // The replacement reads its launch record and stops it before any new open.
    const linksBefore = stack.cpLinks();
    await stack.restartControlPlane();
    expect(stack.cpLinks()).toBe(linksBefore + 1);
    await phone.until('the app left by the old control plane is stopped', () => appsIn(stack, folder) === 0, 20000);

    // The tunnel link stays active, so visibility change must reopen the app.
    document.dispatchEvent(new Event('visibilitychange'));
    await phone.until('the reopened app is running', () => appsIn(stack, folder) === 1, 45000);
    // A new process requires a new frame generation to reload its content.
    await phone.until('the frame was reloaded', () =>
      phone.$('iframe[data-app-frame]')?.getAttribute('data-app-generation') !== generation, 15000);
    expect(stack.appProcesses().find((p) => p.cwd === folder)!.pgid).not.toBe(before!.pgid);
    // The persisted `apps.json` mapping retains the folder's port across restart.
    expect(await waitForFrame(phone)).toBe(origin);
    expect((await getApp(origin)).body).toContain('STATIC-FIXTURE-HEADING');
  }, FRAMED);
}, 150000);

runIf('path-link-opens-explorer: a path in a reply opens that file in the editor, and a page opens as the app', async () => {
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
    // The fixture echoes code spans as resident replies for path-link discovery.
    await stack.emitRecord(modelId,
      `the page is \`static-app/index.html\`, open [the report](${path.join(work, 'markdown-report.txt')}), the server is \`serve-app/server.mjs\` and nothing is at \`nowhere/missing.txt\``);
    await phone.until('the reply links the path', () => phone.$('[data-path-link="static-app/index.html"]'), 15000);
    await phone.until('the reply links the Markdown destination', () => phone.$('[data-path-link="markdown-report.txt"]'), 15000);
    await phone.until('the later-deleted file resolved while it existed', () => phone.$('[data-path-link="nowhere/missing.txt"]'));
    expect(phone.all('[data-path-link]').map((b) => b.getAttribute('data-path-link')))
      .not.toContain('the');

    // Open page links through the app route with the App switch on before
    // offering source through the switch.
    phone.tap('[data-path-link="static-app/index.html"]');
    await phone.until('the page opens as an app', () => phone.$('[data-app-shell]'), 15000);
    expect(phone.$('[data-files-shell]')).toBe(null);
    expect((phone.$('[data-app-switch]') as HTMLInputElement).checked).toBe(true);
    await phone.until('the app is framed', () => phone.$('iframe[data-app-frame]'), 15000);
    await phone.until('the app runs', () => appsIn(stack, path.join(work, 'static-app')) === 1, 15000);
    phone.tap('[data-app-back]');
    await phone.until('the conversation is back', () =>
      phone.$('[data-path-link="serve-app/server.mjs"]') && !phone.$('[data-app-shell]'), 10000);
    expect(phone.$('[data-files-shell]')).toBe(null);
    await phone.until('the app process is gone', () => appsIn(stack, path.join(work, 'static-app')) === 0, 15000);

    await phone.until('the Markdown label is visible', () =>
      phone.$('[data-path-link="markdown-report.txt"] .path-link-label'), 10000);
    phone.tap('[data-path-link="markdown-report.txt"] .path-link-label');
    await phone.until('the Markdown destination opens in the editor', () =>
      editorIn(phone.root, modelId, 'markdown-report.txt')?.text() === 'MARKDOWN-REPORT-FIXTURE\n', 15000);
    expect((phone.$('[data-file-path]') as HTMLInputElement).value).toBe('markdown-report.txt');
    expect(phone.$('[data-files-shell]')).toBe(null);
    expect(phone.$('[data-file-back]')?.textContent).toBe('Chat');
    phone.tap('[data-file-back]');
    await phone.until('the conversation returns after the Markdown link', () => phone.$('[data-path-link="nowhere/missing.txt"]'), 10000);

    phone.tap('[data-path-link="serve-app/server.mjs"]');
    await phone.until('the editor shows the file', () =>
      editorIn(phone.root, modelId, 'serve-app/server.mjs')?.text().includes('saves on'), 15000);
    expect((phone.$('[data-file-path]') as HTMLInputElement).value).toBe('serve-app/server.mjs');
    expect(phone.$('[data-app-shell]')).toBe(null);
    phone.tap('[data-file-back]');
    await phone.until('the conversation is back', () => phone.$('[data-path-link="nowhere/missing.txt"]'), 10000);
    // Recheck a previously valid path at tap time. After deletion, retain
    // the error while displaying the nearest existing folder.
    renameSync(path.join(work, 'nowhere', 'missing.txt'), path.join(stack.dir, 'retired-app-link.txt'));
    phone.tap('[data-path-link="nowhere/missing.txt"]');
    await phone.until('the refusal is on the nearest folder', () => phone.$('[data-files-error]')
      && (phone.$('[data-files-path]') as HTMLInputElement)?.value === 'nowhere', 15000);
    expect(phone.$('[data-entry]')).toBe(null);
  }, FRAMED);
}, 120000);
