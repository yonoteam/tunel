// The landing-polish round's measurements, in real WebKit at four phone
// widths. The operator, about dimensions: "how can we ensure that that
// doesn't happen?" So each complaint is turned into a number this file reads
// off the engine's own layout, at 320, 375, 390 and 414px:
//
//   * "if the name of the agent is relatively large, e.g “reporter” the box to
//     be ticked makes the name go to new lines and it looks ugly" — the number
//     of lines the name occupies, measured on the name element alone (the
//     distinct tops of its text's line boxes), so a row made tall by its 44px
//     box does not count as a wrapped name;
//   * "the “select all eligible” and “remove N selected” boxes are too big
//     (and verbose), forcing a “new line” and stacking them" — the number of
//     rows the toolbar's buttons occupy (their distinct tops);
//   * the count pills on one row from 375px, every dismiss control and small
//     choice a 44px target with a drawing of at most 24px, and nothing past
//     the right edge at any of the four widths.
//
// The landing is the one the operator described, in durable state the real
// control plane serves: a stopped coordinator called "reporter" with a
// spawned child and two finished native tasks, beside residents in the same
// folder, and a second folder with one running resident whose bell can be
// lit. Everything is real — `tunneld`, `tunel-cp`, residents — and seeded only
// through the registry and the native store while the control plane is down.
//
// `afterEach(teardownLiveDeviceStory)` is not optional; see `screen.ts`.
import { test, expect, afterEach } from 'vitest';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import type { Page } from 'playwright';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import type { Stack } from '../walkthrough/server.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** The widths the round is measured at: the smallest phone still sold, the
 *  two common ones, and the iPhone 11 the rest of this layer runs at. */
const WIDTHS = [320, 375, 390, 414] as const;

function jsonRecord(pathname: string): Record<string, any> {
  return JSON.parse(readFileSync(pathname, 'utf8')) as Record<string, any>;
}

/** The control plane's id for a native child, from its durable identity. */
function nativeModelId(ownerId: string, harnessSessionId: string, nativeAgentId: string): string {
  const hash = createHash('sha256');
  for (const component of [ownerId, harnessSessionId, nativeAgentId]) {
    const bytes = Buffer.from(component, 'utf8');
    const length = Buffer.alloc(8);
    length.writeBigUInt64BE(BigInt(bytes.length));
    hash.update(length);
    hash.update(bytes);
  }
  return `native-${hash.digest('hex')}`;
}

interface Landing { planner: string; tunel: string; reporter: string; writer: string; archivist: string; builder: string }

/** The operator's landing. `my_projects` holds the running "planner" (a real
 *  resident, renamed), the stopped coordinator "reporter" with its three
 *  sub-agents, a stopped Codex "archivist" and a stopped "builder"; `tunel`
 *  holds one running resident on its own, so its row and bell sit on the
 *  landing itself. */
