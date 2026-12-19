// Measure sandbox-unavailable messages in WebKit at 414×896 Home Screen
// metrics. Launch, app open, pick-up and write-grant restart use the debug
// `Stack.refuseSandbox` switch rather than injected records. Rollback
// rendering uses a stored record because no story reaches rollback. The
// control-plane test checks production of that record.
// Check sentence containment and full-screen geometry. A rollback reason
// with no sentence sits closed behind the row's ▸ and reads there verbatim.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { appendFileSync, cpSync, existsSync, mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { channelFile } from '../walkthrough/server.js';
import { GRANT_PHASE_PREVIEW } from '../../src/model/trace-words.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

const DEVICE = 'iPhone XR';
const PHONE = { width: 414, height: 896 };
/** The server's sandbox sentence, which no line on screen shows verbatim. */
const SANDBOX = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';
// Keep independent expected lines so changing the app's words fails here too.
const LAUNCH_SANDBOX = 'reporter not started: the sandbox is missing or out of date. Run the installer again on the computer.';
const STARTING = 'Starting reporter…';
/** The app's own words for a pick-up the sandbox refused. */
const PICK_UP_SANDBOX = 'Couldn’t pick it up. The sandbox is missing or out of date. Run the installer again on the computer.';
const APP_FIXTURES = path.join(__dirname, '..', 'walkthrough', 'fixtures', 'apps');
const OTHER_REASON = 'the previous authority could not be restored';

type Box = { x: number; y: number; width: number; height: number };

// Check text containment separately from the element rectangle: text can
// paint outside an otherwise contained banner.
async function expectOnPhone(screen: Screen, selector: string, words: string = selector): Promise<Box> {
  expect(screen.page.viewportSize()).toEqual(PHONE);
  const box = await screen.box(selector);
  expect(box.x, `${selector} starts off the left of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.x + box.width, `${selector} runs off the right of the phone`).toBeLessThanOrEqual(PHONE.width + 0.5);
  expect(box.y, `${selector} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.y + box.height, `${selector} sits below the bottom of the phone`).toBeLessThanOrEqual(PHONE.height + 0.5);
  // Measure the words because the banner's dismiss control intentionally occupies its padding.
  await screen.assertTextInsideItsBox(words);
  await screen.assertNoOverflow();
  return box;
}

/** Every disk sample, the control plane republishes its disk decision while
 * it holds the disk-admission lock exclusively, until the proof file is
 * synced. A launch or pick-up admitted in that window is refused for the
 * disk before the sandbox is checked, and under IO load a tap lands in it.
 * An app open is admitted the same way. The launch, pick-up and app stories hold the shared admission lease from before
 * the tap until the answer is on screen (`Stack.holdDiskAdmissionLease`). */
async function fillLaunch(screen: Screen, folder: string): Promise<void> {
  const page = screen.page;
  await page.locator('[data-new-resident]').tap();
  await page.locator('[data-launch-here]').waitFor();
  await page.locator('[data-resident-name]').fill(folder);
  await page.locator('[data-new-dir]').fill(folder);
  await page.locator('[data-harness="claude-code"]').tap();
}

runIf('launch-refused-sandbox-out-of-date: the launch picker says the sandbox is missing', async () => {
  await deviceStory('sandbox-launch', async (stack, screen) => {
    await screen.open();
    stack.refuseSandbox(true);
    await fillLaunch(screen, 'reporter');
    const release = await stack.holdDiskAdmissionLease();
    try {
      await screen.page.locator('[data-create-launch]').tap();
      const notice = screen.page.locator('[data-browse-notice]');
      // Wait past the progress line to measure the refusal.
      await screen.waitFor(async () => (await notice.count()) > 0 && (await notice.innerText()) !== STARTING,
        'the launch to be answered', 30_000);
      expect(await notice.innerText()).toBe(LAUNCH_SANDBOX);
    } finally {
      await release();
    }
    expect(await screen.page.locator('body').innerText()).not.toContain(SANDBOX);
    // Measure the notice at its initial top position. Scrolling to a notice
    // replaced on every render could race its replacement.
    await expectOnPhone(screen, '[data-browse-notice]');
    console.log(`WebKit screenshot: ${await screen.shot('launch-refused-sandbox-out-of-date', { fullPage: false })}`);
  }, {}, { device: DEVICE });
}, 120_000);

