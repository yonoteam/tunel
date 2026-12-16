// Real stack and built app, measured in WebKit at Home Screen size. Rare
// lifecycle records are seeded while the control plane is stopped. The
// explicitly named input fixtures below exercise display, not server emission.
// Mutations: old reasonline drawing, triangle after message, opaque unfolded
// text, disclosure after dismiss, and disk warnings after workspace content.
import { afterEach, expect, test } from 'vitest';
import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceCanRun } from './prerequisites.js';
import { deviceReady, deviceStory, IPHONE, teardownLiveDeviceStory, type Screen } from './screen.js';
import { channelFile, type Stack } from '../walkthrough/server.js';

afterEach(teardownLiveDeviceStory);
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));
const MEMORY = 'stopped at a memory limit';
const DISK = 'Tunel stopped this resident because a writable filesystem reached its emergency reserve.';
const capacity = (free: number) => JSON.stringify({ blocks: 100 * 1024 ** 3,
  available: free * 1024 ** 3, free: 100 * 1024 ** 3, block_size: 1 });

// Only the second real sandbox-refused launch gets an unknown display reason.
// The nonce, actual refusal result and absence of a started resident stay real.
function launchReasonInput(): void {
  const parse = JSON.parse;
  let answers = 0;
  JSON.parse = function (text, reviver) {
    const value = parse(text, reviver);
    const f = value?.op === 'frame' ? value.frame : undefined;
    if (f?.channel === 'control' && f.type === 'launch_ack' && ++answers === 2) {
      f.body.reason = 'fixture: launch refused by an unfamiliar server rule';
    }
    return value;
  };
}

runIf('launch refusal keeps known words readable and unknown words behind the triangle', async () => {
  await deviceStory('ui-consistency-launch', async (stack, screen) => {
    stack.refuseSandbox(true);
    await openPhone(screen);
    const page = screen.page;
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-launch-here]').waitFor();
    await page.locator('[data-resident-name]').fill('reporter');
    await page.locator('[data-harness="claude-code"]').tap();
    await screen.waitForSelector('[data-model-wheel]');
    for (const [index, folder] of ['known-launch', 'unknown-launch'].entries()) {
      await page.locator('[data-new-dir]').fill(folder);
      const release = await stack.holdDiskAdmissionLease();
      try {
        await page.locator('[data-create-launch]').tap();
        await screen.waitFor(async () => (await page.locator('[data-browse-notice]').textContent())?.startsWith('reporter not started') === true,
          'the real sandbox refusal answer');
      } finally { await release(); }
      await screen.nextFrame();
      await page.locator('[data-browse-notice]').scrollIntoViewIfNeeded();
      if (index === 0) {
        expect(await page.locator('[data-browse-notice]').innerText())
          .toBe('reporter not started: the sandbox is missing or out of date. Run the installer again on the computer.');
        expect(await page.locator('[data-browse-notice] details').count()).toBe(0);
        await screen.assertTextInsideItsBox('[data-browse-notice]');
        await shot(screen, 'launch-known', '[data-browse-notice]');
      } else {
        const d = '[data-browse-notice] details.unfold';
        expect(await page.locator(`${d} summary`).innerText()).toBe('reporter not started.');
        await disclosure(screen, d, 'launch-unknown');
        expect(await page.locator(`${d} [data-unfold-text]`).innerText())
          .toBe('The launch was refused with this reason.\n\nfixture: launch refused by an unfamiliar server rule');
      }
    }
    await page.locator('[data-create-launch]').scrollIntoViewIfNeeded();
    expect(await page.locator('[data-create-launch]').isEnabled()).toBe(true);
    expect((await screen.box('[data-create-launch]')).height).toBeGreaterThanOrEqual(44);
    await shot(screen, 'launch-controls', '[data-create-launch]');
    expect(await page.locator('[data-browse-path]').count()).toBe(0);
  }, {}, { device: IPHONE, initScript: launchReasonInput });
}, 120_000);

// Rendering-only fixture on the second correlated listing, after the real
// root has settled. The stack did not emit this error. Navigation keeps the
// established root and its controls when the child listing is refused.
function pickerReasonInput(): void {
  const parse = JSON.parse;
  let listings = 0;
  JSON.parse = function (text, reviver) {
    const value = parse(text, reviver);
    const f = value?.op === 'frame' ? value.frame : undefined;
    if (f?.channel === 'control' && f.type === 'listing' && ++listings === 2) {
      f.body.reason = 'fixture-unknown';
      f.body.error = 'fixture: folder listing rejected by an unfamiliar server rule';
    }
    return value;
  };
}