async function seedOperatorLanding(stack: Stack): Promise<Landing> {
  const planner = await stack.startResident('my_projects');
  const tunel = await stack.startResident('tunel');
  const registryFile = path.join(stack.dir, 'residents.json');
  await expect.poll(() => jsonRecord(registryFile)[planner]?.session_id, { timeout: 30_000 }).toBeTruthy();
  const suffix = planner.slice(-8);
  const landing: Landing = {
    planner, tunel,
    reporter: `reporter-${suffix}`, writer: `writer-${suffix}`,
    archivist: `archivist-${suffix}`, builder: `builder-${suffix}`,
  };
  const now = Date.now();
  await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
    const registry = jsonRecord(registryPath);
    const owner = registry[planner];
    owner.name = 'planner';
    const dir = owner.dir as string;
    const addRecord = (modelId: string, name: string, fields: Record<string, unknown>) => {
      const row = JSON.parse(JSON.stringify(owner)) as Record<string, any>;
      Object.assign(row, {
        model_id: modelId, unit: `resident-${modelId}.service`, session_id: `fixture-${modelId}`,
        name, dir, mandate_path: path.join(dir, 'agents', 'mandate.md'), parent_id: null,
        origin: 'operator', state: 'stopped', state_since: now, created_at: now,
        last_trace_ts: now - 60_000, reason: null, imported_through: null, import_owed: null, marks_owed: [],
        ...fields,
      });
      row.execution = {
        ...row.execution, kind: 'independent', execution_owner_id: modelId,
        authority_owner_id: modelId, scope: null, native_binding: null, native_generation: 0,
        native_state: null, native_capabilities: null, owner_native_lifecycle_debt: null,
        owner_hard_stop_intent: null, reported_cwd: null,
      };
      row.capabilities = { coordinator: false, can_spawn: false, ...(fields.capabilities as object ?? {}) };
      registry[modelId] = row;
    };
    addRecord(landing.reporter, 'reporter', { capabilities: { coordinator: true } });
    addRecord(landing.writer, 'writer', { parent_id: landing.reporter, origin: 'tunel-spawned' });
    addRecord(landing.archivist, 'archivist', { harness: 'codex' });
    addRecord(landing.builder, 'builder', {});
    writeFileSync(registryPath, `${JSON.stringify(registry, null, 2)}\n`);

    // Native rows are materialized from their durable identity store at
    // start-up; a registry row alone would be an orphan the daemon refuses.
    const controlDir = path.join(traceDir, 'control');
    mkdirSync(controlDir, { recursive: true });
    const storePath = path.join(controlDir, 'native.json');
    const store = existsSync(storePath) ? jsonRecord(storePath) : { records: {} as Record<string, unknown> };
    const session = `fixture-${landing.reporter}`;
    for (const [agent, name] of [[`agent-explore-${suffix}`, 'explore-auth'], [`agent-review-${suffix}`, 'review-diff']] as const) {
      const modelId = nativeModelId(landing.reporter, session, agent);
      (store.records as Record<string, unknown>)[modelId] = {
        key: { execution_owner_id: landing.reporter, harness_session_id: session, native_agent_id: agent },
        parent_thread_id: session, display_name_hint: name, model_id: modelId, generation: 1,
        source_cursor: 0, scope: 'owner-unit', state: 'completed',
        capabilities: { direct_input: false, cooperative_cancel: false, context_usage: false,
          model_selection: false, compaction: false, file_root: false },
        tombstoned: false, created_at: now, updated_at: now,
      };
    }
    writeFileSync(storePath, `${JSON.stringify(store, null, 2)}\n`);
  });
  return landing;
}

/** The numbers this round is about, read off one screen. */
interface Measured {
  viewport: number;
  /** Lines the name occupies: distinct tops of its text's line boxes. */
  nameLines: number;
  /** The same quantity a second way, as a cross-check: the text's height
   *  over the computed line height. */
  nameHeightLines: number;
  /** Rows the visible toolbar buttons occupy, or 0 where none is drawn. */
  toolbarRows: number;
  /** Rows the count pills of the reporter's workspace occupy. */
  pillRows: number;
  /** Visible buttons in the toolbar: a row of one is no toolbar. */
  toolbarButtons: number;
  meta: string;
}

