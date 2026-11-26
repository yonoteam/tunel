// This WebKit story checks nested removal of stopped residents, checkbox
// geometry, the squared launch button, launch beyond the autonomous quota,
// Spawned ordering and status dots, and placement of a parent reply in the
// child’s pane.
//
// Removal and launch use real daemons and residents, signed `forget_many`, and
// the control plane’s stored per-id answers. The peer-turn receipt is a typed
// fixture appended to the child channel while the control plane is stopped.
// The Rust `claude_peer_turns` test checks routing from a real 2.1.296
// transcript. This story checks only how the receipt is rendered.
import { test, expect, afterEach } from 'vitest';
import { createHash } from 'node:crypto';
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import type { Stack } from '../walkthrough/server.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

/** Size the fixture from the autonomous quota so operator launches remain
 * tested beyond it after quota changes. */
const AUTONOMOUS_QUOTA = (JSON.parse(readFileSync(
  new URL('../../../crates/tunel-cp/tests/constants.json', import.meta.url), 'utf8')) as Record<string, unknown>)
  .max_global_running_residents as number;
if (!Number.isSafeInteger(AUTONOMOUS_QUOTA)) throw new Error('autonomous quota could not be read');
const PEER_REPLY = 'Routed peer reply fixture: counted to one.';
const PEER_MESSAGE = 'counted to 1';

function jsonRecord(pathname: string): Record<string, any> {
  return JSON.parse(readFileSync(pathname, 'utf8')) as Record<string, any>;
}

function channelFile(traceDir: string, channel: string): string {
  const safe = [...Buffer.from(channel, 'utf8')].map((byte) =>
    (byte >= 65 && byte <= 90) || (byte >= 97 && byte <= 122) || (byte >= 48 && byte <= 57)
      || byte === 45 || byte === 95 ? String.fromCharCode(byte) : `%${byte.toString(16).toUpperCase().padStart(2, '0')}`,
  ).join('');
  return path.join(traceDir, `${safe}.jsonl`);
}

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

function appendFrames(traceDir: string, items: { channel: string; type: string; body: unknown }[], now: number): void {
  const nextSeq = new Map<string, number>();
  for (const item of items) {
    const file = channelFile(traceDir, item.channel);
    if (!nextSeq.has(item.channel)) {
      const prior = existsSync(file) ? readFileSync(file, 'utf8') : '';
      const last = prior.split('\n').filter((line) => line.trim()).reduce((max, line) => {
        try { return Math.max(max, Number((JSON.parse(line) as { seq?: number }).seq ?? 0)); }
        catch { return max; }
      }, 0);
      nextSeq.set(item.channel, last);
    }
    const seq = nextSeq.get(item.channel)! + 1;
    nextSeq.set(item.channel, seq);
    appendFileSync(file, `${JSON.stringify({
      v: 2, channel: item.channel,
      ...(item.channel.startsWith('trace/') ? { model_id: item.channel.slice('trace/'.length) } : {}),
      seq, ts: now + seq, type: item.type, content_type: 'application/json', body: item.body,
    })}\n`);
  }
}

interface Seeded {
  rootA: string; rootAKid: string; rootAGrandkid: string; rootADetached: string;
  rootB: string; rootBHeld: string; rootC: string;
  natActive: string; natDone: string; natUnknown: string; detached: string[];
  kidRecent: string; kidOlder: string;
  dirs: Record<string, string>;
}

/** Seed durable state for the real control plane to serve: stopped roots with
 * finished and `handed-off` descendants, more detached native rows than the
 * autonomous quota, and a native child containing its parent’s reply. */