runIf('folder picker keeps crumbs and controls while its unknown error unfolds', async () => {
  await deviceStory('ui-consistency-picker', async (stack, screen) => {
    mkdirSync(path.join(stack.dir, 'work', 'child'), { recursive: true });
    await openPhone(screen);
    const page = screen.page;
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-launch-here]').waitFor();
    expect(await page.locator('[data-browse-error]').count()).toBe(0);
    await page.locator('[data-dir="child"] .rowhit').tap();
    await page.locator('[data-browse-error]').waitFor();
    expect(await page.locator('[data-browse-path]').count()).toBe(0);
    expect(await page.locator('[data-crumb][aria-current="page"]').count()).toBe(1);
    const d = '[data-browse-error] details.unfold';
    expect(await page.locator(`${d} summary`).innerText()).toBe('This folder could not be read.');
    await disclosure(screen, d, 'picker-error');
    expect(await page.locator(`${d} [data-unfold-text]`).innerText())
      .toBe('The folder could not be listed.\n\nreason: fixture-unknown\nerror: fixture: folder listing rejected by an unfamiliar server rule');
    await page.locator('[data-resident-name]').fill('reporter');
    await page.locator('[data-harness="claude-code"]').tap();
    await screen.waitForSelector('[data-model-wheel]');
    await page.locator('[data-new-dir]').fill('new-workspace');
    for (const control of ['[data-launch-here]', '[data-create-launch]']) {
      await page.locator(control).scrollIntoViewIfNeeded();
      expect(await page.locator(control).isEnabled()).toBe(true);
      expect((await screen.box(control)).height).toBeGreaterThanOrEqual(44);
      await shot(screen, control.includes('create') ? 'picker-create' : 'picker-launch-here', control);
    }
    expect(await page.locator(d).evaluate((e) => (e as HTMLDetailsElement).open)).toBe(true);
  }, {}, { device: IPHONE, initScript: pickerReasonInput });
}, 120_000);

async function openPhone(screen: Screen): Promise<void> {
  await screen.open({ viewport: { width: 414, height: 896 } });
  await screen.nextFrame();
}

async function drawn(screen: Screen, selector: string): Promise<void> {
  await screen.page.locator(selector).first().waitFor();
  await screen.nextFrame();
  await screen.page.locator(selector).first().evaluate(async (e) => {
    await Promise.all(e.getAnimations({ subtree: true }).map((a) => a.finished));
  });
  await screen.nextFrame();
}

async function shot(screen: Screen, name: string, selector: string): Promise<void> {
  await drawn(screen, selector);
  expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
  await screen.assertNoOverflow();
  const box = await screen.box(selector);
  expect(box.y, `${name} begins on screen`).toBeGreaterThanOrEqual(0);
  expect(box.y + box.height, `${name} ends on screen`).toBeLessThanOrEqual(896);
  expect(await screen.page.evaluate(() => ({ width: visualViewport!.width, height: visualViewport!.height })))
    .toEqual({ width: 414, height: 896 });
  console.log(`Full screen: ${await screen.shot(name, { fullPage: false })}`);
}

async function disclosure(screen: Screen, selector: string, name: string, banner?: string): Promise<void> {
  const d = screen.page.locator(selector);
  await drawn(screen, selector);
  expect(await d.evaluate((e) => (e as HTMLDetailsElement).open)).toBe(false);
  // A record bubble is white itself; every other ▸ has no background of its own.
  const bubble = await d.evaluate((e) => e.classList.contains('record-bubble'));
  const tri = await screen.box(`${selector} .tri`);
  // A bubble's words are a block the floated ▸ sits in; its title is what follows the ▸.
  const message = await screen.box(bubble ? `${selector} [data-record-title]` : `${selector} .unfold-msg`);
  await screen.assertTextInsideItsBox(`${selector} .unfold-msg`);
  expect(tri.x + tri.width, 'triangle precedes the message').toBeLessThanOrEqual(message.x);
  expect((await screen.box(`${selector} summary`)).height).toBeGreaterThanOrEqual(44);
  if (banner) {
    expect(await screen.page.locator(`${banner} .s-main > details.unfold`).count()).toBe(1);
    expect(await screen.page.locator(banner).evaluate((e) => e.lastElementChild?.hasAttribute('data-dismiss'))).toBe(true);
  }
  await shot(screen, `${name}-closed`, `${selector} summary`);
  await d.locator('summary').tap();
  await screen.page.locator(`${selector}[open]`).waitFor();
  await drawn(screen, selector);
  expect(await d.locator('[data-unfold-text]').isVisible()).toBe(true);
  for (const target of bubble ? [`${selector} [data-unfold-text]`] : [selector, `${selector} [data-unfold-text]`]) {
    expect(await screen.page.locator(target).evaluate((e) => getComputedStyle(e).backgroundColor))
      .toBe('rgba(0, 0, 0, 0)');
  }
  if (bubble) {
    expect(await d.evaluate((e) => getComputedStyle(e).backgroundColor)).not.toBe('rgba(0, 0, 0, 0)');
    const outer = await screen.box(selector);
    const text = await screen.box(`${selector} [data-unfold-text]`);
    expect(text.y + text.height, 'the opened text stays inside the bubble').toBeLessThanOrEqual(outer.y + outer.height + 0.5);
  }
  await shot(screen, `${name}-open`, `${selector} [data-unfold-text]`);
}

