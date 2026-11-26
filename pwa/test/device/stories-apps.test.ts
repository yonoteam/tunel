// Check app rendering in WebKit at iPhone metrics against the walkthrough’s
// real launch and relay stack. jsdom does not load frame content, so this
// layer checks the page inside its frame and storage scoped to the app’s own
// origin across Back and reopen.
// The app frame’s sandbox must allow storage on that origin for this saved
// state to remain available after reopening.
//
// Storage is tested within one live browser context. Each story uses a fresh
// non-persistent context, so this does not test persistence after browser
// restart. That requires a persistent-context or phone check.
//
// Claim app ports from the top of the compiled range with `framableAppPorts`,
// because the app origin check rejects other ports. See `reserveAppPortRange`
// in `../walkthrough/server.ts` for the resulting contention risk.
//
// Keep `afterEach(teardownLiveDeviceStory)`: timeouts can otherwise leave
// daemons, residents and app processes running.
import { test, expect, afterEach } from 'vitest';
import { cpSync, mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import type { Stack } from '../walkthrough/server.js';
import { deviceCanRun } from './prerequisites.js';
import { APP_REFUSAL_SENTENCE } from '../../src/model/refusals.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const FRAME = 'iframe[data-app-frame]';
const FIXTURES = path.join(__dirname, '..', 'walkthrough', 'fixtures', 'apps');

/** Seed before launch so `startResident` adds its mandate beside the
 * walkthrough’s app fixtures. */
function seedApps(stackDir: string, resident: string): void {
  const dir = path.join(stackDir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  cpSync(FIXTURES, dir, { recursive: true });
}

/** Keep this helper outside the preview test file because importing that file
 * would rerun its stories. */
async function openFiles(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-open-files]');
  await screen.page.locator('[data-open-files]').first().tap();
  await screen.waitForSelector('[data-files-shell]');
}

/** Disk publication refuses process admission instead of blocking it. On that
 * refusal, check the exact reason, wait for the fixture’s shared-lease signal,
 * then go Back and `reopen` the app as an operator would. Every story whose
 * tap opens an app can land inside a publication. */
async function waitForAppFrame(
  stack: Stack, screen: Screen, reopen: () => Promise<void>,
  releasePublication?: () => Promise<void>,
): Promise<void> {
  const refused = '[data-app-status][data-app-state="refused"]';
  await screen.waitFor(async () => await screen.count(FRAME) > 0 || await screen.count(refused) > 0,
    'the app frame or an explicit refusal', 45_000);
  if (await screen.count(FRAME) > 0) {
    if (releasePublication !== undefined) {
      await releasePublication();
      throw new Error('the held disk-publication lease did not refuse app admission');
    }
    return;
  }
  expect(await screen.page.locator(refused).innerText())
    .toBe(APP_REFUSAL_SENTENCE['disk-safety-unavailable']);
  await releasePublication?.();
  await screen.waitFor(async () => stack.diskPublicationComplete(),
    'the disk observation publication lease to be released');
  await screen.page.locator('[data-app-back]').tap();
  await reopen();
  await screen.waitForSelector(FRAME, 45_000);
}

/** Reopen an app from its row in the explorer. */
function tapEntry(screen: Screen, entry: string): () => Promise<void> {
  return async () => {
    await screen.waitForSelector(`[data-entry="${entry}"]`);
    await screen.tap(entry);
  };
}

async function expectTarget(screen: Screen, sel: string): Promise<void> {
  const b = await screen.box(sel);
  expect(b.height, `${sel} is ${b.height}px tall`).toBeGreaterThanOrEqual(44);
  expect(b.width, `${sel} is ${b.width}px wide`).toBeGreaterThanOrEqual(44);
}

/** Read launched app processes by working directory rather than inferring
 * process lifetime from the frame. */
function appsIn(stack: Stack, folder: string): number {
  return stack.appProcesses().filter((p) => p.cwd === folder).length;
}

/** Restore the viewport after the 390px screenshot so subsequent measurements
 * still use the story’s selected device metrics. */
async function shotAt390(screen: Screen, name: string): Promise<string> {
  const was = screen.page.viewportSize()!;
  await screen.page.setViewportSize({ width: 390, height: 844 });
  try {
    await screen.assertNoOverflow();
    return await screen.shot(name, { fullPage: false });
  } finally {
    await screen.page.setViewportSize(was);
  }
}

async function framedPort(screen: Screen): Promise<string> {
  const src = await screen.page.locator(FRAME).getAttribute('src');
  return new URL(src!).port;
}

async function upOneFolder(screen: Screen, expectRow: string): Promise<void> {
  await screen.page.locator('[data-files-up]').tap();
  await screen.waitForSelector(`[data-entry="${expectRow}"]`);
}

runIf('app-tap-opens-manifest: tapping tunel-app.toml opens the folder as an app; it paints, and what it stores survives Back and a reopen', async () => {
  await deviceStory('app-tap-opens-manifest', async (stack, screen) => {
    seedApps(stack.dir, 'alpha');
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');
    await openFiles(screen);

    await screen.waitForText('static-app');
    await screen.tap('static-app');
    await screen.waitForSelector('[data-entry="tunel-app.toml"]');
    await expectTarget(screen, '[data-entry="tunel-app.toml"] .rowhit');
    await screen.tap('tunel-app.toml');

    // Wait for text inside the frame to establish rendering on the app’s origin,
    // within the app-open response deadline.
    await waitForAppFrame(stack, screen, tapEntry(screen, 'tunel-app.toml'));
    await screen.waitForFrameText(FRAME, 'STATIC-FIXTURE-HEADING', 45_000);
    // The visit count requires script execution and storage access on the app’s
    // own origin through `allow-scripts` and `allow-same-origin`, without granting
    // Tunel’s origin.
    await screen.waitForFrameText(FRAME, 'VISITS-1');
    const src = await screen.page.locator(FRAME).getAttribute('src');
    expect(new URL(src!).port).not.toBe(new URL(stack.httpsUrl).port);
    expect(await screen.page.locator('[data-app-title]').innerText()).toBe('Static fixture');
    await expectTarget(screen, '[data-app-back]');
    await expectTarget(screen, '[data-app-switch]');
    expect(await screen.page.locator('[data-app-switch]').isChecked()).toBe(true);
    await screen.assertNoOverflow();
    // Text and target assertions can pass with the frame compressed to a strip.
    // Check its available viewport area separately.
    const frame = await screen.box(FRAME);
    const viewport = screen.page.viewportSize()!;
    expect(frame.width).toBeGreaterThanOrEqual(viewport.width - 1);
    expect(frame.height).toBeGreaterThan(viewport.height / 2);
    await screen.shot('app-tap-opens-manifest');

    await screen.page.locator('[data-app-back]').tap();
    await screen.waitForSelector('[data-entry="tunel-app.toml"]');
    expect(await screen.count(FRAME)).toBe(0);

    // Reopening starts a new process on the folder’s retained port and origin. Its
    // visit count must reflect storage written before Back.
    const releasePublication = await stack.holdDiskPublicationLease();
    await screen.tap('tunel-app.toml');
    await waitForAppFrame(stack, screen, tapEntry(screen, 'tunel-app.toml'), releasePublication);
    expect(await screen.page.locator(FRAME).getAttribute('src')).toBe(src);
    await screen.waitForFrameText(FRAME, 'VISITS-2', 45_000);
    await screen.shot('app-tap-opens-manifest-reopened');
  }, { appPorts: 4, framableAppPorts: true });
}, 180_000);

runIf('app-tap-opens-html: tapping a page with no manifest opens it as an app, painted in its frame', async () => {
  await deviceStory('app-tap-opens-html', async (stack, screen) => {
    seedApps(stack.dir, 'alpha');
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');
    await openFiles(screen);

    await screen.waitForText('pages');
    await screen.tap('pages');
    await screen.waitForSelector('[data-entry="page.html"]');
    await expectTarget(screen, '[data-entry="page.html"] .rowhit');
    // Tapping an app-capable file must open the app view directly.
    await screen.tap('page.html');

    await screen.waitForSelector(FRAME, 45_000);
    await screen.waitForFrameText(FRAME, 'SINGLE-PAGE-HEADING', 45_000);
    expect(await screen.count('[data-preview-shell]')).toBe(0);
    expect(await screen.count('[data-reader]')).toBe(0);
    expect(await screen.page.locator('[data-app-title]').innerText()).toBe('page');
    expect(await framedPort(screen)).not.toBe(new URL(stack.httpsUrl).port);
    await expectTarget(screen, '[data-app-switch]');
    expect(await screen.page.locator('[data-app-switch]').isChecked()).toBe(true);
    await screen.assertNoOverflow();
    await screen.shot('app-tap-opens-html');
  }, { appPorts: 4, framableAppPorts: true });
}, 180_000);

runIf('app-source-keeps-state: an answer typed in the app is still there after the App switch goes off and on; Back stops the app', async () => {
  await deviceStory('app-source-keeps-state', async (stack, screen) => {
    seedApps(stack.dir, 'alpha');
    const folder = path.join(stack.dir, 'work', 'alpha', 'exercise');
    await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');
    await openFiles(screen);
    await screen.waitForText('exercise');
    await screen.tap('exercise');
    await screen.waitForSelector('[data-entry="exercise.html"]');
    await screen.tap('exercise.html');

    await screen.waitForSelector(FRAME, 45_000);
    await screen.waitForFrameText(FRAME, 'EXERCISE-HEADING', 45_000);
    // The typed value exists only in the frame document, so preserving it across
    // the source switch requires preserving that document.
    const answer = screen.page.frameLocator(FRAME).locator('#answer');
    await answer.tap();
    await answer.pressSequentially('forty-two');
    expect(await answer.inputValue()).toBe('forty-two');
    // Mark the iframe node to distinguish retaining it across switch changes from
    // rebuilding another node with the same `src`.
    await screen.page.evaluate((sel) => {
      (document.querySelector(sel) as HTMLIFrameElement & { keptNode?: string }).keptNode = 'kept';
    }, FRAME);
    const src = await screen.page.locator(FRAME).getAttribute('src');

    const appSwitch = screen.page.locator('[data-app-switch]');
    await expectTarget(screen, '[data-app-switch]');
    expect(await appSwitch.isChecked()).toBe(true);
    expect(await screen.count('[data-app-source]')).toBe(0);
    await screen.assertNoOverflow();
    await screen.shot('app-source-keeps-state-on');
    await shotAt390(screen, 'app-switch-on-390');

    await appSwitch.tap();
    await screen.waitFor(async () =>
      (await screen.page.locator('[data-app-source-pane]').innerText().catch(() => '')).includes('EXERCISE-SOURCE-MARK'),
    'the switch off to show the page\'s text');
    // Source view must hide the frame while leaving the app process running.
    expect(await screen.page.locator(FRAME).isVisible()).toBe(false);
    expect(appsIn(stack, folder)).toBe(1);
    expect(await appSwitch.isChecked()).toBe(false);
    expect(await appSwitch.isVisible()).toBe(true);
    expect(await screen.page.locator('[data-app-back]').isVisible()).toBe(true);
    expect(await screen.count('[data-app-source-back]')).toBe(0);
    await expectTarget(screen, '[data-app-switch]');
    await expectTarget(screen, '[data-app-back]');
    await screen.assertNoOverflow();
    await screen.shot('app-source-keeps-state-source');
    await shotAt390(screen, 'app-switch-off-390');

    await appSwitch.tap();
    await screen.waitFor(async () => screen.page.locator(FRAME).isVisible(), 'the app to be shown again');
    expect(await appSwitch.isChecked()).toBe(true);
    expect(await screen.count('[data-app-source-pane]')).toBe(0);
    expect(await screen.page.locator(FRAME).getAttribute('src')).toBe(src);
    expect(await screen.page.evaluate((sel) =>
      (document.querySelector(sel) as HTMLIFrameElement & { keptNode?: string }).keptNode ?? null, FRAME)).toBe('kept');
    expect(await answer.inputValue()).toBe('forty-two');
    await screen.shot('app-source-keeps-state-back');

    // Back must stop the app even when source view is selected.
    await appSwitch.tap();
    await screen.waitForSelector('[data-app-source-pane]');
    expect(await appSwitch.isChecked()).toBe(false);
    await screen.page.locator('[data-app-back]').tap();
    await screen.waitForSelector('[data-entry="exercise.html"]');
    expect(await screen.count(FRAME)).toBe(0);
    expect(await screen.count('[data-app-source-pane]')).toBe(0);
    await screen.waitFor(async () => appsIn(stack, folder) === 0, 'the app process to be gone');
  }, { appPorts: 4, framableAppPorts: true });
}, 180_000);

/** The generated page reports the previous `localStorage` mark and replaces it
 * with this page’s name. The `MARK-EMPTY` value means the mark was absent on load. */
function markPage(name: string): string {
  return `<!doctype html>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width">
<title>${name}</title>
<body style="font:16px system-ui;margin:16px">
<h1>PAGE-${name}</h1>
<p id="read"></p>
<script>
  var before = localStorage.getItem('mark');
  document.getElementById('read').textContent = before === null ? 'MARK-EMPTY' : 'MARK-' + before;
  localStorage.setItem('mark', '${name}');
</script>
</body>
`;
}

// Measured in a WebKit simulator on 31 October 2026: `Clear-Site-Data` was
// honored on top-level navigation but ignored on framed responses. The static
// server’s clearing page instead empties the reclaimed origin’s storage inside
// the frame, then reloads the entry page.
test('app-reclaimed-origin-is-empty: a full range gives the least recently opened page\'s port to a new page, which finds its storage empty', async () => {
  await deviceStory('app-reclaimed-origin-is-empty', async (stack, screen) => {
    // Use three folders and two ports to force reuse: port ownership is per
    // folder.
    const work = path.join(stack.dir, 'work', 'alpha');
    for (const name of ['one', 'two', 'three']) {
      mkdirSync(path.join(work, `reclaim-${name}`), { recursive: true });
      writeFileSync(path.join(work, `reclaim-${name}`, `${name}.html`), markPage(name));
    }
    await stack.startResident('alpha');
    expect(stack.appPorts!.hi - stack.appPorts!.lo).toBe(1);
    await screen.open();
    await screen.tap('alpha');
    await openFiles(screen);

    /** Return the page’s port and initial storage mark. The separate `back` helper
     * restores the explorer root. */
    const visit = async (name: string): Promise<{ port: string; read: string }> => {
      await screen.waitForSelector(`[data-entry="reclaim-${name}"]`);
      await screen.tap(`reclaim-${name}`);
      await screen.waitForSelector(`[data-entry="${name}.html"]`);
      await screen.tap(`${name}.html`);
      await screen.waitForSelector(FRAME, 45_000);
      const text = await screen.waitForFrameText(FRAME, 'MARK-', 45_000);
      const read = /MARK-\w+/.exec(text)![0];
      const port = await framedPort(screen);
      await screen.shot(`app-reclaimed-${name}`);
      return { port, read };
    };
    const back = async (name: string): Promise<void> => {
      await screen.page.locator('[data-app-back]').tap();
      await screen.waitForSelector(`[data-entry="${name}.html"]`);
      await upOneFolder(screen, `reclaim-${name}`);
    };

    const one = await visit('one');
    expect(one.read).toBe('MARK-EMPTY');
    await back('one');
    // Opening a second folder uses the other port and makes that folder more
    // recent than the first.
    const two = await visit('two');
    expect(two.read).toBe('MARK-EMPTY');
    expect(two.port).not.toBe(one.port);
    await back('two');
    // With no free port, reclaim the least recently opened folder’s port.
    const three = await visit('three');
    expect(three.port).toBe(one.port);
    // Port reuse must not expose the previous folder’s storage.
    expect(three.read).toBe('MARK-EMPTY');
  }, { appPorts: 2, framableAppPorts: true });
}, 240_000);

/** Generate neighboring path links through a resident reply. Their negative
 * margins expand button boxes over adjacent lines, but only the visible labels
 * take pointer events (`.md .path-link` in `app.css`).
 *
 * The helper `expectTarget` measures the padded button box, which does not
 * receive taps. The actual hit label is one line tall. Record its dimensions
 * without claiming a 44px hit target: expanding the hit area would intercept
 * neighboring links in this layout. */
async function twoLinkedLines(
  stack: Parameters<Parameters<typeof deviceStory>[1]>[0], screen: Screen,
): Promise<{ upper: string; lower: string; a: Box; b: Box; words: Box; lowerWords: Box }> {
  seedApps(stack.dir, 'alpha');
  // Use non-app files because HTML and manifest links open apps rather than the
  // explorer these stories test.
  writeFileSync(path.join(stack.dir, 'work', 'alpha', 'pages', 'notes.md'), '# NOTES-FIXTURE-MARK\n');
  const modelId = await stack.startResident('alpha');
  await screen.open();
  await screen.tap('alpha');
  await screen.waitForSelector('[data-chat]');
  await stack.waitForResidentSession(modelId);
  await stack.emitRecord(modelId,
    `[x](${path.join(stack.dir, 'work', 'alpha', 'serve-app', 'server.mjs')})\n\`pages/notes.md\``);
  const upper = '.tline.is-model [data-path-link="serve-app/server.mjs"]';
  const lower = '.tline.is-model [data-path-link="pages/notes.md"]';
  // Wait for the real path resolver’s results rather than treating a path-shaped
  // spelling as a resolved link.
  await screen.waitForSelector(upper);
  await screen.waitForSelector(lower);
  await expectTarget(screen, upper);
  await expectTarget(screen, lower);
  const a = await screen.box(upper);
  const b = await screen.box(lower);
  // Require overlapping boxes to exercise the hit-testing conflict. If both
  // boxes received pointer events, paint order would decide the overlapping tap.
  expect(b.y).toBeLessThan(a.y + a.height);
  return {
    upper,
    lower,
    a,
    b,
    words: await screen.box(`${upper} .path-link-label`),
    lowerWords: await screen.box(`${lower} code`),
  };
}

type Box = { x: number; y: number; width: number; height: number };

/** The path field is populated only when the read response arrives through
 * `openPathLink` in `model/navigation.ts`. The explorer shell appears earlier
 * with no path and a loading state. Wait for reader mode so a full-gate run
 * cannot read an intermediate empty field. */
async function tapAndRead(screen: Screen, x: number, y: number): Promise<string> {
  await screen.page.touchscreen.tap(x, y);
  // A file opened from a reply is in the editor.
  await screen.waitForSelector('[data-editor-screen]');
  return screen.page.locator('[data-file-path]').inputValue();
}

runIf('path-links-neighbours: the lower of two neighbouring path links answers its own tap', async () => {
  await deviceStory('path-links-neighbours', async (stack, screen) => {
    const { a, b, lowerWords } = await twoLinkedLines(stack, screen);
    await screen.shot('path-links-neighbours');
    // Tap the lower label inside the upper button’s padded box. The upper box must
    // allow the event through. If it received events and painted above the lower
    // label, this would open the wrong file.
    expect(await tapAndRead(
      screen,
      lowerWords.x + lowerWords.width / 2,
      a.y + a.height - 2,
    ))
      .toBe('pages/notes.md');
    await screen.waitForText('NOTES-FIXTURE-MARK');
  });
}, 120_000);

// Only a path link’s visible label receives pointer events. The upper link’s
// padded box must not intercept neighboring taps, while its own words remain
// tappable.
runIf('path-links-neighbours-upper: a tap on the upper link\'s own words opens the upper file', async () => {
  await deviceStory('path-links-upper', async (stack, screen) => {
    const { words } = await twoLinkedLines(stack, screen);
    expect(await tapAndRead(screen, words.x + words.width / 2, words.y + words.height / 2))
      .toBe('serve-app/server.mjs');
  });
}, 120_000);

// A reply’s page link must open the app with its switch on and return to the
// conversation on Back.
// App-capable links open the app before offering source through the switch.
runIf('path-link-opens-app: a path link to a page opens it as the app, with the switch on', async () => {
  await deviceStory('path-link-opens-app', async (stack, screen) => {
    seedApps(stack.dir, 'alpha');
    const folder = path.join(stack.dir, 'work', 'alpha', 'pages');
    const modelId = await stack.startResident('alpha');
    await screen.open();
    await screen.tap('alpha');
    await screen.waitForSelector('[data-chat]');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'open `pages/page.html`');
    const link = '.tline.is-model [data-path-link="pages/page.html"]';
    const tapLink = async (): Promise<void> => {
      await screen.waitForSelector(link);
      await screen.page.locator(`${link} code`).tap();
    };
    await tapLink();

    await waitForAppFrame(stack, screen, tapLink);
    await screen.waitForFrameText(FRAME, 'SINGLE-PAGE-HEADING', 45_000);
    expect(await screen.count('[data-files-shell]')).toBe(0);
    expect(await screen.page.locator('[data-app-switch]').isChecked()).toBe(true);
    await expectTarget(screen, '[data-app-switch]');
    await screen.assertNoOverflow();
    await screen.shot('path-link-opens-app');

    await screen.page.locator('[data-app-back]').tap();
    await screen.waitForSelector(link);
    expect(await screen.count(FRAME)).toBe(0);
    expect(await screen.count('[data-files-shell]')).toBe(0);
    await screen.waitFor(async () => appsIn(stack, folder) === 0, 'the app process to be gone');
  }, { appPorts: 4, framableAppPorts: true });
}, 180_000);