runIf('pick-up-refused-sandbox-out-of-date: a pick-up says the sandbox is missing', async () => {
  await deviceStory('sandbox-pick-up', async (stack, screen) => {
    const modelId = await stack.startResident('delta');
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${modelId}"]`).tap();
    await screen.waitForSelector(`[data-session="${modelId}"] [data-stop]`);
    await screen.slide('[data-stop]');
    await screen.waitForSelector('[data-pick-up]', 30_000);

    stack.refuseSandbox(true);
    const line = '[data-resume-result="sandbox-unavailable"]';
    const release = await stack.holdDiskAdmissionLease();
    try {
      await page.locator('[data-pick-up]').tap();
      await screen.waitForSelector(line, 30_000);
    } finally {
      await release();
    }
    expect(await page.locator(`${line} .s-main`).innerText()).toBe(PICK_UP_SANDBOX);
    await expectOnPhone(screen, line, `${line} .s-main`);
    console.log(`WebKit screenshot: ${await screen.shot('pick-up-refused-sandbox-out-of-date', { fullPage: false })}`);
  }, {}, { device: DEVICE });
}, 120_000);

runIf('app-refused-sandbox-out-of-date: an app open says the sandbox is missing after the start failure', async () => {
  await deviceStory('sandbox-app', async (stack, screen) => {
    const work = path.join(stack.dir, 'work', 'alpha');
    mkdirSync(work, { recursive: true });
    cpSync(APP_FIXTURES, work, { recursive: true });
    const modelId = await stack.startResident('alpha');
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${modelId}"]`).tap();
    await screen.waitForSelector('[data-open-files]');
    await page.locator('[data-open-files]').first().tap();
    await screen.waitForSelector('[data-entry="static-app"]');
    await screen.tap('static-app');
    await screen.waitForSelector('[data-entry="tunel-app.toml"]');

    stack.refuseSandbox(true);
    const line = '[data-app-status][data-app-state="refused"]';
    const release = await stack.holdDiskAdmissionLease();
    try {
      await screen.tap('tunel-app.toml');
      await screen.waitForSelector(line, 45_000);
    } finally {
      await release();
    }
    expect(await page.locator(line).innerText()).toBe('The app’s command could not be started. The sandbox is missing or out of date. Run the installer again on the computer.');
    expect(await screen.count('iframe[data-app-frame]')).toBe(0);
    await expectOnPhone(screen, line, `${line} .s-main`);
    console.log(`WebKit screenshot: ${await screen.shot('app-refused-sandbox-out-of-date', { fullPage: false })}`);
  }, { appPorts: 4 }, { device: DEVICE });
}, 120_000);

runIf('approval-replacement-sandbox-out-of-date: a write grant whose restart is refused says so on its row', async () => {
  await deviceStory('sandbox-grant', async (stack, screen) => {
    await screen.open();
    const page = screen.page;
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-launch-here]').waitFor();
    await page.locator('[data-resident-name]').fill('alpha');
    await page.locator('[data-new-dir]').fill('alpha');
    await page.locator('[data-coordinator]').click();
    await page.locator('[data-harness="codex"]').tap();
    await page.locator('[data-create-launch]').tap();
    await page.locator('[data-chat]').waitFor({ timeout: 60_000 });
    const ownerId = await page.locator('[data-session]').first().getAttribute('data-session');
    if (!ownerId) throw new Error('the Codex conversation has no server-assigned id');
    mkdirSync(path.join(stack.dir, 'work', 'mr-grant-root'), { recursive: true });
    const registry = path.join(stack.dir, 'residents.json');
    const authorityRegistered = (): boolean => {
      if (!existsSync(registry)) return false;
      const rows = JSON.parse(readFileSync(registry, 'utf8')) as Record<string, any>;
      const authority = rows[ownerId]?.execution?.authority;
      return Boolean(authority?.launch_generation && authority.effective_generation === authority.launch_generation);
    };

    await stack.waitForResidentSession(ownerId);
    await stack.emitRecord(ownerId, 'fixture relay readiness');
    await screen.waitForText('echo: fixture relay readiness', 30_000);
    await screen.waitFor(async () => authorityRegistered(), 'the resident to register its launch authority', 15_000);
    await stack.emitRecord(ownerId, 'fixture:request-access');
    await screen.waitForSelector('[data-write-grant]', 30_000);
    const requestId = await page.locator('[data-write-grant]').first()
      .evaluate((card) => card.closest('[data-approval]')?.getAttribute('data-approval') ?? '');
    const operationId = await page.locator('[data-write-grant]').first().getAttribute('data-write-grant');
    if (!requestId?.startsWith('grant-') || !operationId || requestId === 'grant-' + operationId) {
      throw new Error('expected distinct offer and operation identities on the write-grant card');
    }

    // Refuse only the restart that applies the grant, after the initial launch succeeds.
    stack.refuseSandbox(true);
    const approve = page.locator(`[data-approval="${requestId}"] [data-approve]`);
    await approve.scrollIntoViewIfNeeded();
    await approve.tap();
    const reason = `[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"][data-grant-reason]`;
    await screen.waitForSelector(reason, 30_000);
    const phase = `[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"]`;
    const row = page.locator(phase).last();
    const key = await row.getAttribute('data-key');
    if (!key) throw new Error('the grant phase row has no trace record identity');
    // Retain the trace record key so geometry and style checks select the same
    // record even if rendering replaces its DOM node between calls.
    const measured = `${phase}[data-key=${JSON.stringify(key)}]`;
    await page.locator(measured).evaluate((r) => r.scrollIntoView({ block: 'center' }));
    await screen.waitForScrollSettle('[data-tail]:not([hidden])');
    await screen.nextFrame();
    expect(await page.locator(measured).count()).toBe(1);
    // The app's own words for the server's sandbox sentence on a write access row.
    const GRANT_SANDBOX = 'The sandbox is missing or out of date. Run the installer again on the computer.';
    // The sandbox sentence follows the phase's own words beside the title.
    expect(await page.locator(`${measured}[data-grant-reason] [data-record-preview]`).innerText())
      .toBe(`${GRANT_PHASE_PREVIEW['awaiting-registration']} ${GRANT_SANDBOX}`);
    await expectOnPhone(screen, measured, `${measured} [data-record-preview]`);
    console.log(`WebKit screenshot: ${await screen.shot('approval-replacement-sandbox-out-of-date', { fullPage: false })}`);
  }, { syntheticMcp: true }, { device: DEVICE });
}, 180_000);