runIf('conversation failure and stopped mark unfold on their own background', async () => {
  await deviceStory('ui-consistency-conversation', async (stack, screen) => {
    const id = await stack.startResident('conversation');
    await stack.waitForResidentSession(id);
    await stack.emitRecord(id, 'Before the seeded records.');
    const raw = '/example/' + 'long-path-component-'.repeat(18);
    await stack.withControlPlaneStopped(({ traceDir }) => {
      const file = channelFile(traceDir, `trace/${id}`);
      const lines = readFileSync(file, 'utf8').trim().split('\n');
      const last = JSON.parse(lines.at(-1)!);
      const bodies = [
        { type: 'tunel', subtype: 'spool_overflow', dropped_records: 7, dropped_bytes: 4096, spool_max_bytes: 8192 },
        { type: 'tunel', subtype: 'stopped', state_since: last.ts + 2, reason: raw },
      ];
      bodies.forEach((body, index) => appendFileSync(file, JSON.stringify({ ...last,
        seq: last.seq + index + 1, ts: last.ts + index + 1, body }) + '\n'));
    });
    await openPhone(screen);
    await screen.page.locator(`[data-resident-open="${id}"]`).tap();
    const failure = 'details.record-bubble[data-failure="spool_overflow"]';
    await disclosure(screen, failure, 'failure');
    expect(await screen.page.locator(`${failure} [data-unfold-text]`).innerText())
      .toBe('The spool overflowed and dropped records.\n\n7 records and 4096 bytes lost. At most 8192 bytes can wait.');
    await screen.page.locator(`${failure} summary`).tap();
    const mark = 'details.record-bubble[data-lifecycle="stopped"]';
    const alignedMark = async (closed?: Readonly<Record<string, number>>) => {
      await drawn(screen, mark);
      const bubble = await screen.box(mark);
      const tri = await screen.box(`${mark} .tri`);
      const title = await screen.box(`${mark} [data-record-title]`);
      const time = await screen.box(`${mark} [data-record-time]`);
      expect(tri.x + tri.width, 'the triangle precedes the title').toBeLessThanOrEqual(title.x);
      expect(time.x, 'the time is right of the title').toBeGreaterThan(title.x + title.width);
      expect(bubble.x + bubble.width - (time.x + time.width), 'the time sits at the right edge').toBeLessThanOrEqual(16);
      const geometry = { triX: tri.x, titleX: title.x, titleY: title.y, timeX: time.x, timeY: time.y };
      if (closed) for (const [key, value] of Object.entries(geometry)) {
        expect(Math.abs(value - closed[key]!), `${key} keeps its closed geometry`).toBeLessThanOrEqual(0.5);
      }
      return geometry;
    };
    expect(await screen.page.locator(`${mark} [data-unfold-text]`).isHidden()).toBe(true);
    // The title is upright whether or not the bubble carries a disclosure.
    expect(await screen.page.locator(`${mark} [data-record-title]`).evaluate((e) => getComputedStyle(e).fontStyle),
      'the stopped title is not italic').toBe('normal');
    const closed = await alignedMark();
    await disclosure(screen, mark, 'mark');
    expect(await screen.page.locator(`${mark} [data-unfold-text]`).innerText())
      .toBe(`Tunel gave this reason for the change.\n\n${raw}`);
    await alignedMark(closed);
    await screen.page.locator(`${mark} summary`).tap();
    await drawn(screen, mark);
    expect(await screen.page.locator(`${mark} [data-unfold-text]`).isHidden()).toBe(true);
    await alignedMark(closed);
  }, {}, { device: IPHONE });
}, 120_000);