async function measure(page: Page, reporterId: string, toolbar: string): Promise<Measured> {
  return page.evaluate(({ id, toolbarSel }) => {
    const rowsOf = (nodes: Element[]) => new Set(nodes
      .filter((n) => getComputedStyle(n).display !== 'none' && n.getBoundingClientRect().width > 0)
      .map((n) => Math.round(n.getBoundingClientRect().top))).size;
    const name = document.querySelector(`[data-resident-open="${id}"]`);
    let nameLines = 0;
    let nameHeightLines = 0;
    if (name) {
      const range = document.createRange();
      range.selectNodeContents(name);
      nameLines = new Set(Array.from(range.getClientRects())
        .filter((r) => r.width > 0 && r.height > 0).map((r) => Math.round(r.top))).size;
      const style = getComputedStyle(name);
      const lineHeight = parseFloat(style.lineHeight) || parseFloat(style.fontSize) * 1.2;
      nameHeightLines = Math.round(range.getBoundingClientRect().height / lineHeight);
      range.detach();
    }
    // Found by its label rather than taken as "the first card": the sort must
    // not decide which pills are read. The id the server gives a workspace is not its
    // label, so the label is what is matched.
    const card = Array.from(document.querySelectorAll('[data-workspace]'))
      .find((c) => c.querySelector('.workspace-label')?.textContent === 'my_projects');
    const visible = Array.from(document.querySelectorAll(toolbarSel))
      .filter((n) => getComputedStyle(n).display !== 'none' && n.getBoundingClientRect().width > 0);
    return {
      viewport: document.documentElement.clientWidth,
      nameLines, nameHeightLines,
      toolbarRows: rowsOf(Array.from(document.querySelectorAll(toolbarSel))),
      toolbarButtons: visible.length,
      pillRows: rowsOf(Array.from(card?.querySelectorAll('[data-indicator]') ?? [])),
      meta: document.querySelector(`[data-resident-meta="${id}"]`)?.textContent ?? '',
    };
  }, { id: reporterId, toolbarSel: toolbar });
}

/** A small drawn choice over a transparent native input: the input is the
 *  whole target and the drawing at most 24px. Returned rather than asserted,
 *  so a story can name the width it was read at. */
async function smallChoice(page: Page, input: string, drawn: string): Promise<{ target: [number, number]; mark: [number, number] }> {
  return page.locator(input).first().evaluate((node, drawnSel) => {
    const t = node.getBoundingClientRect();
    const mark = (node.parentElement!.querySelector(drawnSel) as HTMLElement).getBoundingClientRect();
    return { target: [Math.round(t.width), Math.round(t.height)] as [number, number],
      mark: [Math.round(mark.width), Math.round(mark.height)] as [number, number] };
  }, drawn);
}

function expectSmallChoice(width: number, what: string, m: { target: [number, number]; mark: [number, number] }): void {
  expect.soft(Math.min(...m.target), `${width}px: ${what} is a ${m.target.join('x')} target`).toBeGreaterThanOrEqual(44);
  expect.soft(Math.max(...m.mark), `${width}px: ${what} draws a ${m.mark.join('x')} mark`).toBeLessThanOrEqual(24);
}

/** Every dismiss control on screen, as width x height. */
async function dismissBoxes(page: Page): Promise<[number, number][]> {
  return page.locator('[data-dismiss]').evaluateAll((nodes) => nodes
    .filter((n) => n.getBoundingClientRect().width > 0)
    .map((n) => [Math.round(n.getBoundingClientRect().width), Math.round(n.getBoundingClientRect().height)] as [number, number]));
}

/** Focus a control the way a keyboard does, press Space, and report whether
 *  it flipped and whether the drawn mark then shows a focus ring. The press
 *  is what puts the engine into keyboard modality, so `:focus-visible` is
 *  read after it. */
async function keyboardToggle(page: Page, input: string): Promise<{ before: boolean; after: boolean; ring: string }> {
  const locator = page.locator(input).first();
  const before = await locator.isChecked();
  await locator.focus();
  await page.keyboard.press('Space');
  await expect.poll(() => locator.isChecked()).toBe(!before);
  const ring = await locator.evaluate((node) => getComputedStyle(node.nextElementSibling!).outlineStyle);
  return { before, after: await locator.isChecked(), ring };
}

async function atWidth(screen: Screen, width: number): Promise<void> {
  await screen.resize(width, screen.page.viewportSize()!.height);
}

/** Each width's numbers, kept for the report printed at the end of a story. */
const readings: Record<string, unknown> = {};
function record(story: string, width: number, value: unknown): void {
  readings[`${story}@${width}`] = value;
}

