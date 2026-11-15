// A resident's name, level with its grey line, in real WebKit at the two
// narrowest phone widths.
//
// Operator, verbatim: "sometimes, the name of Petunio (current resident)
// distortionates to read vertically. That shouldn't happen." and, about the
// first fix: "the Petunio solution is not aesthetically pleasing. Why doesn't
// the grey text stay at the same level as 'Petunio'. Also, the orphan 'you'
// looks ugly all alone."
//
// Three quantities, read off the engine's own layout: how many lines the name
// takes, how far the name's vertical centre is from the grey line's, and how
// many lines each part of the grey line is drawn on. The row is the one that
// complaint was about: a coordinator with a request waiting for the operator
// ("Claude Code · Coordinator · Running · waiting for you"), on a card of its
// own and on a card it shares with two others, with and without Edit open.
//
// `afterEach(teardownLiveDeviceStory)` is not optional; see `screen.ts`.
import { test, expect, afterEach } from 'vitest';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import type { Page } from 'playwright';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import type { Stack } from '../walkthrough/server.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

const WIDTHS = [320, 390] as const;

function jsonRecord(pathname: string): Record<string, any> {
  return JSON.parse(readFileSync(pathname, 'utf8')) as Record<string, any>;
}

interface Seeded { landing: string; shared: string }

/** Two coordinators with a request waiting: `Petunio` alone in its folder (so
 *  its row is on the landing itself) and `Petunia` beside a stopped sibling
 *  and a second (three in a folder, all listed on the landing). The request is written where the control
 *  plane keeps its durable ones, so the activity map reports it waiting. */
async function seedPetunios(stack: Stack, names = { landing: 'Petunio', shared: 'Petunia' }): Promise<Seeded> {
  const landing = await stack.startResident('tunel');
  const shared = await stack.startResident('my_projects');
  const registryFile = path.join(stack.dir, 'residents.json');
  await expect.poll(() => jsonRecord(registryFile)[shared]?.session_id, { timeout: 30_000 }).toBeTruthy();
  await expect.poll(() => jsonRecord(registryFile)[landing]?.session_id, { timeout: 30_000 }).toBeTruthy();
  const now = Date.now();
  await stack.withControlPlaneStopped(({ registryPath }) => {
    const registry = jsonRecord(registryPath);
    const owner = registry[shared];
    for (const [suffix, name] of [['a', 'SMT'], ['b', 'Sage']] as const) {
      const sibling = `sibling-${suffix}-${shared.slice(-8)}`;
      const copy = JSON.parse(JSON.stringify(owner)) as Record<string, any>;
      Object.assign(copy, {
        model_id: sibling, unit: `resident-${sibling}.service`, session_id: `fixture-${sibling}`,
        name, parent_id: null, origin: 'operator', state: 'stopped', state_since: now,
        created_at: now, last_trace_ts: now - 60_000, reason: null, imported_through: null,
        import_owed: null, marks_owed: [],
      });
      copy.execution = {
        ...copy.execution, kind: 'independent', execution_owner_id: sibling, authority_owner_id: sibling,
        scope: null, native_binding: null, native_generation: 0, native_state: null,
        native_capabilities: null, owner_native_lifecycle_debt: null, owner_hard_stop_intent: null,
        reported_cwd: null,
      };
      registry[sibling] = copy;
    }
    registry[landing].name = names.landing;
    registry[landing].capabilities = { ...registry[landing].capabilities, coordinator: true };
    registry[shared].name = names.shared;
    registry[shared].capabilities = { ...registry[shared].capabilities, coordinator: true };
    writeFileSync(registryPath, `${JSON.stringify(registry, null, 2)}\n`);
    const approvals = `${registryPath}.approvals`;
    const records = existsSync(approvals) ? JSON.parse(readFileSync(approvals, 'utf8')) as unknown[] : [];
    for (const id of [landing, shared]) {
      // Mirrors the control plane's durable `PendingRecord`
      // (`crates/tunel-cp/src/pending.rs`) holding an `ApprovalRequest` with a
      // `Permission` card (`approval.rs`); `target_kind` is left to its default.
      records.push({
        model_id: id, request_id: `req-${id}`, asked_at: now,
        request: {
          request_id: `req-${id}`, tool_use_id: 't1', tool_name: 'Bash', display_name: 'Bash',
          description: 'Say hi', reason: 'rule', card: { card: 'permission', input: { command: 'echo hi' } },
          suggestions: [], input: { command: 'echo hi' },
        },
      });
    }
    writeFileSync(approvals, `${JSON.stringify(records, null, 2)}\n`);
  });
  return { landing, shared };
}