runIf('file navigation reaches the actual bad-settings red app banner', async () => {
  await deviceStory('ui-consistency-app', async (stack, screen) => {
    const work = path.join(stack.dir, 'work', 'files');
    mkdirSync(path.join(work, 'bad'), { recursive: true });
    writeFileSync(path.join(work, 'bad', 'tunel-app.toml'), '[serve]\ncommand = 3\n');
    writeFileSync(path.join(work, 'notes.txt'), 'A readable file.\n');
    const id = await stack.startResident('files');
    await openPhone(screen);
    const page = screen.page;
    await page.locator(`[data-resident-open="${id}"]`).tap();
    await page.locator('[data-open-files]').first().tap();
    await page.locator('[data-entry="notes.txt"] .rowhit').tap();
    await screen.waitFor(async () => (await page.locator('[data-editor-host]').textContent())?.includes('A readable file.') === true,
      'the real file contents to arrive');
    await shot(screen, 'file-open', '[data-editor-host]');
    await page.locator('[data-file-back]').tap();
    await page.locator('[data-entry="bad"] .rowhit').tap();
    await page.locator('[data-entry="tunel-app.toml"] .rowhit').tap();
    const banner = '[data-app-status].statusbanner.is-halt';
    await disclosure(screen, `${banner} details.unfold`, 'red', banner);
    expect(await page.locator(`${banner} summary`).innerText()).toBe('The app’s settings file has a mistake.');
    expect(await page.locator(`${banner} [data-unfold-text]`).innerText())
      .toContain('The app’s tunel-app.toml could not be read. Fix it, then open the app again.\n\n');
    expect(await page.locator('iframe[data-app-frame]').count()).toBe(0);
  }, { appPorts: 4 }, { device: IPHONE });
}, 120_000);

async function seedRows(stack: Stack, single: boolean): Promise<{ owner: string; stopped: string; child: string }> {
  const owner = await stack.startResident(single ? 'single' : 'shared');
  await stack.waitForResidentSession(owner);
  const stopped = `stopped-${owner.slice(-8)}`;
  const child = `child-${owner.slice(-8)}`;
  await stack.withControlPlaneStopped(({ registryPath }) => {
    const registry = JSON.parse(readFileSync(registryPath, 'utf8'));
    const base = registry[owner];
    const dir = single ? path.join(stack.dir, 'work', 'reporter') : base.dir;
    mkdirSync(dir, { recursive: true });
    const add = (id: string, name: string, parent: string | null, reason: string | null) => {
      const row = structuredClone(base);
      Object.assign(row, { model_id: id, unit: `resident-${id}.service`, session_id: `fixture-${id}`,
        name, dir, mandate_path: path.join(dir, 'agents', 'mandate.md'),
        parent_id: parent, origin: parent ? 'tunel-spawned' : 'operator', state: 'stopped',
        state_since: Date.now(), reason, marks_owed: [], imported_through: null, import_owed: null });
      Object.assign(row.execution, { kind: 'independent', execution_owner_id: id, authority_owner_id: id,
        scope: null, native_binding: null, native_generation: 0, native_state: null, native_capabilities: null,
        owner_native_lifecycle_debt: null, owner_hard_stop_intent: null, reported_cwd: null });
      registry[id] = row;
    };
    add(stopped, 'reporter', null, single ? MEMORY : DISK);
    add(child, 'writer', stopped, null);
    writeFileSync(registryPath, JSON.stringify(registry, null, 2) + '\n');
  });
  return { owner, stopped, child };
}

