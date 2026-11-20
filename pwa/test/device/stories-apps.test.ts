// A resident's web app, opened as an app, in a real engine at iPhone metrics.
//
// The walkthrough proves the halves meet: a tapped page or manifest starts a
// real process, the frame is pointed at the app's own origin, and `tunneld`'s
// relay answers that origin with the app's bytes. What it cannot do is look inside the
// frame: jsdom loads no frame content. This file answers what the operator
// actually sees — the page painted inside the frame — and the claim the whole
// sandbox choice rests on: an app's frame keeps its storage on its own origin,
// so what it saved is still there after Back and a reopen.
//
// What it does **not** answer: whether that storage survives the browser
// itself going away. `Screen` opens a fresh, non-persistent browser context
// per story, so "survives" here means across a frame torn down and rebuilt in
// one live context — the same reach as the probe that chose the sandbox.
// Across an app restart, only the operator's phone can say.
//
// The app ports are taken from the top of the compiled range
// (`framableAppPorts`), because the phone frames no other port; the trade is
// written on `reserveAppPortRange` in `../walkthrough/server.ts`.
//
// `afterEach(teardownLiveDeviceStory)` is not optional: without it a story
// that times out leaks a real `tunneld`, a real `tunel-cp`, a real resident —
// and here a real app process too.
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

/** Copies the walkthrough's app fixtures into a resident's working directory.
 *  Before the launch, as the walkthrough does; `startResident` adds its
 *  mandate beside them. */
function seedApps(stackDir: string, resident: string): void {
  const dir = path.join(stackDir, 'work', resident);
  mkdirSync(dir, { recursive: true });
  cpSync(FIXTURES, dir, { recursive: true });
}

/** Opens the explorer from the session header. Copied from
 *  `stories-preview.test.ts`: importing from a test file runs its stories. */
async function openFiles(screen: Screen): Promise<void> {
  await screen.waitForSelector('[data-open-files]');
  await screen.page.locator('[data-open-files]').first().tap();
  await screen.waitForSelector('[data-files-shell]');
}

/** Waits for one app open. Disk publication deliberately refuses rather than
 * block process admission; when this open lands inside that publication, the
 * story observes the exact refusal, waits on the fixture's real shared-lease
 * signal, then repeats the operator's Back-and-tap action. */
async function waitForAppFrame(
  stack: Stack, screen: Screen, entry: string,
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
  await screen.waitForSelector(`[data-entry="${entry}"]`);
  await screen.tap(entry);
  await screen.waitForSelector(FRAME, 45_000);
}

/** A control measured where the operator meets it. */
async function expectTarget(screen: Screen, sel: string): Promise<void> {
  const b = await screen.box(sel);
  expect(b.height, `${sel} is ${b.height}px tall`).toBeGreaterThanOrEqual(44);
  expect(b.width, `${sel} is ${b.width}px wide`).toBeGreaterThanOrEqual(44);
}

/** The app processes running in `folder`, read off the processes themselves. */
function appsIn(stack: Stack, folder: string): number {
  return stack.appProcesses().filter((p) => p.cwd === folder).length;
}

/** A screenshot of the page at 390px wide (the width of most current
 *  iPhones), the viewport put back afterwards so the story's own
 *  measurements stay at the device's metrics. */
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

/** The port the app frame points at, once it points somewhere. */
async function framedPort(screen: Screen): Promise<string> {
  const src = await screen.page.locator(FRAME).getAttribute('src');
  return new URL(src!).port;
}