async function seedLandingFixture(stack: Stack, ownerId: string): Promise<Seeded> {
  const suffix = ownerId.slice(-8);
  const id = (name: string) => `corr-${name}-${suffix}`;
  const seeded: Seeded = {
    rootA: id('root-a'), rootAKid: id('root-a-kid'), rootAGrandkid: id('root-a-grandkid'), rootADetached: '',
    rootB: id('root-b'), rootBHeld: id('root-b-held'), rootC: id('root-c'),
    natActive: '', natDone: '', natUnknown: '', detached: [],
    kidRecent: id('kid-recent'), kidOlder: id('kid-older'), dirs: {},
  };
  const now = Date.now();
  const nativeStates: Record<string, { agent: string; state: string; owner: string; session: string; name: string }> = {};

  await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
    const registry = jsonRecord(registryPath);
    const owner = registry[ownerId];
    if (!owner) throw new Error(`fixture owner ${ownerId} was absent from the durable registry`);
    if (typeof owner.session_id !== 'string' || owner.session_id.length === 0) {
      throw new Error(`fixture owner ${ownerId} had not registered a resumable harness session`);
    }
    const ownerSession: string = owner.session_id;
    const independent = (modelId: string, name: string, dir: string, state: string, parent: string | null, lastTrace: number) => {
      const row = JSON.parse(JSON.stringify(owner)) as Record<string, any>;
      Object.assign(row, {
        model_id: modelId, unit: `resident-${modelId}.service`, session_id: `fixture-${modelId}`,
        name, dir, mandate_path: path.join(dir, 'agents', 'mandate.md'), parent_id: parent,
        origin: parent ? 'tunel-spawned' : 'operator', state, state_since: now, created_at: now,
        last_trace_ts: lastTrace, reason: null, imported_through: null, import_owed: null, marks_owed: [],
      });
      row.execution = {
        ...row.execution, kind: 'independent', execution_owner_id: modelId,
        authority_owner_id: modelId, scope: null, native_binding: null, native_generation: 0,
        native_state: null, native_capabilities: null, owner_native_lifecycle_debt: null,
        owner_hard_stop_intent: null, reported_cwd: null,
      };
      row.capabilities = { coordinator: false, can_spawn: false };
      mkdirSync(dir, { recursive: true });
      writeFileSync(path.join(dir, 'sentinel.txt'), 'workspace stays\n');
      seeded.dirs[modelId] = dir;
      registry[modelId] = row;
      return row;
    };
    const work = path.join(stack.dir, 'work');
    independent(seeded.rootA, 'Finished root A', path.join(work, 'root-a'), 'stopped', null, now - 10_000);
    independent(seeded.rootAKid, 'Finished child of A', path.join(work, 'root-a', 'kid'), 'stopped', seeded.rootA, now - 9_000);
    independent(seeded.rootAGrandkid, 'Finished grandchild of A', path.join(work, 'root-a', 'kid', 'grandkid'), 'stopped', seeded.rootAKid, now - 8_000);
    independent(seeded.rootB, 'Root B with a held child', path.join(work, 'root-b'), 'stopped', null, now - 7_000);
    independent(seeded.rootBHeld, 'Child of B at a keyboard', path.join(work, 'root-b', 'held'), 'handed-off', seeded.rootB, now - 6_000);
    independent(seeded.rootC, 'Finished root C', path.join(work, 'root-c'), 'stopped', null, now - 5_000);
    independent(seeded.kidRecent, 'Recent independent child', path.join(work, 'alpha', 'recent'), 'stopped', ownerId, now - 60_000);
    independent(seeded.kidOlder, 'Older independent child', path.join(work, 'alpha', 'older'), 'stopped', ownerId, now - 3_600_000);
    writeFileSync(registryPath, `${JSON.stringify(registry, null, 2)}\n`);

    // Startup materializes native rows from the durable identity store. A
    // registry-only row lacks a binding and is refused by reconciliation.
    const controlDir = path.join(traceDir, 'control');
    mkdirSync(controlDir, { recursive: true });
    const nativeStorePath = path.join(controlDir, 'native.json');
    const nativeStore = existsSync(nativeStorePath) ? jsonRecord(nativeStorePath) : { records: {} as Record<string, unknown> };
    const records = nativeStore.records as Record<string, unknown>;
    const native = (agent: string, ownerOf: string, session: string, state: string, name: string): string => {
      const modelId = nativeModelId(ownerOf, session, agent);
      records[modelId] = {
        key: { execution_owner_id: ownerOf, harness_session_id: session, native_agent_id: agent },
        parent_thread_id: session, display_name_hint: name, model_id: modelId, generation: 1,
        source_cursor: 0, scope: 'owner-unit', state,
        capabilities: { direct_input: false, cooperative_cancel: false, context_usage: false,
          model_selection: false, compaction: false, file_root: false },
        tombstoned: false, created_at: now, updated_at: now,
      };
      nativeStates[modelId] = { agent, state, owner: ownerOf, session, name };
      return modelId;
    };
    seeded.rootADetached = native(`agent-a-detached-${suffix}`, seeded.rootA, `fixture-${seeded.rootA}`, 'detached', 'Detached task of A');
    seeded.natActive = native(`agent-active-${suffix}`, ownerId, ownerSession, 'running', 'Live native task');
    seeded.natDone = native(`agent-done-${suffix}`, ownerId, ownerSession, 'completed', 'Finished native task');
    seeded.natUnknown = native(`agent-unknown-${suffix}`, ownerId, ownerSession, 'unknown', 'Native task of unknown status');
    for (let index = 0; index < AUTONOMOUS_QUOTA + 1; index += 1) {
      seeded.detached.push(native(`agent-detached-${String(index).padStart(2, '0')}-${suffix}`, ownerId, ownerSession, 'detached',
        `Detached native task ${index + 1}`));
    }
    writeFileSync(nativeStorePath, `${JSON.stringify(nativeStore, null, 2)}\n`);

    // The Rust `claude_peer_turns.rs` test checks that a real 2.1.296 transcript
    // produces this typed receipt on the child channel.
    const agentDone = nativeStates[seeded.natDone]!.agent;
    const notice = {
      parentUuid: 'owner-before', isSidechain: false, type: 'user', isMeta: true, uuid: 'meta-1',
      timestamp: '2026-10-12T04:07:50.783Z', sessionId: ownerSession, version: '2.1.296',
      message: { role: 'user', content: `Another Claude session sent a message:\n<agent-message from="${agentDone}">\n${PEER_MESSAGE}\n</agent-message>\n\nThat "other Claude session" is an agent working inside this same session — a subagent or teammate spawned on your user's behalf.` },
      origin: { kind: 'peer', from: agentDone, senderTaskId: agentDone, name: 'general-purpose', body: PEER_MESSAGE },
      promptSource: 'system', turnOrigin: 'peer',
    };
    const item = {
      parentUuid: 'meta-1', isSidechain: false, type: 'assistant', uuid: 'owner-reply-1',
      timestamp: '2026-10-12T04:07:52.005Z', sessionId: ownerSession, version: '2.1.296', requestId: 'req_fixture',
      message: { id: 'msg_fixture', type: 'message', role: 'assistant', model: 'claude-opus-5',
        content: [{ type: 'text', text: PEER_REPLY }], stop_reason: 'end_turn' },
    };
    const eventId = JSON.stringify([ownerSession, agentDone, 'native/claude-peer-turn', null, 'owner-reply-1']);
    appendFrames(traceDir, [
      ...Array.from({ length: 60 }, (_, index) => ({ channel: `trace/${ownerId}`, type: 'trace', body: {
        type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: `Parent history ${index}. A long conversation needs a real scroll position to restore.` }] },
      } })),
      { channel: `trace/${ownerId}`, type: 'trace', body: { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'Parent-only trace marker.' }] } } },
      { channel: `trace/${seeded.natDone}`, type: 'trace', body: {
        event_id: JSON.stringify([ownerSession, agentDone, eventId]), folds_fallback: false, diagnostic: null,
        raw: { method: 'native/claude-peer-turn', params: {
          sessionId: ownerSession, agentId: agentDone, noticeUuid: 'meta-1', notice, item,
        } },
      } },
    ], now);
  });

  // Materialization does not supply source activity timestamps. Set each native
  // row’s `last_trace_ts` after startup so Spawned sorts distinct source times.
  await stack.withControlPlaneStopped(({ registryPath }) => {
    const registry = jsonRecord(registryPath);
    const stamp = (modelId: string, ts: number) => {
      const row = registry[modelId];
      if (!row) throw new Error(`native row ${modelId} was not materialized by the control plane`);
      row.last_trace_ts = ts;
    };
    stamp(seeded.natActive, now - 1_000);
    stamp(seeded.natDone, now - 120_000);
    stamp(seeded.natUnknown, now - 7_200_000);
    seeded.detached.forEach((modelId, index) => stamp(modelId, now - 86_400_000 - index * 1_000));
    stamp(seeded.rootADetached, now - 8_500);
    writeFileSync(registryPath, `${JSON.stringify(registry, null, 2)}\n`);
  });
  return seeded;
}