async function rowGeometry(screen: Screen, id: string, single: boolean): Promise<void> {
  await drawn(screen, `[data-resident-reason="${id}"]`);
  const result = await screen.page.locator(`[data-resident-reason="${id}"]`).evaluate((reason, isSingle) => {
    const card = reason.closest('[data-workspace]')!;
    const entry = reason.closest('[data-resident]') ?? card;
    const name = card.querySelector(`[data-resident-open="${reason.getAttribute('data-resident-reason')}"]`)!;
    const range = document.createRange();
    range.selectNodeContents(name);
    const lines = new Set([...range.getClientRects()].filter((r) => r.width && r.height).map((r) => Math.round(r.top))).size;
    const probe = document.createElement('span');
    probe.style.color = 'var(--warn)'; probe.style.backgroundColor = 'var(--warn-soft)';
    document.body.appendChild(probe);
    const desired = getComputedStyle(probe);
    const result = { lines, color: getComputedStyle(reason).color, wantColor: desired.color,
      tint: getComputedStyle(isSingle ? card : entry).backgroundColor, wantTint: desired.backgroundColor,
      cardTint: getComputedStyle(card).backgroundColor,
      others: [...card.querySelectorAll('[data-resident]')].filter((e) => e !== entry).map((e) => getComputedStyle(e).backgroundColor),
      oldReasonBoxes: card.querySelectorAll('.reasonline').length };
    probe.remove();
    return result;
  }, single);
  expect(result.lines).toBe(1);
  expect(result.color).toBe(result.wantColor);
  expect(result.tint).toBe(result.wantTint);
  expect(result.oldReasonBoxes).toBe(0);
  if (!single) {
    expect(result.cardTint).not.toBe(result.wantTint);
    expect(result.others.length).toBeGreaterThan(0);
    for (const tint of result.others) expect(tint).not.toBe(result.wantTint);
  }
}

runIf('single and inline row reasons replace metadata and retain child selection facts', async () => {
  for (const single of [true, false]) await deviceStory(`ui-consistency-row-${single ? 'single' : 'inline'}`, async (stack, screen) => {
    const { stopped } = await seedRows(stack, single);
    await openPhone(screen);
    await rowGeometry(screen, stopped, single);
    const reason = `[data-resident-reason="${stopped}"]`;
    expect(await screen.page.locator(reason).innerText()).toBe(single
      ? 'Stopped at its memory limit.' : 'Stopped because the disk is almost full.');
    await shot(screen, single ? 'row-single' : 'row-inline', reason);
    if (single) {
      await screen.page.locator('[data-edit-residents]').tap();
      await screen.waitFor(async () => (await screen.page.locator(reason).innerText()).includes('Removes 1 sub-agent too'),
        'selection facts after the reason');
      expect(await screen.page.locator(reason).innerText()).toBe('Stopped at its memory limit. · Removes 1 sub-agent too');
      await shot(screen, 'edit-mode', reason);
    }
  }, {}, { device: IPHONE });
}, 120_000);

runIf('grey disk disclosure stays above the disk-stopped resident', async () => {
  await deviceStory('ui-consistency-disk', async (stack, screen) => {
    const { stopped } = await seedRows(stack, false);
    await openPhone(screen);
    const banner = '[data-disk-warning]';
    await disclosure(screen, `${banner} details.unfold`, 'disk', banner);
    expect(await screen.page.locator(banner).getAttribute('class')).toBe('statusbanner is-pending');
    expect(await screen.page.locator(`${banner} [data-unfold-text]`).innerText()).toContain('free: 15.0 GiB of 100.0 GiB (15.0%)');
    await screen.page.locator(`${banner} summary`).tap();
    await drawn(screen, banner);
    const warning = await screen.box(banner);
    const card = await screen.page.locator(`[data-resident-reason="${stopped}"]`).evaluate((e) => e.closest('[data-workspace]')!.getBoundingClientRect().top);
    expect(warning.y + warning.height, 'disk warning precedes the stopped card').toBeLessThanOrEqual(card);
    await shot(screen, 'disk-stop-order', `[data-resident-reason="${stopped}"]`);
  }, { diskStats: capacity(15) }, { device: IPHONE });
}, 120_000);

// Decrypted-input fixture: a refusal on a real heartbeat and an approval count
// on a real activity snapshot. No claim that this stack emitted these outcomes.
function rareLandingInput(): void {
  const parse = JSON.parse;
  let sent = false;
  JSON.parse = function (text, reviver) {
    const value = parse(text, reviver);
    const f = value?.op === 'frame' ? value.frame : undefined;
    if (f?.channel === 'control' && f.type === 'models') {
      for (const row of f.body.models) if (row.name === 'reporter') row.pending_approvals = 1;
    }
    if (f?.channel === 'control' && f.type === 'heartbeat' && !sent) {
      sent = true; f.type = 'refused'; f.body = { command: 'stop', because: 'stale' };
    }
    return value;
  };
}