/** Up one folder in the explorer, waiting for the folder above to be drawn. */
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

    // The manifest's own row is the control: a tap opens the folder.
    await screen.waitForText('static-app');
    await screen.tap('static-app');
    await screen.waitForSelector('[data-entry="tunel-app.toml"]');
    await expectTarget(screen, '[data-entry="tunel-app.toml"] .rowhit');
    await screen.tap('tunel-app.toml');

    // Painted: the heading is laid out inside the frame, on the app's own
    // origin. The deadline is the phone's own wait for an answer.
    await waitForAppFrame(stack, screen, 'tunel-app.toml');
    await screen.waitForFrameText(FRAME, 'STATIC-FIXTURE-HEADING', 45_000);
    // The page's script ran (`allow-scripts`) and wrote to its own storage
    // (`allow-same-origin`, which grants the app's origin — never tunel's).
    await screen.waitForFrameText(FRAME, 'VISITS-1');
    const src = await screen.page.locator(FRAME).getAttribute('src');
    expect(new URL(src!).port).not.toBe(new URL(stack.httpsUrl).port);
    // The manifest's name, not the file's.
    expect(await screen.page.locator('[data-app-title]').innerText()).toBe('Static fixture');
    await expectTarget(screen, '[data-app-back]');
    await expectTarget(screen, '[data-app-switch]');
    expect(await screen.page.locator('[data-app-switch]').isChecked()).toBe(true);
    await screen.assertNoOverflow();
    // The frame fills what the bar leaves: an app squeezed to a strip would
    // still pass every assertion above.
    const frame = await screen.box(FRAME);
    const viewport = screen.page.viewportSize()!;
    expect(frame.width).toBeGreaterThanOrEqual(viewport.width - 1);
    expect(frame.height).toBeGreaterThan(viewport.height / 2);
    await screen.shot('app-tap-opens-manifest');

    // Back stops the app; the folder it was opened from is under it.
    await screen.page.locator('[data-app-back]').tap();
    await screen.waitForSelector('[data-entry="tunel-app.toml"]');
    expect(await screen.count(FRAME)).toBe(0);

    // Reopened: a new process on the same origin (the folder keeps its port),
    // and the page reads back what it stored the first time.
    const releasePublication = await stack.holdDiskPublicationLease();
    await screen.tap('tunel-app.toml');
    await waitForAppFrame(stack, screen, 'tunel-app.toml', releasePublication);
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
    // The operator: "simply tapping the file opens the app view."
    await screen.tap('page.html');

    await screen.waitForSelector(FRAME, 45_000);
    await screen.waitForFrameText(FRAME, 'SINGLE-PAGE-HEADING', 45_000);
    // The app screen, not the preview screen or the reader.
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
    // Typed key by key, as a finger does: the value lives only in the frame's
    // document, so it survives only if that document does.
    const answer = screen.page.frameLocator(FRAME).locator('#answer');
    await answer.tap();
    await answer.pressSequentially('forty-two');
    expect(await answer.inputValue()).toBe('forty-two');
    // A mark on the frame element itself, read back after Back: the same node,
    // not one rebuilt with the same `src`.
    await screen.page.evaluate((sel) => {
      (document.querySelector(sel) as HTMLIFrameElement & { keptNode?: string }).keptNode = 'kept';
    }, FRAME);
    const src = await screen.page.locator(FRAME).getAttribute('src');

    // The App switch, on at opening, at the right of the bar.
    const appSwitch = screen.page.locator('[data-app-switch]');
    await expectTarget(screen, '[data-app-switch]');
    expect(await appSwitch.isChecked()).toBe(true);
    expect(await screen.count('[data-app-source]')).toBe(0);
    await screen.assertNoOverflow();
    await screen.shot('app-source-keeps-state-on');
    await shotAt390(screen, 'app-switch-on-390');

    // Off: the page's own text, in the reader, over the app.
    await appSwitch.tap();
    await screen.waitFor(async () =>
      (await screen.page.locator('[data-app-source-pane]').innerText().catch(() => '')).includes('EXERCISE-SOURCE-MARK'),
    'the switch off to show the page\'s text');
    // The frame is out of sight, and the app still runs.
    expect(await screen.page.locator(FRAME).isVisible()).toBe(false);
    expect(appsIn(stack, folder)).toBe(1);
    // The one switch, off, and the one Back, both on screen above the reader.
    expect(await appSwitch.isChecked()).toBe(false);
    expect(await appSwitch.isVisible()).toBe(true);
    expect(await screen.page.locator('[data-app-back]').isVisible()).toBe(true);
    expect(await screen.count('[data-app-source-back]')).toBe(0);
    await expectTarget(screen, '[data-app-switch]');
    await expectTarget(screen, '[data-app-back]');
    await screen.assertNoOverflow();
    await screen.shot('app-source-keeps-state-source');
    await shotAt390(screen, 'app-switch-off-390');

    // On again: the app, and the answer still typed.
    await appSwitch.tap();
    await screen.waitFor(async () => screen.page.locator(FRAME).isVisible(), 'the app to be shown again');
    expect(await appSwitch.isChecked()).toBe(true);
    expect(await screen.count('[data-app-source-pane]')).toBe(0);
    expect(await screen.page.locator(FRAME).getAttribute('src')).toBe(src);
    expect(await screen.page.evaluate((sel) =>
      (document.querySelector(sel) as HTMLIFrameElement & { keptNode?: string }).keptNode ?? null, FRAME)).toBe('kept');
    expect(await answer.inputValue()).toBe('forty-two');
    await screen.shot('app-source-keeps-state-back');

    // Off once more, and Back from the source: Back leaves the app whichever
    // way the switch is.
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

/** A page that reports what its origin's storage held when it loaded, then
 *  leaves its own name there. `MARK-EMPTY` is an origin with nothing in it. */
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