async function launchIntoAlpha(screen: Screen, name: string): Promise<string> {
  const page = screen.page;
  await page.locator('[data-new-resident]').tap();
  await page.locator('[data-dir="alpha"] .rowhit').waitFor();
  await page.locator('[data-dir="alpha"] .rowhit').tap();
  await page.locator('[data-occupied-warning]').waitFor();
  await page.locator('[data-resident-name]').fill(name);
  await page.locator('[data-harness="claude-code"]').tap();
  await page.locator('[data-launch-here]').tap();
  await page.locator('[data-chat]').waitFor({ timeout: 60_000 });
  const id = await page.locator('[data-session]').first().getAttribute('data-session');
  if (!id) throw new Error('the newly launched session has no server-assigned id');
  return id;
}

/** The function computes WCAG relative luminance to check status-dot contrast
 * against the card background. */
function luminance(rgb: string): number {
  const parts = rgb.match(/[\d.]+/g)?.slice(0, 3).map(Number) ?? [0, 0, 0];
  const channel = (value: number) => {
    const c = value / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  const [r, g, b] = parts.map(channel) as [number, number, number];
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function contrast(a: string, b: string): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

/** Two frames start scheme transitions. Waiting for finite animations to finish
 * prevents screenshots and color reads from capturing intermediate
 * backgrounds. */
async function settle(screen: Screen): Promise<void> {
  await screen.page.evaluate(async () => {
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    await Promise.all(document.getAnimations()
      .filter((a) => a.effect?.getComputedTiming().endTime !== Infinity)
      .map((a) => a.finished.catch(() => undefined)));
  });
}

runIf('Landing correction: real boxes, nested removal, squared +, status dots, routed peer turns', async () => {
  await deviceStory('landing-correction', async (stack, screen) => {
    const ownerId = await stack.startResident('alpha');
    await expect.poll(() => jsonRecord(path.join(stack.dir, 'residents.json'))[ownerId]?.session_id,
      { timeout: 30_000 }).toBeTruthy();
    const seeded = await seedLandingFixture(stack, ownerId);
    await screen.open();
    const page = screen.page;
    // Observe only `forget_many` inputs to signing. Preserve the real signature
    // and transport so the server must verify and execute the command. Retain no
    // key or unrelated payload.
    await page.evaluate(() => {
      const encode = TextEncoder.prototype.encode;
      (window as any).__removalPayloads = [];
      TextEncoder.prototype.encode = function (text?: string) {
        try {
          const payload = JSON.parse(text ?? '');
          if (payload.action === 'forget_many') (window as any).__removalPayloads.push(payload);
        } catch { /* Most encoded strings are not signed JSON. */ }
        return encode.call(this, text);
      };
    });
    await page.locator(`[data-resident-open="${seeded.rootA}"]`).waitFor();

    // The new-resident plus button must be square with limited corner rounding.
    // Measure the launch button’s 44×44 size, stylesheet-owned 8px corner and
    // alignment in both color schemes.
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme });
      await settle(screen);
      const plus = await page.evaluate(() => {
        const node = document.querySelector('[data-new-resident]')!;
        const r = node.getBoundingClientRect();
        const card = document.querySelector('[data-workspace]')!.getBoundingClientRect();
        const style = getComputedStyle(node);
        return { width: r.width, height: r.height, right: r.right, bottom: r.bottom, cardRight: card.right, cardTop: card.top,
          radius: style.borderRadius, inline: node.getAttribute('style'), name: node.getAttribute('aria-label'),
          spawnedRows: document.querySelectorAll('[data-resident-child], [data-resident-tree]').length };
      });
      expect.soft(plus.width, `${colorScheme}: + is 44 wide`).toBe(44);
      expect.soft(plus.height, `${colorScheme}: + is 44 tall`).toBe(44);
      expect.soft(plus.radius, `${colorScheme}: + has an 8px corner`).toBe('8px');
      expect.soft(plus.inline, `${colorScheme}: geometry is not inline`).toBeNull();
      expect.soft(plus.name).toBe('New resident');
      expect.soft(plus.right, `${colorScheme}: + keeps the right card gutter`).toBeCloseTo(plus.cardRight, 0);
      expect.soft(plus.bottom, `${colorScheme}: + stays above the cards`).toBeLessThanOrEqual(plus.cardTop);
      expect.soft(plus.spawnedRows, `${colorScheme}: the compact landing exposes no spawned rows`).toBe(0);
      await screen.shot(`landing-${colorScheme}`, { fullPage: false });
    }

    // Use checkboxes to select stopped residents for removal, including all at once.
    // List descendants in Spawned rather than on the landing.
    // Selecting a stopped root includes its subtree in one request while the
    // landing lists only the root and removal count. Descendants remain accessible
    // through Spawned.
    await page.locator('[data-edit-residents]').tap();
    await page.locator('[data-bulk-done]').waitFor();
    expect(await page.locator('[data-bulk-done]').count(), 'one Done').toBe(1);
    expect(await page.locator('[data-edit-residents]').count(), 'Edit became Done in place').toBe(0);
    expect(await page.locator('.workspaces-top-actions [data-bulk-done]').count(), 'Done in the top-right cluster').toBe(1);
    expect(await page.locator('[data-home-bulk]').count(), 'one selection toolbar').toBe(1);
    await page.locator(`[data-bulk-select="${seeded.rootA}"]`).waitFor();
    expect(await page.locator('[data-resident-tree], [data-resident-child]').count(), 'the landing lists no subtree').toBe(0);
    for (const id of [seeded.rootAKid, seeded.rootAGrandkid, seeded.rootADetached]) {
      expect(await page.locator(`[data-bulk-select="${id}"]`).count(), `${id} has no box of its own on the landing`).toBe(0);
    }
    expect(await page.locator(`[data-resident-meta="${seeded.rootA}"]`).innerText(), 'the root says how many go with it')
      .toMatch(/ · removes 3 sub‑agents too$/);

    const boxA = page.locator(`[data-bulk-select="${seeded.rootA}"]`);
    const geometry = await boxA.evaluate((input) => {
      const label = input.closest('label')!;
      const box = label.querySelector('.bulk-row-box')!;
      const l = label.getBoundingClientRect();
      const b = box.getBoundingClientRect();
      return { labelW: l.width, labelH: l.height, boxW: b.width, boxH: b.height, type: (input as HTMLInputElement).type,
        role: input.getAttribute('role'), text: label.textContent?.trim(), name: input.getAttribute('aria-label'),
        before: getComputedStyle(box).backgroundColor };
    });
    expect.soft(geometry.labelW, 'the tappable square is 44 wide').toBeGreaterThanOrEqual(44);
    expect.soft(geometry.labelH, 'the tappable square is 44 tall').toBeGreaterThanOrEqual(44);
    expect.soft(geometry.boxW, 'the visible box is a clean square').toBe(24);
    expect.soft(geometry.boxH).toBe(24);
    expect.soft(geometry.type).toBe('checkbox');
    expect.soft(geometry.role).toBeNull();
    expect.soft(geometry.text, 'no Select/Selected words').toBe('');
    expect.soft(geometry.name, 'named for the resident').toBe('Finished root A');
    expect(await page.getByText(/^Select(ed)?$/).count(), 'no visible Select/Selected text anywhere').toBe(0);

    await boxA.tap();
    await expect.poll(() => boxA.isChecked()).toBe(true);
    const after = await boxA.evaluate((input) => getComputedStyle(input.closest('label')!.querySelector('.bulk-row-box')!).backgroundColor);
    expect(after, 'a ticked box is drawn differently').not.toBe(geometry.before);
    const blocked = page.locator(`[data-bulk-select="${seeded.rootB}"]`);
    expect(await blocked.isDisabled(), 'a root with a held child is disabled').toBe(true);
    // The hidden descendant has no landing row, so the visible refusal must name
    // it and describe the disabled root checkbox.
    const reason = await blocked.evaluate((input) => {
      const line = document.getElementById(input.getAttribute('aria-describedby') ?? '');
      return { text: line?.textContent ?? '', height: line?.getBoundingClientRect().height ?? 0, hidden: line?.classList.contains('vh') };
    });
    expect(reason.text).toMatch(/^Can’t remove: “Child of B at a keyboard” .*keyboard/);
    expect(reason.height, 'the reason is on screen').toBeGreaterThan(0);
    expect(reason.hidden, 'the reason is not visually hidden').toBe(false);
    await page.locator(`[data-bulk-select="${seeded.rootC}"]`).tap();
    // The Remove count tracks selected roots, excluding descendants included in
    // their requests.
    await expect.poll(() => page.locator('[data-forget-many]').innerText()).toBe('Remove (2)');
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme });
      await settle(screen);
      await screen.shot(`landing-editing-${colorScheme}`, { fullPage: false });
    }
    await page.emulateMedia({ colorScheme: 'light' });
    // Unticking changes the root count. The signed request later checks inclusion
    // of its subtree.
    await boxA.tap();
    await expect.poll(() => page.locator('[data-forget-many]').innerText()).toBe('Remove (1)');
    await boxA.tap();
    await expect.poll(() => page.locator('[data-forget-many]').innerText()).toBe('Remove (2)');
    // Keyboard activation must survive the keyed rerender and preserve a visible
    // focus indicator.
    await boxA.focus();
    await page.keyboard.press('Space');
    await expect.poll(() => boxA.isChecked()).toBe(false);
    await page.keyboard.press('Space');
    await expect.poll(() => boxA.isChecked()).toBe(true);
    expect(await boxA.evaluate((input) => getComputedStyle(input.nextElementSibling!).outlineStyle)).toBe('solid');

    await page.locator('[data-forget-many]').tap();
    await page.locator('[data-bulk-confirmation]').waitFor();
    expect(await page.locator('[data-bulk-confirmation] p').allInnerTexts()).toEqual(['Remove 2 residents?']);
    await screen.shot('landing-confirmation', { fullPage: false });
    await page.locator('[data-bulk-confirm-send]').tap();
    // Confirmation exits Edit immediately. Full success removes the rows without
    // displaying a status line.
    await page.locator('[data-edit-residents]').waitFor({ timeout: 5_000 });
    expect(await page.locator('[data-bulk-select]').count(), 'edit mode closed on confirm').toBe(0);
    await expect.poll(() => page.locator(`[data-resident="${seeded.rootA}"]`).count(), { timeout: 25_000 }).toBe(0);
    // Check stored per-id answers against every signed id: all five must be
    // forgotten explicitly, without an implicit cascade.
    const expectedIds = [seeded.rootA, seeded.rootAKid, seeded.rootAGrandkid, seeded.rootADetached, seeded.rootC];
    const signed = await page.evaluate(() => (window as any).__removalPayloads as { model_ids: string[] }[]);
    expect(signed).toHaveLength(1);
    expect([...signed[0]!.model_ids].sort()).toEqual([...expectedIds].sort());
    const ack = readFileSync(channelFile(path.join(stack.dir, 'traces'), 'control'), 'utf8').split('\n')
      .filter((line) => line.trim()).map((line) => JSON.parse(line) as { type: string; body?: { results?: { model_id: string; result: string }[] } })
      .filter((frame) => frame.type === 'forget_many_ack').at(-1);
    expect(ack, 'the signed forget_many was answered').toBeDefined();
    const results = ack!.body!.results!;
    expect(results.map((r) => r.model_id).sort()).toEqual([...expectedIds].sort());
    expect(results.every((r) => r.result === 'forgotten'), JSON.stringify(results)).toBe(true);
    for (const id of expectedIds) expect(stack.registryState(id), `${id} removed`).toBe('absent');
    expect(stack.registryState(seeded.rootB)).toBe('stopped');
    expect(stack.registryState(seeded.rootBHeld)).toBe('handed-off');
    expect(stack.registryState(ownerId)).toBe('running');
    for (const [id, dir] of Object.entries(seeded.dirs)) {
      expect(readFileSync(path.join(dir, 'sentinel.txt'), 'utf8'), `${id}'s directory is untouched`).toBe('workspace stays\n');
    }
    expect(await page.locator(`[data-resident="${seeded.rootC}"]`).count()).toBe(0);
    expect(await page.locator(`[data-resident="${seeded.rootB}"]`).count()).toBe(1);
    expect(await page.locator('[data-bulk-status], [data-bulk-outcome]').count(), 'a full success draws no line').toBe(0);
    await screen.shot('landing-removed', { fullPage: false });

    // Manual launches have no live-resident count limit.
    // More detached native rows than the autonomous quota must not cause a client
    // count refusal on operator launch.
    const launched = await launchIntoAlpha(screen, 'Quota probe');
    expect(launched).toBeTruthy();
    expect(await page.locator('[data-launch-notice]').count()).toBe(0);
    await page.locator('[data-back]').tap();
    await page.locator('[data-workspaces-shell]').waitFor();
    expect(await page.locator('[data-launch-notice]').filter({ hasText: /limit|quota|bound/i }).count(), 'no client-side count refusal').toBe(0);

    // Read activity order and status dots from the seeded state served by the
    // control plane.
    await page.locator(`[data-resident-open="${ownerId}"]`).tap();
    await page.locator('[data-tail]').waitFor();
    await expect.poll(() => page.$eval('[data-tail]', (el) => el.scrollHeight - el.clientHeight)).toBeGreaterThan(100);
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator(`[data-spawned-child="${seeded.natActive}"]`).waitFor();
    await page.locator('[data-finished-children] button').tap();
    await page.locator(`[data-spawned-child="${seeded.natDone}"]`).waitFor();
    const registry = jsonRecord(path.join(stack.dir, 'residents.json'));
    const byRecency = (rows: any[]) => rows
      .filter((row) => row.parent_id === ownerId)
      .sort((a, b) => ((b.last_trace_ts ?? 0) - (a.last_trace_ts ?? 0)) || String(a.name).localeCompare(String(b.name))
        || (a.model_id < b.model_id ? -1 : a.model_id > b.model_id ? 1 : 0));
    const direct = Object.values(registry).filter((row) => row.parent_id === ownerId);
    const expectedOrder = [
      ...byRecency(direct.filter((row) => row.model_id !== seeded.natDone)),
      ...byRecency(direct.filter((row) => row.model_id === seeded.natDone)),
    ].map((row) => row.model_id as string);
    expect(expectedOrder.length).toBeGreaterThan(AUTONOMOUS_QUOTA);
    const drawnOrder = await page.locator('[data-spawned-child]').evaluateAll((nodes) =>
      nodes.map((node) => node.getAttribute('data-spawned-child')));
    expect(drawnOrder, 'children are drawn newest first by measured activity').toEqual(expectedOrder);
    expect(drawnOrder[0]).toBe(seeded.natActive);
    expect(drawnOrder.indexOf(seeded.kidRecent)).toBeLessThan(drawnOrder.indexOf(seeded.kidOlder));
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme });
      await settle(screen);
      const tokens = await page.evaluate(() => {
        const swatch = document.createElement('span');
        document.body.appendChild(swatch);
        const resolve = (token: string) => {
          swatch.style.backgroundColor = `var(${token})`;
          return getComputedStyle(swatch).backgroundColor;
        };
        const colors = { live: resolve('--live'), halt: resolve('--halt'), muted: resolve('--muted') };
        swatch.remove();
        return colors;
      });
      const dots = await page.locator('[data-spawned-child]').evaluateAll((nodes) => nodes.map((node) => {
        const dot = node.firstElementChild as HTMLElement;
        const style = getComputedStyle(dot);
        const phrase = dot.querySelector('.vh')!;
        const hiddenStyle = getComputedStyle(phrase);
        return { id: node.getAttribute('data-spawned-child'), status: dot.getAttribute('data-status-dot'),
          background: style.backgroundColor, border: style.borderColor, radius: style.borderRadius,
          width: dot.getBoundingClientRect().width, cardBackground: getComputedStyle(node).backgroundColor,
          spoken: dot.querySelector('.vh')?.textContent, label: node.getAttribute('aria-label'),
          hidden: { width: phrase.getBoundingClientRect().width, height: phrase.getBoundingClientRect().height,
            clipPath: hiddenStyle.clipPath, position: hiddenStyle.position, display: hiddenStyle.display },
          visibleWords: Array.from(node.querySelectorAll('*:not(.vh)')).filter((n) => n.children.length === 0)
            .map((n) => n.textContent ?? '').join(' ') };
      }));
      const byId = new Map(dots.map((d) => [d.id, d]));
      const expectStatus = (id: string, status: string, phrase: string) => {
        const dot = byId.get(id)!;
        expect.soft(dot.status, `${colorScheme}: ${id} status`).toBe(status);
        expect.soft(dot.spoken, `${colorScheme}: ${id} spoken`).toBe(phrase);
        expect.soft(dot.label?.startsWith(`${phrase}: `), `${colorScheme}: row named with its state`).toBe(true);
        expect.soft(dot.visibleWords, `${colorScheme}: no visible status word`).not.toMatch(/Active|Inactive|Status unknown/);
        expect.soft(dot.radius, `${colorScheme}: a circle`).toBe('50%');
        expect.soft(dot.width, `${colorScheme}: small`).toBeLessThanOrEqual(12);
        expect.soft(dot.hidden, `${colorScheme}: status phrase is visually clipped but remains accessible`).toEqual({
          width: 1, height: 1, clipPath: 'inset(50%)', position: 'absolute', display: 'block',
        });
      };
      expectStatus(seeded.natActive, 'active', 'Active');
      expectStatus(seeded.natDone, 'inactive', 'Inactive');
      expectStatus(seeded.natUnknown, 'unknown', 'Status unknown');
      expectStatus(seeded.kidRecent, 'inactive', 'Inactive');
      expectStatus(seeded.detached[0]!, 'inactive', 'Inactive');
      const active = byId.get(seeded.natActive)!;
      const inactive = byId.get(seeded.natDone)!;
      const unknown = byId.get(seeded.natUnknown)!;
      expect.soft(active.background, `${colorScheme}: active uses the green token`).toBe(tokens.live);
      expect.soft(inactive.background, `${colorScheme}: inactive uses the red token`).toBe(tokens.halt);
      expect.soft(unknown.border, `${colorScheme}: unknown uses the gray token`).toBe(tokens.muted);
      expect.soft(active.background, `${colorScheme}: green and red differ`).not.toBe(inactive.background);
      expect.soft(contrast(active.background, active.cardBackground), `${colorScheme}: green dot contrast`).toBeGreaterThanOrEqual(3);
      expect.soft(contrast(inactive.background, inactive.cardBackground), `${colorScheme}: red dot contrast`).toBeGreaterThanOrEqual(3);
      expect.soft(unknown.background, `${colorScheme}: unknown is hollow, not a colour`).toBe('rgba(0, 0, 0, 0)');
      expect.soft(contrast(unknown.border, unknown.cardBackground), `${colorScheme}: grey ring contrast`).toBeGreaterThanOrEqual(3);
      expect.soft(unknown.border, `${colorScheme}: the ring is not the red`).not.toBe(inactive.background);
      await screen.shot(`spawned-${colorScheme}`, { fullPage: false });
    }
    await page.emulateMedia({ colorScheme: 'light' });

    // The parent’s peer reply belongs only in the child pane. Returning to the
    // parent must restore the conversation at its live end.
    const visitChild = async (round: number) => {
      await page.locator(`[data-spawned-pane] [data-open-spawned-child="${seeded.natDone}"]`).tap();
      await page.locator(`[data-session="${seeded.natDone}"]`).waitFor();
      const turn = page.locator('[data-native-peer-turn="owner-reply-1"]');
      await turn.waitFor();
      expect(await turn.innerText(), `round ${round}: the parent's answer`).toContain(PEER_REPLY);
      expect(await turn.locator('[data-peer-turn-answered]').innerText(), `round ${round}: the message it answered`).toContain(PEER_MESSAGE);
      expect(await page.locator(`[data-session="${seeded.natDone}"] [data-tail] [data-raw]`).count(), `round ${round}: not raw JSON`).toBe(0);
      if (round === 1) await screen.shot('child-peer-turn', { fullPage: false });
      await page.locator('[data-back]').tap();
      await page.locator(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`).waitFor();
      await page.locator('[data-session-pane="conversation"]').tap();
      await page.locator('[data-tail]:not([hidden])').waitFor();
      const tail = await page.locator(`[data-session="${ownerId}"] [data-tail]`).innerText();
      expect(tail, `round ${round}: parent has no peer-turn prose`).not.toContain(PEER_REPLY);
      expect(tail, `round ${round}: parent has no peer message`).not.toContain(PEER_MESSAGE);
      expect(tail).toContain('Parent-only trace marker.');
      const scroll = await page.$eval('[data-tail]', (el) => ({ top: el.scrollTop, bottom: el.scrollHeight - el.clientHeight }));
      expect(scroll.bottom, `round ${round}: the tail genuinely scrolls`).toBeGreaterThan(100);
      expect(scroll.top, `round ${round}: returned at the live end`).toBeGreaterThanOrEqual(scroll.bottom - 8);
      await page.locator('[data-session-pane="spawned"]').tap();
      await page.locator('[data-finished-children] button').tap();
      await page.locator(`[data-spawned-child="${seeded.natDone}"]`).waitFor();
    };
    await visitChild(1);
    await visitChild(2);
    await page.locator('[data-session-pane="conversation"]').tap();
    await screen.shot('parent-conversation-after-child', { fullPage: false });
  });
}, 420_000);