runIf('seeded landing refusal unfolds and injected waiting follows the reason', async () => {
  await deviceStory('ui-consistency-landing-input', async (stack, screen) => {
    const { stopped } = await seedRows(stack, false);
    await openPhone(screen);
    const reason = `[data-resident-reason="${stopped}"]`;
    await screen.waitFor(async () => (await screen.page.locator(reason).innerText()).includes('Waiting for you'),
      'the injected approval count after the reason');
    expect(await screen.page.locator(reason).innerText()).toBe('Stopped because the disk is almost full. · Waiting for you');
    await shot(screen, 'waiting-input', reason);
    await disclosure(screen, '[data-refusal="stop"]', 'landing-refusal-input');
    expect(await screen.page.locator('[data-refusal="stop"] [data-unfold-text]').innerText())
      .toBe('Stop was refused. It was signed too long ago. Send it again.\n\ncommand: stop\nreason: stale');
  }, {}, { device: IPHONE, initScript: rareLandingInput });
}, 120_000);

// The real fake-updater card is read first. A second staging publication is
// substituted only to display a rollback result; no install is approved.
function rollbackInput(): void {
  const parse = JSON.parse;
  let first: { request_id: string; serial: number } | undefined;
  JSON.parse = function (text, reviver) {
    const value = parse(text, reviver);
    const f = value?.op === 'frame' ? value.frame : undefined;
    if (f?.channel === 'update' && f.type === 'deploy_card') {
      if (!first) first = f.body;
      else {
        f.type = 'deploy_result';
        f.body = { request_id: first!.request_id, serial: first!.serial,
          outcome: 'rolled_back', reason: 'restart_failed', message: 'fixture: service restart did not complete' };
      }
    }
    return value;
  };
}

runIf('deploy details keep the taller grey summary and rollback cause readable', async () => {
  await deviceStory('ui-consistency-deploy', async (stack, screen) => {
    const { requestId, serial } = await stack.stageDeployCard({ claimed_commit: 'cafefeed000',
      claimed_summary: 'Keep the resident details readable while checking this software update.' });
    await stack.waitForUpdateFrame((f) => f.type === 'deploy_card'
      && (f.body as { request_id?: string }).request_id === requestId);
    await openPhone(screen);
    const card = `[data-deploy-request="${requestId}"]`;
    const claimed = `${card} [data-deploy-claimed]`;
    await drawn(screen, claimed);
    expect((await screen.box(claimed)).height, 'wrapped summary keeps its grey box').toBeGreaterThan(70);
    expect(await screen.page.locator(claimed).evaluate((e) => getComputedStyle(e).backgroundColor))
      .not.toBe('rgba(0, 0, 0, 0)');
    await disclosure(screen, `${card} [data-deploy-details]`, 'deploy-facts');
    const facts = await screen.page.locator(`${card} [data-unfold-text]`).innerText();
    expect(facts).toMatch(/Bundle [0-9a-f]{64}/);
    expect(facts).toContain(`Serial ${serial}`);
    expect(facts).toContain('cafefeed000');
    await shot(screen, 'deploy-card-open', card);
    expect((await screen.box('[data-deploy-slide] [data-slider-knob]')).height).toBeGreaterThanOrEqual(44);
    await stack.stageDeployCard({ claimed_summary: 'Input fixture trigger; no approval.' });
    const banner = '[data-deploy-result="rolled_back"]';
    await disclosure(screen, `${banner} details.unfold`, 'rollback', banner);
    expect(await screen.page.locator('[data-deploy-cause]').innerText()).toBe('Tunel did not restart in time.');
    expect(await screen.page.locator(`${banner} [data-unfold-text]`).innerText())
      .toBe('The updater rolled the deploy back.\n\noutcome: rolled_back\nreason: restart_failed\nmessage: fixture: service restart did not complete');
  }, {}, { device: IPHONE, initScript: rollbackInput });
}, 120_000);

// The seeded request does not exist in the broker. Declining it gives a real
// stale answer, whose result word is substituted to exercise an unknown result.
function unknownGrantInput(): void {
  const parse = JSON.parse;
  JSON.parse = function (text, reviver) {
    const value = parse(text, reviver);
    const f = value?.op === 'frame' ? value.frame : undefined;
    if (f?.channel === 'control' && f.type === 'approval_ack'
      && f.body.request_id === 'fixture-write-access') f.body.result = 'fixture-unknown';
    return value;
  };
}