interface Reading {
  viewport: number;
  meta: string;
  nameLines: number;
  nameWidth: number;
  /** Name's and grey line's vertical centres, the name's read off its text. */
  nameMid: number;
  metaMid: number;
  nameBottom: number;
  nameHeight: number;
  metaTop: number;
  /** Left edge of the name's text and of the grey line's first part. */
  nameLeft: number;
  metaLeft: number;
  /** The most lines any one part of the grey line is drawn on, and the count of parts. */
  partLines: number;
  parts: number;
}

async function read(page: Page, id: string): Promise<Reading> {
  return page.evaluate((rid) => {
    const lines = (node: Element): number => {
      const range = document.createRange();
      range.selectNodeContents(node);
      const tops = new Set(Array.from(range.getClientRects())
        .filter((r) => r.width > 0 && r.height > 0).map((r) => Math.round(r.top)));
      range.detach();
      return tops.size;
    };
    const name = document.querySelector(`[data-resident-open="${rid}"]`)!;
    const meta = name.parentElement!.querySelector('.resident-meta')!;
    const range = document.createRange();
    range.selectNodeContents(name);
    const text = range.getBoundingClientRect();
    range.detach();
    const nb = name.getBoundingClientRect();
    const mb = meta.getBoundingClientRect();
    const parts = Array.from(meta.querySelectorAll('.meta-part'));
    return {
      viewport: document.documentElement.clientWidth,
      meta: meta.textContent ?? '',
      nameLines: lines(name), nameWidth: Math.round(nb.width),
      nameMid: (text.top + text.bottom) / 2, metaMid: (mb.top + mb.bottom) / 2,
      nameBottom: nb.bottom, nameHeight: nb.height, metaTop: mb.top,
      nameLeft: text.left, metaLeft: Math.min(...parts.map((p) => p.getBoundingClientRect().left)),
      partLines: Math.max(0, ...parts.map(lines)), parts: parts.length,
    };
  }, id);
}

function expectLevel(where: string, width: number, m: Reading, editing: boolean): void {
  const at = `${where} at ${width}px`;
  expect.soft(m.meta, `${at}: the grey line reads`).toContain('Coordinator · Running · waiting for you');
  // Edit mode adds a part of its own to the end of the line.
  expect.soft(m.parts, `${at}: parts of the grey line`).toBeGreaterThanOrEqual(4);
  expect.soft(m.nameLines, `${at}: the name takes ${m.nameLines} lines in ${m.nameWidth}px`).toBe(1);
  expect.soft(m.partLines, `${at}: a part of the grey line is split over ${m.partLines} lines`).toBe(1);
  if (editing) {
    expect.soft(m.nameBottom, `${at}: the name ends at ${m.nameBottom}, the grey line starts at ${m.metaTop}`)
      .toBeLessThanOrEqual(m.metaTop + 0.5);
    // Plain text with no 44px box of its own, and the grey line under it flush
    // left, so the pair reads as a title over a caption.
    expect.soft(m.nameHeight, `${at}: the name's box is ${m.nameHeight}px tall`).toBeLessThan(30);
    expect.soft(Math.abs(m.nameLeft - m.metaLeft), `${at}: name starts at ${m.nameLeft}, grey line at ${m.metaLeft}`).toBeLessThanOrEqual(1);
  } else {
    expect.soft(Math.abs(m.nameMid - m.metaMid), `${at}: name centre ${m.nameMid}, grey line centre ${m.metaMid}`)
      .toBeLessThanOrEqual(4);
  }
}

async function atWidth(screen: Screen, width: number): Promise<void> {
  await screen.resize(width, screen.page.viewportSize()!.height);
}