runIf('edit mode keeps "reporter" on one line and the toolbar on one row, at four widths', async () => {
  await deviceStory('polish-edit-widths', async (stack, screen) => {
    for (const key of Object.keys(readings)) delete readings[key];
    const landing = await seedOperatorLanding(stack);
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${landing.tunel}"]`).waitFor();
    await page.locator(`[data-resident-open="${landing.reporter}"]`).waitFor();

    // The landing itself first, outside edit mode: the pills and the edge.
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      const m = await measure(page, landing.reporter, '[data-home-bulk] .bulk-removal-toolbar button');
      record('landing', width, { pillRows: m.pillRows });
      if (width >= 375) expect.soft(m.pillRows, `${width}px: the count pills share one row`).toBe(1);
      await screen.assertNoOverflow();
    }
    await atWidth(screen, 320);
    await screen.shot('landing-320', { fullPage: false });

    await page.locator('[data-edit-residents]').tap();
    await page.locator(`[data-bulk-select="${landing.reporter}"]`).waitFor();
    await page.locator(`[data-bulk-select="${landing.reporter}"]`).tap();
    await page.locator(`[data-bulk-select="${landing.archivist}"]`).tap();
    await expect.poll(() => page.locator(`[data-bulk-select="${landing.archivist}"]`).isChecked()).toBe(true);
    expect.soft(await page.locator('[data-forget-many]').innerText(), 'Remove counts the two ticked').toBe('Remove (2)');

    for (const width of WIDTHS) {
      await atWidth(screen, width);
      const m = await measure(page, landing.reporter, '[data-home-bulk] .bulk-removal-toolbar button');
      record('edit', width, m);
      expect(m.viewport).toBe(width);
      expect.soft(m.meta.startsWith('Claude Code · Coordinator · Stopped'), `${width}px: reporter's meta reads "${m.meta}"`).toBe(true);
      expect.soft(m.nameLines, `${width}px: "reporter" takes ${m.nameLines} lines`).toBe(1);
      expect.soft(m.toolbarRows, `${width}px: the toolbar's buttons take ${m.toolbarRows} rows`).toBe(1);
      expect.soft(m.toolbarButtons, `${width}px: the toolbar draws ${m.toolbarButtons} buttons`).toBeGreaterThanOrEqual(2);
      expectSmallChoice(width, 'the edit checkbox', await smallChoice(page, `[data-bulk-select="${landing.reporter}"]`, '.bulk-row-box'));
      await screen.assertNoOverflow();
      await screen.shot(`edit-${width}`, { fullPage: false });
    }

    // The box toggles from the keyboard and draws its focus ring.
    const toggled = await keyboardToggle(page, `[data-bulk-select="${landing.builder}"]`);
    record('edit-keyboard', 414, toggled);
    expect(toggled.ring, 'a keyboard-focused box draws a ring').toBe('solid');
    expect.soft(await page.locator('[data-forget-many]').innerText(), 'Remove counts the three ticked').toBe('Remove (3)');
    await page.locator('[data-bulk-done]').tap();
    await page.locator('[data-edit-residents]').waitFor();

    // The dismiss control, on the one red line a story can raise here for
    // real: a lit bell on a phone that cannot receive alerts (WebKit on Linux
    // has no PushManager).
    await page.locator(`[data-resident-row="${landing.tunel}"] [data-bell], [data-resident="${landing.tunel}"] [data-bell]`).first().tap();
    await page.locator('[data-alerts-blocked] [data-dismiss]').waitFor();
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      const boxes = await dismissBoxes(page);
      record('dismiss', width, boxes);
      expect(boxes.length).toBeGreaterThan(0);
      for (const [w, h] of boxes) {
        expect.soft(Math.min(w, h), `${width}px: a dismiss control is ${w}x${h}`).toBeGreaterThanOrEqual(44);
      }
      await screen.assertNoOverflow();
    }
    await atWidth(screen, 320);
    await screen.shot('alerts-dismiss-320', { fullPage: false });
    await page.locator('[data-alerts-blocked] [data-dismiss]').tap();
    await expect.poll(() => page.locator('[data-alerts-blocked]').count()).toBe(0);
    console.log(`polish-edit-widths readings: ${JSON.stringify(readings)}`);
  });
}, 300_000);