runIf('write-access heading and unknown result unfold inside the open card', async () => {
  await deviceStory('ui-consistency-write-access', async (stack, screen) => {
    const id = await stack.startResident('writer');
    await stack.waitForResidentSession(id);
    await stack.emitRecord(id, 'Before the seeded write request.');
    await stack.withControlPlaneStopped(({ traceDir }) => {
      const file = channelFile(traceDir, `trace/${id}`);
      const last = JSON.parse(readFileSync(file, 'utf8').trim().split('\n').at(-1)!);
      appendFileSync(file, JSON.stringify({ ...last, seq: last.seq + 1, ts: last.ts + 1,
        body: { type: 'tunel', subtype: 'approval_request', request_id: 'fixture-write-access',
          tool_name: 'request_access', display_name: 'Request write access', suggestions: [],
          card: { card: 'write_grant', operation_id: 'fixture-grant', owner_id: id,
            owner_generation: 'fixture-generation', owner_scope: 'owner-unit',
            requested_root: '/work/reports', reason: 'Write the report.', consequence: 'Restarts the resident.',
            effective_revision: 'revision-one', desired_revision: 'revision-two',
            approved_readonly_pins: [], permanent_exclusions: [], warnings: [],
            harness: 'claude-code', resumable_session: 'fixture-session' } },
      }) + '\n');
    });
    await openPhone(screen);
    await screen.page.locator(`[data-resident-open="${id}"]`).tap();
    const card = '[data-approval="fixture-write-access"]';
    const heading = `${card} [data-write-grant-facts]`;
    await drawn(screen, heading);
    expect(await screen.page.locator(card).evaluate((e) => (e as HTMLDetailsElement).open)).toBe(true);
    expect(await screen.page.locator(`${heading} .tri`).evaluate((e) => getComputedStyle(e).transform))
      .toBe('none');
    await disclosure(screen, heading, 'write-heading');
    expect(await screen.page.locator(`${heading} [data-unfold-text]`).innerText())
      .toBe(`The write access request names its owner and revisions.\n\nowner: ${id} · owner-unit\ncurrent revision: revision-one\nrequested revision: revision-two`);
    await screen.page.locator(`${card} [data-decline]`).scrollIntoViewIfNeeded();
    await drawn(screen, `${card} .approval-acts`);
    expect(await screen.page.locator(heading).evaluate((e) => (e as HTMLDetailsElement).open)).toBe(true);
    for (const action of ['data-approve', 'data-decline']) {
      const button = screen.page.locator(`${card} [${action}]`);
      expect(await button.isEnabled()).toBe(true);
      expect((await screen.box(`${card} [${action}]`)).height).toBeGreaterThanOrEqual(44);
    }
    await shot(screen, 'write-controls', `${card} .approval-acts`);
    await screen.page.locator(`${card} [data-decline]`).tap();
    const banner = `${card} [data-approval-result="fixture-unknown"]`;
    await screen.page.locator(banner).waitFor();
    await screen.page.locator(banner).scrollIntoViewIfNeeded();
    await disclosure(screen, `${banner} details.unfold`, 'write-result', banner);
    expect(await screen.page.locator(`${banner} [data-unfold-text]`).innerText())
      .toBe('The write access answer came back with this result.\n\nresult: fixture-unknown');
  }, {}, { device: IPHONE, initScript: unknownGrantInput });
}, 120_000);

// A display-only device is added to the decrypted listing. Revoking that
// nonexistent identity returns a refusal; only its word is substituted.
function unknownRevokeInput(): void {
  const parse = JSON.parse;
  JSON.parse = function (text, reviver) {
    const value = parse(text, reviver);
    const f = value?.op === 'frame' ? value.frame : undefined;
    if (f?.channel === 'control' && f.type === 'device_list') f.body.devices.push({
      device_id: 'f'.repeat(64), name: 'Fixture tablet', fingerprint: 'f'.repeat(16),
      enrolled_at: 1_690_000_000_000, this_one: false, revocable: true, note: null,
    });
    if (f?.channel === 'control' && f.type === 'revoke_ack') f.body.reason = 'fixture-unknown';
    return value;
  };
}

