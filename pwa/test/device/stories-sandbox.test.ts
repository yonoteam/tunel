// A server whose sandbox helper is missing or out of date, on the real screen
// at the Home Screen app's size (414×896, iPhone XR metrics) in real WebKit.
//
// The same sentence in every place a launch can be refused for it: a resident
// launched from the picker, an app opened from the explorer, a stopped
// session picked up, and a session restarted to take a write grant. Those
// four turn the failure on through the debug build's own switch
// (`Stack.refuseSandbox`), never with a record written by hand. The fifth is
// a render of the write grant's rollback row with its reason, beside a row
// whose reason is anything else, which keeps its quieter style: no story
// reaches a rollback, so its record is written into the store, and the
// control plane's own test proves the record is what it writes.
//
// Each story asserts the sentence is wholly on the phone, that nothing runs
// off its side, and saves the full screen, which is the evidence a person
// looks at. A pass is `confirmed in simulator (WebKit, iPhone metrics)`, not
// `confirmed on device`.
import { appendFileSync, cpSync, existsSync, mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

/** 414×896: the Home Screen app's size. */
const DEVICE = 'iPhone XR';
const PHONE = { width: 414, height: 896 };
/** Written out rather than imported, so a change to the app's copy fails
 *  here too. */
const SANDBOX = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';
const APP_FIXTURES = path.join(__dirname, '..', 'walkthrough', 'fixtures', 'apps');
/** A grant reason that is not the sandbox sentence. */
const OTHER_REASON = 'the previous authority could not be restored';

type Box = { x: number; y: number; width: number; height: number };

/** The element is wholly inside the phone, its words (`words`) inside their
 *  own box, and the page does not scroll sideways. */
async function expectOnPhone(screen: Screen, selector: string, words: string = selector): Promise<Box> {
  expect(screen.page.viewportSize()).toEqual(PHONE);
  const box = await screen.box(selector);
  expect(box.x, `${selector} starts off the left of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.x + box.width, `${selector} runs off the right of the phone`).toBeLessThanOrEqual(PHONE.width + 0.5);
  expect(box.y, `${selector} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.y + box.height, `${selector} sits below the bottom of the phone`).toBeLessThanOrEqual(PHONE.height + 0.5);
  // The words, not the banner: a banner's × sits in its padding by design.
  await screen.assertTextInsideItsBox(words);
  await screen.assertNoOverflow();
  return box;
}

/** The drawn text style of the first element `selector` matches. */
async function textStyle(screen: Screen, selector: string): Promise<{ font: string; size: string; color: string }> {
  return screen.page.locator(selector).first().evaluate((e) => {
    const c = getComputedStyle(e);
    return { font: c.fontFamily, size: c.fontSize, color: c.color };
  });
}

/** The store's file for a channel, by the same injective mapping as
 *  `file_for` in `crates/tunel-cp/src/store.rs`. */
function channelFile(traceDir: string, channel: string): string {
  const flat = [...Buffer.from(channel)].map((b) => {
    const c = String.fromCharCode(b);
    return /[A-Za-z0-9_-]/.test(c) ? c : `%${b.toString(16).toUpperCase().padStart(2, '0')}`;
  }).join('');
  return path.join(traceDir, `${flat}.jsonl`);
}

/** Opens the launch picker and fills it for a Claude Code resident in a new
 *  folder. */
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
    await screen.page.locator('[data-create-launch]').tap();
    const notice = screen.page.locator('[data-browse-notice]');
    // "starting…" first, then the answer.
    await screen.waitFor(async () => (await notice.count()) > 0 && (await notice.innerText()) !== 'starting…',
      'the launch to be answered', 30_000);
    expect(await notice.innerText()).toBe(SANDBOX);
    // The picker redraws its notice on every render, so it is measured where
    // it is drawn (at the top) rather than scrolled to.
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
    await page.locator('[data-pick-up]').tap();
    const line = '[data-resume-result="sandbox-unavailable"]';
    await screen.waitForSelector(line, 30_000);
    expect(await page.locator(`${line} .s-main`).innerText()).toBe(SANDBOX);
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
    await screen.tap('tunel-app.toml');
    const line = '[data-app-status][data-app-state="refused"]';
    await screen.waitForSelector(line, 45_000);
    expect(await page.locator(line).innerText()).toBe(`The app's command could not be started. ${SANDBOX}`);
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
    if (!requestId.startsWith('grant-')) throw new Error('the write-grant card has no operation identity');
    const operationId = requestId.slice('grant-'.length);

    // The resident was launched; the restart that takes the grant is what
    // meets the missing sandbox.
    stack.refuseSandbox(true);
    const approve = page.locator(`[data-approval="${requestId}"] [data-approve]`);
    await approve.scrollIntoViewIfNeeded();
    await approve.tap();
    const reason = `[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"] [data-grant-reason]`;
    await screen.waitForSelector(reason, 30_000);
    const phase = `[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"]`;
    const row = page.locator(phase).last();
    const key = await row.getAttribute('data-key');
    if (!key) throw new Error('the grant phase row has no trace record identity');
    // Capture the selected record, so a redraw preserves the measurement's
    // identity even when it replaces the DOM node between geometry and style.
    const measured = `${phase}[data-key=${JSON.stringify(key)}]`;
    await page.locator(measured).evaluate((r) => r.scrollIntoView({ block: 'center' }));
    await screen.waitForScrollSettle('[data-tail]:not([hidden])');
    await screen.nextFrame();
    expect(await page.locator(measured).count()).toBe(1);
    expect(await page.locator(`${measured} [data-grant-reason]`).innerText()).toBe(SANDBOX);
    await expectOnPhone(screen, measured, `${measured} [data-grant-reason]`);
    // The operator's ruling: the sentence reads in the row's normal text,
    // like the phase copy above it, not in the grey monospace of evidence.
    expect(await textStyle(screen, `${measured} [data-grant-reason]`))
      .toEqual(await textStyle(screen, `${measured} [data-grant-phase-copy]`));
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
      // The record `run_grant_rollback` writes when the restart on the old
      // authority is refused for the sandbox and the grant is still rolling
      // back.
      appendFileSync(file, `${JSON.stringify({
        ...last, seq: last.seq + 1, ts: last.ts + 1,
        body: { type: 'tunel', subtype: 'write-grant-phase', operation_id: 'sandbox-rollback',
          phase: 'rolling-back', reason: SANDBOX },
      })}\n`);
      // Any other reason stays evidence, in the quieter style it always had.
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
    const reason = `${row} [data-grant-reason]`;
    const other = '[data-grant-operation="other-rollback"]';
    await screen.waitForSelector(reason);
    await screen.waitForSelector(`${other} [data-grant-reason]`);
    expect(await screen.page.locator(reason).innerText()).toBe(SANDBOX);
    expect(await textStyle(screen, reason)).toEqual(await textStyle(screen, `${row} [data-grant-phase-copy]`));
    const copy = await textStyle(screen, `${other} [data-grant-phase-copy]`);
    const evidence = await textStyle(screen, `${other} [data-grant-reason]`);
    expect(evidence.font, 'another reason keeps its monospace').not.toBe(copy.font);
    expect(evidence.color, 'another reason keeps its quieter colour').not.toBe(copy.color);
    await screen.page.locator(row).evaluate((r) => r.scrollIntoView({ block: 'center' }));
    await screen.waitForScrollSettle('[data-tail]:not([hidden])');
    await screen.nextFrame();
    await expectOnPhone(screen, row, reason);
    console.log(`WebKit screenshot: ${await screen.shot('approval-rollback-sandbox-out-of-date', { fullPage: false })}`);
  }, {}, { device: DEVICE });
}, 120_000);