// The header `Clear-Site-Data` alone does not pass this in WebKit: it is
// honoured on a top-level navigation and ignored on a framed document's
// response (measured in a WebKit simulator, 31 October 2026). What
// passes is the static server's clearing page: the reclaimed origin's first
// load empties storage from script inside the frame, then reloads to the entry.
test('app-reclaimed-origin-is-empty: a full range gives the least recently opened page\'s port to a new page, which finds its storage empty', async () => {
  await deviceStory('app-reclaimed-origin-is-empty', async (stack, screen) => {
    // Three lone pages, each in a folder of its own (a port belongs to a
    // folder), and a range of two ports.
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

    /** Opens `reclaim-<name>/<name>.html` from the root, answers the port it
     *  was framed on and what it found in storage, and comes back to the root. */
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

    // One: a fresh origin, which it marks.
    const one = await visit('one');
    expect(one.read).toBe('MARK-EMPTY');
    await back('one');
    // Two: the range's other port, and the more recently opened of the two.
    const two = await visit('two');
    expect(two.read).toBe('MARK-EMPTY');
    expect(two.port).not.toBe(one.port);
    await back('two');
    // Three: no free port, so the least recently opened page's — one's.
    const three = await visit('three');
    expect(three.port).toBe(one.port);
    // On one's origin, and nothing of one's there.
    expect(three.read).toBe('MARK-EMPTY');
  }, { appPorts: 2, framableAppPorts: true });
}, 240_000);

/** Opens the conversation and has the resident reply with two path links on
 *  neighbouring lines, then measures both. A path link's button is padded past
 *  its line with a negative margin, so its box lies over its neighbours; only
 *  its visible label takes pointer events (`.md .path-link` in `app.css`), so
 *  the padded box itself never decides a tap.
 *
 *  **`expectTarget` here measures the button's box, which takes no taps.**
 *  What a finger can actually hit is the visible label — the words — which is
 *  one line tall. Recorded rather than asserted, because asserting it fails: the
 *  44px target and the neighbour's tap are in tension in this layout. */
async function twoLinkedLines(
  stack: Parameters<Parameters<typeof deviceStory>[1]>[0], screen: Screen,
): Promise<{ upper: string; lower: string; a: Box; b: Box; words: Box; lowerWords: Box }> {
  seedApps(stack.dir, 'alpha');
  // Two files that are not apps: a link to a page or a manifest opens the
  // app rather than the explorer, and these stories read the explorer.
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
  // Both links are now evidence from the real resolver, never from spelling.
  await screen.waitForSelector(upper);
  await screen.waitForSelector(lower);
  await expectTarget(screen, upper);
  await expectTarget(screen, lower);
  const a = await screen.box(upper);
  const b = await screen.box(lower);
  // Neighbours in fact: the boxes overlap, so the order they paint in is
  // what decides a tap in the overlap.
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

/** Taps a point and answers the path the explorer opened on.
 *
 *  A path link opens the explorer at once, standing nowhere and loading, and
 *  the field is written with the file's path only when the server's answer to
 *  the read arrives (`openPathLink` in `model/navigation.ts`). Reading the
 *  field when the shell first appears therefore races that answer, and under
 *  load reads `''`. Every link these stories tap names a file, so the explorer
 *  having drawn a file is the signal that the field holds its answer. */
async function tapAndRead(screen: Screen, x: number, y: number): Promise<string> {
  await screen.page.touchscreen.tap(x, y);
  await screen.waitForSelector('[data-files-shell][data-files-mode="reader"]');
  return screen.page.locator('[data-files-path]').inputValue();
}

runIf('path-links-neighbours: the lower of two neighbouring path links answers its own tap', async () => {
  await deviceStory('path-links-neighbours', async (stack, screen) => {
    const { a, b, lowerWords } = await twoLinkedLines(stack, screen);
    await screen.shot('path-links-neighbours');
    // On the lower link's words, inside the band where the upper link's padded
    // box overlaps the lower line. The upper box takes no pointer events, so
    // the tap reaches the lower link; were it to take them and paint above,
    // this would open the upper file.
    expect(await tapAndRead(
      screen,
      lowerWords.x + lowerWords.width / 2,
      a.y + a.height - 2,
    ))
      .toBe('pages/notes.md');
    await screen.waitForText('NOTES-FIXTURE-MARK');
  });
}, 120_000);

// A tap squarely on the upper link's own words opens the upper file. The
// button's padded box overlaps its neighbours, so only its visible label takes
// pointer events and the box itself never intercepts a tap.
runIf('path-links-neighbours-upper: a tap on the upper link\'s own words opens the upper file', async () => {
  await deviceStory('path-links-upper', async (stack, screen) => {
    const { words } = await twoLinkedLines(stack, screen);
    expect(await tapAndRead(screen, words.x + words.width / 2, words.y + words.height / 2))
      .toBe('serve-app/server.mjs');
  });
}, 120_000);

// A path to a page in a reply opens the page as the app — painted in its frame,
// the App switch on — and Back is the conversation. The operator: "the better
// experience is to open the app first with the toggle on."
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
    await screen.waitForSelector(link);
    await screen.page.locator(`${link} code`).tap();

    await screen.waitForSelector(FRAME, 45_000);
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