runIf('Settings keeps the device version line short and unknown revoke detail readable', async () => {
  await deviceStory('ui-consistency-settings', async (_stack, screen) => {
    await openPhone(screen);
    await screen.page.locator('[data-open-settings]').tap();
    const switches = screen.page.locator('[data-setting-row] .scripts-track');
    await switches.first().waitFor();
    const rectangles = await switches.evaluateAll((tracks) => tracks.map((track) => ({
      row: track.closest('[data-setting-row]')?.getAttribute('data-setting-row'),
      controls: [track.parentElement!, track, track.firstElementChild!].map((element) => {
        const { x, y, width, height } = element.getBoundingClientRect();
        return { x, y, width, height };
      }),
    })));
    process.stderr.write(`Settings switch rectangles ${JSON.stringify(rectangles)}\n`);
    expect(rectangles).toHaveLength(3);
    const rows = screen.page.locator('[data-setting-row]:has(.scripts-track)');
    expect(await rows.evaluateAll((elements) => elements.map((row) =>
      Array.from(row.children).map((child) => child.classList[0] ?? child.localName))))
      .toEqual(Array.from({ length: 3 }, () => ['setting-words', 'help-btn', 'label']));
    const dimensions = rectangles.map(({ controls }) => controls.map(({ width, height }) => [width, height]));
    expect(dimensions).toEqual(Array.from({ length: 3 }, () => [[56, 44], [40, 22], [18, 18]]));
    await screen.page.locator('[data-setting-row="diagnostics"]').scrollIntoViewIfNeeded();
    await screen.shot('settings-switches', { fullPage: false });
    const largerText = await screen.page.addStyleTag({ content: '[data-setting-row] .setting-word { font-size: 22.5px; }' });
    expect(await rows.locator('.setting-word').first().evaluate((label) => getComputedStyle(label).fontSize)).toBe('22.5px');
    await screen.shot('settings-switches-large-text', { fullPage: false });
    await largerText.evaluate((style) => style.parentNode?.removeChild(style));
    await screen.page.locator('[data-settings-app]').scrollIntoViewIfNeeded();
    const app = screen.page.locator('[data-settings-app]');
    expect(await app.locator('[data-settings-app-info] > .kv > .kv-key').allTextContents()).toEqual(['Build', 'Server']);
    expect(await app.getByText('About', { exact: true }).count()).toBe(1);
    await shot(screen, 'settings-version', '[data-settings-app]');
    const slider = `[data-revoke="${'f'.repeat(64)}"]`;
    await screen.page.locator(slider).scrollIntoViewIfNeeded();
    await screen.slide(slider);
    const error = '[data-devices-error]';
    await screen.page.locator(error).waitFor();
    await screen.page.locator(error).scrollIntoViewIfNeeded();
    expect(await screen.page.locator(error).evaluate((e) => e.lastElementChild?.hasAttribute('data-dismiss'))).toBe(true);
    await disclosure(screen, `${error} details.unfold`, 'settings-revoke');
    expect(await screen.page.locator(`${error} [data-unfold-text]`).innerText())
      .toBe('The device could not be removed.\n\nreason: fixture-unknown');
  }, {}, { device: IPHONE, initScript: unknownRevokeInput });
}, 120_000);

// Launch's two text boxes are the shared `.field`: the box Settings draws for
// a rename, with its focus ring around the whole box rather than the input.
runIf('launch text boxes are the same box as the Settings rename box, ringed on the box', async () => {
  await deviceStory('ui-consistency-launch-fields', async (_stack, screen) => {
    await openPhone(screen);
    const page = screen.page;
    const boxOf = (input: string) => page.locator(input).evaluate((e) => {
      const field = e.closest('.field');
      const r = field?.getBoundingClientRect();
      const font = getComputedStyle(e);
      return r === undefined ? null : { height: r.height, radius: getComputedStyle(field!).borderTopLeftRadius,
        font: [font.fontFamily, font.fontSize, font.fontWeight] };
    });
    await page.locator('[data-open-settings]').tap();
    await page.locator('[data-rename]').scrollIntoViewIfNeeded();
    await page.locator('[data-rename]').tap();
    await page.locator('[data-rename-input]').waitFor();
    const rename = await boxOf('[data-rename-input]');
    expect(rename, 'the rename box is a .field').not.toBeNull();
    await page.locator('[data-settings-back]').tap();
    await page.locator('[data-new-resident]').first().tap();
    await page.locator('[data-launch-here]').waitFor();
    for (const input of ['[data-resident-name]', '[data-new-dir]']) {
      expect(await boxOf(input), `${input} is the rename box`).toEqual(rename);
    }
    await page.locator('[data-resident-name]').tap();
    await screen.nextFrame();
    const ring = await page.locator('[data-resident-name]').evaluate((e) => ({
      field: getComputedStyle(e.closest('.field') ?? e).outlineStyle,
      input: getComputedStyle(e).outlineStyle,
    }));
    expect(ring).toEqual({ field: 'solid', input: 'none' });
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await shot(screen, 'launch-fields', '[data-launch-here]');
  }, {}, { device: IPHONE });
}, 120_000);