runIf('the launch form, a session and its Spawned toolbar fit at four widths', async () => {
  await deviceStory('polish-forms-widths', async (stack, screen) => {
    for (const key of Object.keys(readings)) delete readings[key];
    const landing = await seedOperatorLanding(stack);
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${landing.tunel}"]`).waitFor();

    // The launch form beside residents already in the folder.
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-dir="my_projects"] .rowhit').waitFor();
    await page.locator('[data-dir="my_projects"] .rowhit').tap();
    await page.locator('[data-occupied-warning]').waitFor();
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      const radios = await Promise.all(['claude-code', 'codex'].map((h) => smallChoice(page, `[data-harness="${h}"]`, 'i')));
      const coordinator = await smallChoice(page, '[data-coordinator]', '.bulk-row-box');
      record('launch', width, { radios, coordinator });
      radios.forEach((r, i) => expectSmallChoice(width, `harness radio ${i + 1}`, r));
      expectSmallChoice(width, 'the coordinator box', coordinator);
      await screen.assertNoOverflow();
    }
    await atWidth(screen, 320);
    await screen.shot('launch-320', { fullPage: false });
    const radio = await keyboardToggle(page, '[data-harness="codex"]');
    const box = await keyboardToggle(page, '[data-coordinator]');
    record('launch-keyboard', 320, { radio, box });
    expect(radio.after, 'Space picks a radio').toBe(true);
    expect(radio.ring, 'a keyboard-focused radio draws a ring').toBe('solid');
    expect(box.ring, 'a keyboard-focused box draws a ring').toBe('solid');
    await page.locator('[data-close-browser]').first().tap();
    await page.locator('[data-workspaces-shell]').waitFor();

    // A running session.
    await page.locator(`[data-resident-open="${landing.tunel}"]`).tap();
    await page.locator('[data-chat]').waitFor();
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      await screen.assertNoOverflow();
    }
    await screen.shot('session-414', { fullPage: false });
    await atWidth(screen, 320);
    await screen.shot('session-320', { fullPage: false });
    await page.locator('[data-back]').tap();
    await page.locator('[data-workspaces-shell]').waitFor();

    // The stopped coordinator's Spawned pane in edit mode: Done, Select all
    // and Remove in one toolbar, measured where it is tightest.
    await page.locator(`[data-resident-open="${landing.reporter}"]`).tap();
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator('[data-finished-children] button').tap();
    await page.locator('[data-spawned-child]').first().waitFor();
    await page.locator('[data-spawned-edit]').tap();
    await page.locator('[data-spawned-pane] [data-select-all]').waitFor();
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      const m = await measure(page, landing.reporter, '[data-spawned-pane] .bulk-removal-toolbar button');
      record('spawned-toolbar', width, { toolbarRows: m.toolbarRows, toolbarButtons: m.toolbarButtons });
      expect.soft(m.toolbarRows, `${width}px: the Spawned toolbar takes ${m.toolbarRows} rows`).toBe(1);
      expect.soft(m.toolbarButtons, `${width}px: the Spawned toolbar draws ${m.toolbarButtons} buttons`).toBeGreaterThanOrEqual(2);
      await screen.assertNoOverflow();
    }
    await atWidth(screen, 320);
    await screen.shot('spawned-edit-320', { fullPage: false });
    console.log(`polish-forms-widths readings: ${JSON.stringify(readings)}`);
  });
}, 300_000);