runIf('approval-rollback-sandbox-out-of-date: the rollback row reads its reason on the phone', async () => {
  await deviceStory('sandbox-rollback', async (stack, screen) => {
    const ownerId = await stack.startResident('rollback');
    await stack.waitForResidentSession(ownerId);
    await stack.emitRecord(ownerId, 'before the rollback');
    await stack.withControlPlaneStopped(({ traceDir }) => {
      const file = channelFile(traceDir, `trace/${ownerId}`);
      const lines = readFileSync(file, 'utf8').split('\n').filter((l) => l !== '');
      const last = JSON.parse(lines[lines.length - 1]!) as { seq: number; ts: number };
      // Match the `rolling-back` record written by `run_grant_rollback` when
      // restarting with the previous authority fails because the sandbox is unavailable.
      appendFileSync(file, `${JSON.stringify({
        ...last, seq: last.seq + 1, ts: last.ts + 1,
        body: { type: 'tunel', subtype: 'write-grant-phase', operation_id: 'sandbox-rollback',
          phase: 'rolling-back', reason: SANDBOX },
      })}\n`);
      // Other reasons retain the quieter diagnostic style.
      appendFileSync(file, `${JSON.stringify({
        ...last, seq: last.seq + 2, ts: last.ts + 2,
        body: { type: 'tunel', subtype: 'write-grant-phase', operation_id: 'other-rollback',
          phase: 'rolling-back', reason: OTHER_REASON },
      })}\n`);
    });

    await screen.open();
    await screen.page.locator(`[data-resident-open="${ownerId}"]`).tap();
    await screen.waitForText('before the rollback');
    const row = '[data-grant-phase="rolling-back"][data-grant-operation="sandbox-rollback"]';
    const reason = `${row}[data-grant-reason] [data-record-preview]`;
    const other = '[data-grant-operation="other-rollback"]';
    // The app's own words for the server's sandbox sentence on a write access row.
    const GRANT_SANDBOX = 'The sandbox is missing or out of date. Run the installer again on the computer.';
    await screen.waitForSelector(reason);
    await screen.waitForSelector(`details${other}`);
    expect(await screen.page.locator(reason).innerText())
      .toBe(`${GRANT_PHASE_PREVIEW['rolling-back']} ${GRANT_SANDBOX}`);
    // A reason with no sentence is not beside the title: it is behind the
    // bubble's ▸, closed until opened, and reads there verbatim.
    expect(await screen.page.locator(`${other}[data-grant-reason]`).count()).toBe(0);
    const otherUnfold = screen.page.locator(`details${other}`);
    expect(await otherUnfold.evaluate((d) => (d as HTMLDetailsElement).open)).toBe(false);
    expect(await screen.page.locator(`${other} [data-unfold-text]`).isVisible()).toBe(false);
    await otherUnfold.locator('summary').tap();
    await screen.waitForSelector(`details${other}[open]`);
    expect(await screen.page.locator(`${other} [data-unfold-text]`).innerText()).toContain(OTHER_REASON);
    await screen.page.locator(other).evaluate((r) => r.scrollIntoView({ block: 'center' }));
    await screen.waitForScrollSettle('[data-tail]:not([hidden])');
    await screen.nextFrame();
    await expectOnPhone(screen, other, `${other} [data-unfold-text]`);
    await screen.page.locator(row).evaluate((r) => r.scrollIntoView({ block: 'center' }));
    await screen.waitForScrollSettle('[data-tail]:not([hidden])');
    await screen.nextFrame();
    await expectOnPhone(screen, row, reason);
    console.log(`WebKit screenshot: ${await screen.shot('approval-rollback-sandbox-out-of-date', { fullPage: false })}`);
  }, {}, { device: DEVICE });
}, 120_000);