runIf('a resident waiting for you keeps its name level with its grey line, on its own card and on a shared one', async () => {
  await deviceStory('name-level-with-meta', async (stack, screen) => {
    const seeded = await seedPetunios(stack);
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${seeded.landing}"]`).waitFor();
    await expect.poll(async () => (await read(page, seeded.landing)).meta, { timeout: 30_000 })
      .toContain('waiting for you');

    for (const width of WIDTHS) {
      await atWidth(screen, width);
      expectLevel('landing', width, await read(page, seeded.landing), false);
      await screen.assertNoOverflow();
      await screen.shot(`landing-${width}`, { fullPage: false });
    }

    await page.locator('[data-edit-residents]').tap();
    await page.locator(`[data-bulk-select="${seeded.landing}"]`).waitFor();
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      expectLevel('landing in Edit', width, await read(page, seeded.landing), true);
      await screen.assertNoOverflow();
      await screen.shot(`landing-edit-${width}`, { fullPage: false });
    }
    await page.locator('[data-bulk-done]').tap();
    await page.locator('[data-edit-residents]').waitFor();

    // The three-resident card lists its residents on the landing itself.
    await page.locator(`[data-resident-open="${seeded.shared}"]`).waitFor();
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      expectLevel('shared', width, await read(page, seeded.shared), false);
      await screen.assertNoOverflow();
      await screen.shot(`shared-${width}`, { fullPage: false });
    }
    await page.locator('[data-edit-residents]').tap();
    await page.locator(`[data-bulk-select="${seeded.shared}"]`).waitFor();
    for (const width of WIDTHS) {
      await atWidth(screen, width);
      expectLevel('shared in Edit', width, await read(page, seeded.shared), true);
      await screen.assertNoOverflow();
      await screen.shot(`shared-edit-${width}`, { fullPage: false });
    }
  });
}, 300_000);

// A long single-word name has no space to break at. It may break inside the
// word, but its text must stay in its own box, clear of the grey line and the
// screen's edge, and no part of the grey line may leave the line's box.
const LONG_NAME = 'reporteragentintegrationtestxyz';

async function longNameReading(page: Page, id: string): Promise<{ over: number; past: number; overlap: boolean; partsOut: number; scrollWidth: number; viewport: number }> {
  return page.evaluate((rid) => {
    const name = document.querySelector(`[data-resident-open="${rid}"]`)!;
    const meta = name.parentElement!.querySelector('.resident-meta')!;
    const range = document.createRange();
    range.selectNodeContents(name);
    const text = range.getBoundingClientRect();
    range.detach();
    const box = name.getBoundingClientRect();
    const m = meta.getBoundingClientRect();
    const partsOut = Array.from(meta.querySelectorAll('.meta-part')).filter((p) => {
      const r = p.getBoundingClientRect();
      return r.right > m.right + 0.5 || r.left < m.left - 0.5;
    }).length;
    return {
      over: Math.round(text.right - box.right), past: Math.round(text.right - document.documentElement.clientWidth),
      overlap: text.right > m.left + 0.5 && text.bottom > m.top && text.top < m.bottom,
      partsOut, scrollWidth: document.documentElement.scrollWidth, viewport: document.documentElement.clientWidth,
    };
  }, id);
}

runIf('a long unbroken name stays in its box on its own card and on a shared one, in and out of Edit', async () => {
  await deviceStory('long-name-in-box', async (stack, screen) => {
    const seeded = await seedPetunios(stack, { landing: LONG_NAME, shared: `${LONG_NAME}b` });
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${seeded.landing}"]`).waitFor();
    await expect.poll(async () => (await read(page, seeded.landing)).meta, { timeout: 30_000 }).toContain('waiting for you');
    const check = async (where: string, id: string, editing: boolean): Promise<void> => {
      for (const width of WIDTHS) {
        await atWidth(screen, width);
        const m = await longNameReading(page, id);
        const at = `${where} at ${width}px`;
        expect.soft(m.over, `${at}: the name's text is ${m.over}px past its box`).toBeLessThanOrEqual(0);
        expect.soft(m.past, `${at}: the name's text is ${m.past}px past the screen`).toBeLessThanOrEqual(0);
        if (!editing) expect.soft(m.overlap, `${at}: the name's text overlaps the grey line`).toBe(false);
        expect.soft(m.partsOut, `${at}: parts of the grey line outside its box`).toBe(0);
        expect.soft(m.scrollWidth, `${at}: the page scrolls sideways`).toBeLessThanOrEqual(m.viewport);
        await screen.assertNoOverflow();
        await screen.shot(`${where.replace(/ /g, '-')}-${width}`, { fullPage: false });
      }
    };
    await check('long landing', seeded.landing, false);
    await page.locator('[data-edit-residents]').tap();
    await page.locator(`[data-bulk-select="${seeded.landing}"]`).waitFor();
    await check('long landing edit', seeded.landing, true);
    await page.locator('[data-bulk-done]').tap();
    await page.locator('[data-edit-residents]').waitFor();
    // The three-resident card lists its residents on the landing itself.
    await page.locator(`[data-resident-open="${seeded.shared}"]`).waitFor();
    await check('long shared', seeded.shared, false);
    await page.locator('[data-edit-residents]').tap();
    await page.locator(`[data-bulk-select="${seeded.shared}"]`).waitFor();
    await check('long shared edit', seeded.shared, true);
  });
}, 300_000);
