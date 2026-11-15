// The approved multi-resident round's WebKit evidence. State that cannot be
// produced by a measured native/MCP adapter is appended as typed durable trace
// and registry fixtures while the real control plane is stopped; the real
// daemon then reopens and publishes it to real WebKit. The screenshots prove
// presentation and navigation, not that an external harness performed the
// synthetic native/coordinator/write-grant operations.
import { test, expect, afterEach } from 'vitest';
import { createHash } from 'node:crypto';
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { spawn } from 'node:child_process';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { FAKE_HARNESS, type Stack } from '../walkthrough/server.js';

afterEach(async () => { await teardownLiveDeviceStory(); });

const required = process.env.TUNEL_REQUIRE_DEVICE === '1';
const runIf = test.runIf(deviceCanRun(deviceReady(), required));

async function launchIntoWorkspace(screen: Screen, name: string, harness: 'claude-code' | 'codex'): Promise<string> {
  const page = screen.page;
  await page.locator('[data-new-resident]').tap();
  await page.locator('[data-dir="alpha"] .rowhit').waitFor();
  await page.locator('[data-dir="alpha"] .rowhit').tap();
  await page.locator('[data-occupied-warning]').waitFor();
  await page.locator('[data-resident-name]').fill(name);
  await page.locator(`[data-harness="${harness}"]`).tap();
  await page.locator('[data-launch-here]').tap();
  await page.locator('[data-chat]').waitFor({ timeout: 60_000 });
  const id = await page.locator('[data-session]').first().getAttribute('data-session');
  if (!id) throw new Error(`the newly launched ${harness} session has no server-assigned id`);
  return id;
}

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

async function seedTypedProjectionFixture(stack: Stack, ownerId: string): Promise<{
  independentId: string; recentId: string; nativeId: string; writableNativeId: string; deepId: string;
}> {
  const suffix = ownerId.slice(-8);
  const independentId = `mr-independent-${suffix}`;
  const recentId = `mr-recent-${suffix}`;
  const nativeAgentId = `mr-native-agent-${suffix}`;
  const writableAgentId = `mr-native-input-${suffix}`;
  let nativeId = '';
  let writableNativeId = '';
  let harnessSessionId = '';
  const deepId = `mr-deep-${suffix}`;
  const fileNames = {
    independent: 'Independent child',
    recent: 'Recent independent child',
    native: 'Capability-disabled native child',
    writable: 'Native child accepting input',
    deep: 'Independent descendant with a deliberately long resident label',
  };

  await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
    const registry = jsonRecord(registryPath);
    const owner = registry[ownerId];
    if (!owner) throw new Error(`fixture owner ${ownerId} was absent from the durable registry`);
    if (typeof owner.session_id !== 'string' || owner.session_id.length === 0) {
      throw new Error(`fixture owner ${ownerId} had not registered a resumable harness session`);
    }
    harnessSessionId = owner.session_id;
    nativeId = nativeModelId(ownerId, harnessSessionId, nativeAgentId);
    writableNativeId = nativeModelId(ownerId, harnessSessionId, writableAgentId);
    const now = Date.now();
    const independent = JSON.parse(JSON.stringify(owner)) as Record<string, any>;
    // An hour quieter than the native rows seeded beside it, so the Spawned
    // list has a recency order to get right rather than a tie.
    Object.assign(independent, {
      model_id: independentId, unit: `resident-${independentId}.service`, session_id: `fixture-${independentId}`,
      name: fileNames.independent, parent_id: ownerId, origin: 'tunel-spawned', state: 'stopped',
      state_since: now, created_at: now, last_trace_ts: now - 3_600_000, reason: null,
    });
    independent.execution = {
      ...independent.execution, kind: 'independent', execution_owner_id: independentId,
      authority_owner_id: independentId, scope: null, native_binding: null, native_generation: 0,
      native_state: null, native_capabilities: null, owner_native_lifecycle_debt: null,
      owner_hard_stop_intent: null, reported_cwd: null,
    };
    independent.capabilities = { coordinator: false, can_spawn: false };

    // The same shape, an hour fresher, so the Spawned list has two measured
    // times to order and the fixture does not pass by tie-break alone.
    const recent = JSON.parse(JSON.stringify(independent)) as Record<string, any>;
    Object.assign(recent, {
      model_id: recentId, unit: `resident-${recentId}.service`, session_id: `fixture-${recentId}`,
      name: fileNames.recent, last_trace_ts: now,
    });
    recent.execution = { ...recent.execution, execution_owner_id: recentId, authority_owner_id: recentId };

    const deep = JSON.parse(JSON.stringify(independent)) as Record<string, any>;
    Object.assign(deep, {
      model_id: deepId, unit: `resident-${deepId}.service`, session_id: `fixture-${deepId}`,
      name: fileNames.deep, parent_id: independentId,
    });
    deep.execution = {
      ...deep.execution, execution_owner_id: deepId, authority_owner_id: deepId,
    };
    registry[independentId] = independent;
    registry[recentId] = recent;
    registry[deepId] = deep;
    writeFileSync(registryPath, `${JSON.stringify(registry, null, 2)}\n`);

    // Native rows are materialized from their durable identity store at CP
    // startup. Seeding only a registry projection creates an orphan that the
    // production reconciliation correctly refuses to serve.
    const controlDir = path.join(traceDir, 'control');
    mkdirSync(controlDir, { recursive: true });
    const nativeStorePath = path.join(controlDir, 'native.json');
    const nativeStore = existsSync(nativeStorePath)
      ? jsonRecord(nativeStorePath)
      : { records: {} as Record<string, unknown> };
    const records = nativeStore.records as Record<string, unknown> | undefined;
    if (!records || typeof records !== 'object' || Array.isArray(records)) {
      throw new Error('fixture NativeStore did not contain a records map');
    }
    records[nativeId] = {
      key: {
        execution_owner_id: ownerId,
        harness_session_id: harnessSessionId,
        native_agent_id: nativeAgentId,
      },
      parent_thread_id: harnessSessionId,
      display_name_hint: fileNames.native,
      model_id: nativeId,
      generation: 1,
      source_cursor: 0,
      scope: 'owner-unit',
      state: 'completed',
      capabilities: {
        direct_input: false, cooperative_cancel: false, context_usage: false,
        model_selection: false, compaction: false, file_root: false,
      },
      tombstoned: false,
      created_at: now,
      updated_at: now,
    };
    // A native child whose adapter has measured a direct-input route and is
    // still running: the one shape that earns the ordinary composer.
    records[writableNativeId] = {
      key: {
        execution_owner_id: ownerId,
        harness_session_id: harnessSessionId,
        native_agent_id: writableAgentId,
      },
      parent_thread_id: harnessSessionId,
      display_name_hint: fileNames.writable,
      model_id: writableNativeId,
      generation: 1,
      source_cursor: 0,
      scope: 'owner-unit',
      state: 'running',
      capabilities: {
        direct_input: true, cooperative_cancel: false, context_usage: false,
        model_selection: false, compaction: false, file_root: false,
      },
      tombstoned: false,
      created_at: now,
      updated_at: now,
    };
    writeFileSync(nativeStorePath, `${JSON.stringify(nativeStore, null, 2)}\n`);

    const coordinator = (messageId: string, senderId: string, senderName: string,
      recipientId: string, recipientName: string, direction: string, text: string,
      stage: string, withOrigin: boolean) => ({
      type: 'tunel', subtype: 'coordinator_message', message_id: messageId,
      projection_id: `projection-${messageId}`, participant_id: ownerId,
      exchange_id: 'mr-exchange', sender_id: senderId, sender_name: senderName,
      recipient_id: recipientId, recipient_name: recipientName, direction,
      timestamp_ms: now, text, stage,
      ...(withOrigin ? { coordinator_origin: { version: 1, coordinator_id: senderId, coordinator_name: senderName } } : {}),
    });
    const grantCard = {
      card: 'write_grant', operation_id: 'mr-grant', owner_id: ownerId,
      owner_generation: 'generation-mr', reason: 'A restart is needed to change write authority.',
      requested_root: owner.dir, effective_revision: 'effective-r1', desired_revision: 'desired-r2',
      approved_readonly_pins: [], permanent_exclusions: [], warnings: [], harness: 'claude-code',
      resumable_session: owner.session_id, owner_scope: 'owner-unit',
      consequence: 'The owner unit will restart; interrupted work is not restored.',
    };
    const fixtures: { channel: string; type: string; body: unknown }[] = [
      { channel: `trace/${ownerId}`, type: 'trace', body: { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'Parent-only trace marker.' }] } } },
      // Two typed delegation receipts in the owner's conversation: one bound
      // to an immediate child, one the control plane could not bind. They
      // used to draw as two identical `Spawned` buttons.
      { channel: `trace/${ownerId}`, type: 'trace', body: {
        type: 'tunel', subtype: 'native_delegation', item_id: 'mr-delegation-bound',
        thread_ids: ['fixture-thread'], child_ids: [independentId], raw: { kind: 'bound fixture' },
      } },
      { channel: `trace/${ownerId}`, type: 'trace', body: {
        type: 'tunel', subtype: 'native_delegation', item_id: 'mr-delegation-generic',
        thread_ids: ['unknown-thread'], child_ids: [], raw: { kind: 'generic fixture' },
      } },
      { channel: `trace/${independentId}`, type: 'trace', body: { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'Independent-child-only trace marker.' }] } } },
      { channel: `trace/${deepId}`, type: 'trace', body: { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'Deep-child-only trace marker.' }] } } },
      { channel: `trace/${nativeId}`, type: 'trace', body: { type: 'assistant', message: { role: 'assistant', content: [{ type: 'text', text: 'Native child transcript is separately scoped.' }] } } },
      { channel: `native-unattributed/${ownerId}`, type: 'native_unattributed', body: {
        event_id: 'mr-native-event', raw: { type: 'assistant', text: 'Unattributed native activity fixture.' }, folds_fallback: false,
      } },
      { channel: `trace/${ownerId}`, type: 'native_resolution', body: {
        event_id: 'mr-native-event', resolved_to: nativeId, folds_fallback: false,
      } },
      { channel: `trace/${ownerId}`, type: 'trace', body: {
        type: 'tunel', subtype: 'approval_request', request_id: 'mr-write-request',
        tool_name: 'request_access', display_name: 'Request write access',
        reason: 'A restart is needed to change write authority.', card: grantCard, suggestions: [],
      } },
      ...['approved-desired', 'stopping-old', 'starting-new', 'awaiting-registration'].map((phase) => ({
        channel: `trace/${ownerId}`, type: 'trace', body: {
          type: 'tunel', subtype: 'write-grant-phase', operation_id: 'mr-grant', phase,
        },
      })),
      // Keep the projection adjacent to the later real operator comparison
      // message so both user-visible bubbles fit in one phone screenshot.
      { channel: `trace/${ownerId}`, type: 'trace', body: coordinator(
        'mr-coordinator-message', 'coordinator-mr', 'Coordinator', ownerId, 'alpha',
        'coordinator-to-resident', 'Review the shared workspace without expanding authority.',
        'harness-accepted', true,
      ) },
    ];
    const nextSeq = new Map<string, number>();
    for (const item of fixtures) {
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
  });
  const nativeRow = jsonRecord(path.join(stack.dir, 'residents.json'))[nativeId];
  expect(nativeRow?.execution?.native_binding).toEqual({
    harness_session_id: harnessSessionId,
    native_agent_id: nativeAgentId,
  });
  expect(nativeRow?.execution?.native_generation).toBe(1);
  expect(nativeRow?.execution?.native_state).toBe('completed');
  return { independentId, recentId, nativeId, writableNativeId, deepId };
}

runIf('UI correction: compact landing and whole-card touch routes', async () => {
  await deviceStory('workspace-ui-correction', async (stack, screen) => {
    const ownerId = await stack.startResident('alpha');
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${ownerId}"]`).waitFor();
    const layout = await page.evaluate(() => {
      const card = document.querySelector('[data-workspace]')!.getBoundingClientRect();
      const launch = document.querySelector('[data-new-resident]')!.getBoundingClientRect();
      const gear = document.querySelector('[data-open-settings]')!;
      return { cardHeight: card.height, cardTop: card.top, cardRight: card.right,
        launchBottom: launch.bottom, launchRight: launch.right, launchWidth: launch.width,
        gearWidth: gear.getBoundingClientRect().width, gearText: gear.textContent,
        gearIcon: Boolean(gear.querySelector('svg')), gearBackground: getComputedStyle(gear).backgroundColor };
    });
    expect.soft(layout.launchBottom, 'launch sits above the workspace cards').toBeLessThanOrEqual(layout.cardTop);
    expect.soft(layout.launchRight, 'launch aligns to the right card gutter').toBeCloseTo(layout.cardRight, 0);
    expect.soft(layout.launchWidth, 'launch is compact at iPhone width').toBeLessThan(170);
    expect.soft(layout.cardHeight, 'single workspace card avoids oversized title padding').toBeLessThan(150);
    expect.soft(layout.gearText, 'Settings is an icon, with its name supplied accessibly').toBe('');
    expect.soft(layout.gearIcon).toBe(true);
    expect.soft(layout.gearWidth).toBe(44);
    expect.soft(layout.gearBackground).toBe('rgba(0, 0, 0, 0)');
    await screen.shot('landing-one');

    const tapCardCorner = async (selector: string) => {
      const point = await page.evaluate((target) => {
        const card = document.querySelector('[data-workspace]')!;
        const box = card.getBoundingClientRect();
        const x = box.right - 12, y = box.top + 12;
        const hit = document.elementFromPoint(x, y);
        return { x, y, routed: Boolean(hit?.closest(target)), hit: hit?.outerHTML.slice(0, 160) };
      }, selector);
      expect.soft(point.routed, `bare card padding routes without requiring a name tap: ${JSON.stringify(point)}`).toBe(true);
      if (point.routed) await page.touchscreen.tap(point.x, point.y);
      else await page.locator(selector).tap();
    };
    await page.locator('[data-bell]').tap();
    // The bell turns on only when the server's answer arrives, and that same
    // answer draws the alerts-off banner above the cards (this engine has no
    // PushManager), which moves the card's corner. Measure after both.
    await page.locator('[data-bell="on"]').waitFor();
    await page.locator('[data-alerts-blocked]').waitFor();
    await page.locator('[data-workspaces-shell]').waitFor();
    expect(await page.locator('[data-session]').count(), 'notification does not open the card').toBe(0);
    await tapCardCorner('[data-workspace-direct]');
    await page.locator(`[data-session="${ownerId}"]`).waitFor();
    await page.locator('[data-back]').tap();
    const secondId = await launchIntoWorkspace(screen, 'Second resident', 'codex');
    await page.locator('[data-back]').tap();
    await page.locator(`[data-resident-open="${secondId}"]`).waitFor();
    expect(await page.locator('[data-workspace-direct], [data-open-workspace]').count()).toBe(0);
    await screen.shot('landing-two');
    await page.locator(`[data-resident-open="${ownerId}"]`).tap();
    await page.locator(`[data-session="${ownerId}"]`).waitFor();
    await page.locator('[data-back]').tap();
    const thirdId = await launchIntoWorkspace(screen, 'Third resident', 'claude-code');
    await page.locator('[data-back]').tap();
    // A third resident is listed on the landing beside the other two.
    await page.locator(`[data-resident-open="${thirdId}"]`).waitFor();
    for (const id of [ownerId, secondId, thirdId]) {
      expect.soft(await page.locator(`[data-resident-open="${id}"]`).count(), `${id} is listed on the landing`).toBeGreaterThan(0);
    }
    expect(await page.locator('[data-workspace-direct], [data-open-workspace]').count()).toBe(0);
    expect.soft(await page.locator('[data-workspace]').getByText(/^\d+ residents$/).count(),
      'the three colored indicators replace redundant count prose').toBe(0);
    await screen.shot('landing-three');
  });
}, 180_000);

runIf('UI correction: Spawned replaces Conversation and keeps the folder anchored', async () => {
  await deviceStory('session-ui-correction', async (stack, screen) => {
    const ownerId = await stack.startResident('alpha');
    await expect.poll(() => jsonRecord(path.join(stack.dir, 'residents.json'))[ownerId]?.session_id,
      { timeout: 30_000 }).toBeTruthy();
    const { independentId } = await seedTypedProjectionFixture(stack, ownerId);
    await screen.open();
    const page = screen.page;
    await page.locator(`[data-resident-open="${ownerId}"]`).tap();
    await page.locator('[data-chat]').fill('Draft survives pane switches');
    const input = await page.locator('[data-chat]').elementHandle();
    const tail = await page.locator('[data-tail]').elementHandle();
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme });
      const before = await page.locator('[data-open-files]').boundingBox();
      await screen.shot(`conversation-${colorScheme}`, { fullPage: false });
      await page.locator('[data-session-pane="spawned"]').tap();
      await page.locator('[data-spawned-child]').first().waitFor();
      if (colorScheme === 'light') {
        await page.locator('[data-finished-children] button').tap();
        await page.locator('[data-finished-children]').waitFor();
      }
      expect.soft(await page.locator('.spawned-child-heading h3').innerText()).toBe('Spawned');
      const after = await page.locator('[data-open-files]').boundingBox();
      expect.soft(after!.x + after!.width, 'folder keeps the same right edge across panes')
        .toBeCloseTo(before!.x + before!.width, 0);
      expect.soft(after!.x + after!.width, 'folder remains at the right of the phone')
        .toBeGreaterThan(page.viewportSize()!.width - 16);
      const edit = page.locator('[data-spawned-edit]');
      const editBox = await edit.boundingBox();
      expect.soft(await edit.innerText(), 'Edit appears in the header action cluster').toBe('Edit');
      expect.soft(await edit.isVisible(), 'Edit is visible only in Spawned').toBe(true);
      expect.soft(await edit.evaluate((button) => button.nextElementSibling?.hasAttribute('data-open-files')),
        'Edit sits immediately before the anchored folder').toBe(true);
      expect.soft(editBox!.height, 'Edit is a finger target').toBeGreaterThanOrEqual(44);
      expect.soft(after!.x, 'folder x stays fixed with the pane changed')
        .toBeCloseTo(before!.x, 0);
      await edit.tap();
      expect.soft(await edit.innerText(), 'header action becomes Done during selection').toBe('Done');
      const editingFolder = await page.locator('[data-open-files]').boundingBox();
      expect.soft(editingFolder!.x, 'Edit mode does not move the folder').toBeCloseTo(before!.x, 0);
      const folderHit = await page.evaluate(() => {
        const glyph = document.querySelector('[data-folder-ink]')!.getBoundingClientRect();
        return { width: glyph.width, height: glyph.height,
          hit: Boolean(document.elementFromPoint(glyph.x + glyph.width / 2, glyph.y + glyph.height / 2)
            ?.closest('[data-open-files]')) };
      });
      expect.soft(folderHit.width, 'folder glyph remains laid out').toBeGreaterThan(20);
      expect.soft(folderHit.height, 'folder glyph remains laid out').toBeGreaterThan(20);
      expect.soft(folderHit.hit, 'folder glyph receives taps after switching panes').toBe(true);
      const regions = await page.evaluate(() => {
        const selectors = ['[data-tail]', '.composer', '.action-slot', '.stop-slot',
          '[data-session-context]', '.state-slot', '.resume-slot', '[data-session-remove-slot]'];
        return selectors.map((selector) => {
          const node = document.querySelector<HTMLElement>(selector)!;
          return { selector, display: getComputedStyle(node).display, boxes: node.getClientRects().length };
        });
      });
      for (const region of regions) {
        expect.soft(region.display, `${region.selector} leaves layout in Spawned`).toBe('none');
        expect.soft(region.boxes, `${region.selector} occupies no visible rectangle`).toBe(0);
      }
      await input!.evaluate((node) => node.focus());
      expect.soft(await input!.evaluate((node) => document.activeElement === node),
        'the hidden parent composer cannot receive keyboard input').toBe(false);
      const tabs = await page.locator('[data-session-pane-switch]').evaluate((switcher) => {
        const active = switcher.querySelector('[aria-selected="true"]')!;
        const inactive = switcher.querySelector('[aria-selected="false"]')!;
        return { background: getComputedStyle(switcher).backgroundColor,
          active: getComputedStyle(active).backgroundColor,
          inactive: getComputedStyle(inactive).backgroundColor,
          border: getComputedStyle(inactive).borderWidth,
          inactiveColor: getComputedStyle(inactive).color, activeColor: getComputedStyle(active).color };
      });
      expect.soft(tabs.inactive, 'inactive tab is immersed in the segmented track').toBe('rgba(0, 0, 0, 0)');
      expect.soft(tabs.border, 'inactive tab has no outlined button boundary').toBe('0px');
      expect.soft(tabs.active, 'selected tab has its own lifted surface').not.toBe(tabs.background);
      expect.soft(tabs.inactiveColor, 'inactive label is subdued').not.toBe(tabs.activeColor);
      const panel = await page.locator('[data-spawned-pane]').boundingBox();
      expect.soft(panel!.y + panel!.height, 'Spawned owns the space down to the viewport bottom')
        .toBeCloseTo(page.viewportSize()!.height, 0);
      await page.evaluate(() => new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
      await screen.shot(`spawned-${colorScheme}`, { fullPage: false });
      await page.locator('[data-session-pane="conversation"]').tap();
      expect(await page.locator('[data-chat]').inputValue()).toBe('Draft survives pane switches');
      expect(await input!.evaluate((node) => node === document.querySelector('[data-chat]'))).toBe(true);
      expect(await tail!.evaluate((node) => node === document.querySelector('[data-tail]'))).toBe(true);
      expect(await page.locator('[data-tail]').isVisible()).toBe(true);
    }
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator(`[data-spawned-pane] [data-open-spawned-child="${independentId}"]`).tap();
    await page.getByText('Independent-child-only trace marker.').waitFor();
    expect(await page.locator('[data-back]').innerText()).toBe('‹ Spawned');
    expect(await page.getByText('Parent-only trace marker.').count()).toBe(0);
  });
}, 180_000);

// The operator's eight reports from a phone, each measured on the quantity
// they named. Operator wording is quoted beside each assertion.
runIf('Spawned correction: landing controls, order, bottom return, diagnostics, links, composer', async () => {
  await deviceStory('spawned-correction', async (stack, screen) => {
    const ownerId = await stack.startResident('alpha');
    await expect.poll(() => jsonRecord(path.join(stack.dir, 'residents.json'))[ownerId]?.session_id,
      { timeout: 30_000 }).toBeTruthy();
    const { independentId, recentId, nativeId, writableNativeId } = await seedTypedProjectionFixture(stack, ownerId);
    await screen.open();
    const page = screen.page;
    const viewport = page.viewportSize()!;
    await page.locator(`[data-resident-open="${ownerId}"]`).waitFor();

    // (1) and (2): "a smaller button in the top right corner" and "1 for all";
    // "a '+' symbol instead of the words 'new resident'". Measured in both
    // themes because the controls are drawn from the stylesheet's colours.
    for (const colorScheme of ['light', 'dark'] as const) {
      await page.emulateMedia({ colorScheme });
      const geometry = await page.evaluate(() => {
        const box = (selector: string) => {
          const node = document.querySelector(selector);
          if (!node) return null;
          const r = node.getBoundingClientRect();
          return { x: r.x, y: r.y, width: r.width, height: r.height, right: r.right, bottom: r.bottom };
        };
        const edit = document.querySelector('[data-edit-residents]');
        return {
          launch: box('[data-new-resident]'), launchText: document.querySelector('[data-new-resident]')?.textContent ?? '',
          launchName: document.querySelector('[data-new-resident]')?.getAttribute('aria-label'),
          edit: box('[data-edit-residents]'), editText: edit?.textContent,
          editInTopActions: Boolean(edit?.closest('.workspaces-top-actions')),
          editBeforeGear: edit?.nextElementSibling?.hasAttribute('data-open-settings') ?? false,
          editsOnLanding: document.querySelectorAll('[data-edit-residents]').length,
          editsInCards: document.querySelectorAll('[data-workspace] [data-edit-residents]').length,
          gear: box('[data-open-settings]'), card: box('[data-workspace]'),
        };
      });
      expect.soft(geometry.launchText.trim(), `${colorScheme}: the launch carries a glyph, not the words`).toBe('');
      expect.soft(geometry.launchName, `${colorScheme}: the glyph is still named for what it does`).toBe('New resident');
      expect.soft(geometry.launch!.width, `${colorScheme}: + is a 44px square`).toBeGreaterThanOrEqual(44);
      expect.soft(geometry.launch!.width, `${colorScheme}: + is compact`).toBeLessThanOrEqual(48);
      expect.soft(geometry.launch!.height, `${colorScheme}: + is a finger target`).toBeGreaterThanOrEqual(44);
      expect.soft(geometry.launch!.right, `${colorScheme}: + keeps the right card gutter`).toBeCloseTo(geometry.card!.right, 0);
      expect.soft(geometry.launch!.bottom, `${colorScheme}: + sits above the cards`).toBeLessThanOrEqual(geometry.card!.y);
      expect.soft(geometry.editsOnLanding, `${colorScheme}: exactly one Edit on the landing`).toBe(1);
      expect.soft(geometry.editsInCards, `${colorScheme}: no Edit inside any workspace card`).toBe(0);
      expect.soft(geometry.editText, `${colorScheme}: the control reads Edit`).toBe('Edit');
      expect.soft(geometry.editInTopActions, `${colorScheme}: Edit lives in the top-right action area`).toBe(true);
      expect.soft(geometry.editBeforeGear, `${colorScheme}: Edit sits immediately before the gear`).toBe(true);
      expect.soft(geometry.edit!.height, `${colorScheme}: Edit is a finger target`).toBeGreaterThanOrEqual(44);
      expect.soft(geometry.edit!.width, `${colorScheme}: Edit never spans a row`).toBeLessThan(viewport.width / 3);
      expect.soft(geometry.edit!.x, `${colorScheme}: Edit is in the right half of the screen`).toBeGreaterThan(viewport.width / 2);
      expect.soft(geometry.edit!.right, `${colorScheme}: Edit ends where the gear begins`).toBeLessThanOrEqual(geometry.gear!.x + 1);
      expect.soft(geometry.edit!.y, `${colorScheme}: Edit shares the gear's row`).toBeCloseTo(geometry.gear!.y, 0);
      await screen.shot(`landing-${colorScheme}`, { fullPage: false });

      await page.locator('[data-edit-residents]').tap();
      const editing = await page.evaluate(() => {
        const done = document.querySelector('[data-bulk-done]');
        const r = done?.getBoundingClientRect();
        return {
          doneText: done?.textContent, doneInTopActions: Boolean(done?.closest('.workspaces-top-actions')),
          done: r ? { x: r.x, y: r.y, height: r.height } : null,
          toolbars: document.querySelectorAll('[data-home-bulk]').length,
          dones: document.querySelectorAll('[data-bulk-done]').length,
        };
      });
      expect.soft(editing.doneText, `${colorScheme}: Edit becomes Done in place`).toBe('Done');
      expect.soft(editing.doneInTopActions).toBe(true);
      expect.soft(editing.dones, `${colorScheme}: one Done`).toBe(1);
      expect.soft(editing.toolbars, `${colorScheme}: one selection toolbar for the whole landing`).toBe(1);
      expect.soft(editing.done!.x, `${colorScheme}: Done keeps Edit's place`).toBeCloseTo(geometry.edit!.x, -1);
      expect.soft(editing.done!.height).toBeGreaterThanOrEqual(44);
      await screen.shot(`landing-editing-${colorScheme}`, { fullPage: false });
      await page.locator('[data-bulk-done]').tap();
      await page.locator('[data-edit-residents]').waitFor();
    }
    await page.emulateMedia({ colorScheme: 'light' });

    // (7): "there were 2 'Spawned' buttons". A link to a child is named for
    // that child and opens exactly that child; a generic one says it opens
    // the list.
    await page.locator(`[data-resident-open="${ownerId}"]`).tap();
    await page.locator('[data-tail]').waitFor();
    const boundLink = page.locator(`[data-tail] [data-open-spawned-child="${independentId}"]`);
    await boundLink.waitFor();
    expect(await boundLink.innerText()).toBe('Open Independent child');
    const genericLink = page.locator('[data-tail] [data-native-spawned-link]:not([data-open-spawned-child])');
    expect(await genericLink.innerText()).toBe('Open Spawned list');
    expect(await page.locator('[data-tail] button', { hasText: /^Spawned$/ }).count(), 'no bare Spawned button in the conversation').toBe(0);
    await boundLink.scrollIntoViewIfNeeded();
    await screen.shot('exact-child-link', { fullPage: false });
    await boundLink.tap();
    await page.locator(`[data-session="${independentId}"]`).waitFor();
    await page.getByText('Independent-child-only trace marker.').waitFor();
    expect(await page.locator('[data-back]').innerText()).toBe('‹ Spawned');
    await page.locator('[data-back]').tap();
    await page.locator(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`).waitFor();
    await page.locator('[data-finished-children] button').tap();
    await page.locator(`[data-spawned-child="${nativeId}"]`).waitFor();

    // (3): "ordered by recency". Expected order comes from the registry's own
    // `last_trace_ts`, the quantity the row's last_activity is, not from text.
    const registry = jsonRecord(path.join(stack.dir, 'residents.json'));
    const direct = Object.values(registry).filter((row) => row.parent_id === ownerId);
    const byRecency = (rows: any[]) => rows
      .sort((a, b) => ((b.last_trace_ts ?? 0) - (a.last_trace_ts ?? 0)) || String(a.name).localeCompare(String(b.name))
        || (a.model_id < b.model_id ? -1 : a.model_id > b.model_id ? 1 : 0));
    const expectedOrder = [
      ...byRecency(direct.filter((row) => row.model_id !== nativeId)),
      ...byRecency(direct.filter((row) => row.model_id === nativeId)),
    ].map((row) => row.model_id as string);
    expect(expectedOrder.length).toBeGreaterThanOrEqual(4);
    await page.locator(`[data-spawned-child="${expectedOrder[0]}"]`).waitFor();
    const drawnOrder = await page.locator('[data-spawned-child]:not([data-spawned-unidentified])').evaluateAll((nodes) =>
      nodes.map((node) => node.getAttribute('data-spawned-child')));
    expect(drawnOrder, 'children are drawn newest first by measured activity').toEqual(expectedOrder);
    expect(drawnOrder.indexOf(recentId), 'the child that spoke an hour later is drawn above the quieter one')
      .toBeLessThan(drawnOrder.indexOf(independentId));
    expect(drawnOrder[0], 'the newest child is first').toBe(recentId);

    // (5): "several 'unattributed native activity' ... Why have it unfolded
    // there?" Records no sub-agent could be keyed for are one ordinary row,
    // last, below the children, and open on a conversation of their own.
    const unidentified = page.locator('[data-spawned-unidentified]');
    await unidentified.waitFor();
    const row = await unidentified.evaluate((node, finishedId) => {
      const list = document.querySelector('.spawned-child-list')!;
      const rows = Array.from(list.querySelectorAll('[data-spawned-child]'));
      const open = node.querySelector('[data-open-spawned-child]')!.getBoundingClientRect();
      const index = rows.indexOf(node);
      return { beforeFinished: rows[index + 1]?.getAttribute('data-spawned-child') === finishedId,
        openHeight: open.height,
        headings: Array.from(document.querySelectorAll('[data-spawned-pane] h3, [data-spawned-pane] summary'))
          .map((heading) => heading.textContent ?? '') };
    }, nativeId);
    expect.soft(row.beforeFinished,
      'the unidentified row sits below live children and before fetched finished children').toBe(true);
    expect.soft(row.openHeight, 'its control is a finger target').toBeGreaterThanOrEqual(44);
    expect.soft(row.headings.some((text) => /unattributed|unmatched/i.test(text)),
      'no disclosure of raw records remains').toBe(false);
    await unidentified.scrollIntoViewIfNeeded();
    await screen.shot('spawned-newest-first-and-unidentified-row', { fullPage: false });
    await unidentified.locator('[data-open-spawned-child]').tap();
    await expect.poll(async () => await page.locator('[data-tail]').textContent() ?? '')
      .toContain('Unattributed native activity fixture.');
    await screen.shot('unidentified-sub-agent-open', { fullPage: false });
    await page.locator('[data-back]').tap();
    await page.locator('[data-spawned-unidentified]').waitFor();

    // (4): "going back to 'Conversation', sometimes I was moved to the top of
    // the conversation, but I care more about the latest messages". The
    // quantity is the tail's scroll offset after the return.
    await page.locator('[data-session-pane="conversation"]').tap();
    await page.locator('[data-tail]:not([hidden])').waitFor();
    for (let i = 0; i < 6; i += 1) {
      const scrollable = await page.$eval('[data-tail]', (el) => el.scrollHeight > el.clientHeight + 200);
      if (scrollable) break;
      await page.locator('[data-chat]').fill(`padding so the conversation scrolls ${i}`);
      await screen.slide('[data-send]');
      await page.locator('.tline.is-user').filter({ hasText: `padding so the conversation scrolls ${i}` }).waitFor();
    }
    const bottomBefore = await page.$eval('[data-tail]', (el) => el.scrollHeight - el.clientHeight);
    const scrolledUp = await screen.scrollBy('[data-tail]', -4000);
    expect(scrolledUp, 'the reader has scrolled away from the bottom').toBeLessThan(bottomBefore - 100);
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator('[data-spawned-child]').first().waitFor();
    await page.locator('[data-session-pane="conversation"]').tap();
    await page.locator('[data-tail]:not([hidden])').waitFor();
    // Polled, not read once: the pane is still being laid out when the tap
    // returns, and a single read straight after it measures a layout in
    // motion rather than where the conversation lands. The number is the
    // distance from the bottom, so a failure says how far short it stopped.
    await expect.poll(
      () => page.$eval('[data-tail]', (el) => el.scrollHeight - el.clientHeight - el.scrollTop),
      { message: 'returning to Conversation lands on the latest messages (px short of the bottom)', timeout: 2000 },
    ).toBeLessThanOrEqual(8);
    await screen.shot('conversation-return-at-bottom', { fullPage: false });

    // (6): "why can't I message the spawned agents?" A native child whose
    // adapter measured a direct-input route gets the ordinary composer; one
    // that did not stays explicitly read-only. Nothing routes through the
    // parent.
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator(`[data-spawned-pane] [data-open-spawned-child="${nativeId}"]`).tap();
    await page.locator(`[data-session="${nativeId}"]`).waitFor();
    await page.locator('[data-native-read-only]').waitFor();
    expect(await page.locator('[data-send]').getAttribute('aria-disabled')).toBe('true');
    await screen.shot('native-child-read-only', { fullPage: false });
    await page.locator('[data-back]').tap();
    await page.locator(`[data-spawned-pane] [data-open-spawned-child="${writableNativeId}"]`).waitFor();
    await page.locator(`[data-spawned-pane] [data-open-spawned-child="${writableNativeId}"]`).tap();
    await page.locator(`[data-session="${writableNativeId}"]`).waitFor();
    expect(await page.locator('[data-native-read-only]').count(), 'a measured route is not read-only').toBe(0);
    expect(await page.locator(`[data-session="${writableNativeId}"]`).getAttribute('data-native-generation')).toBe('1');
    const probe = 'spawned-correction native input probe';
    await page.locator('[data-chat]').fill(probe);
    expect(await page.locator('[data-send]').getAttribute('aria-disabled'), 'Send is live with words typed').toBe('false');
    const composer = await page.locator('.composer').boundingBox();
    expect(composer!.height, 'the composer is the compact one').toBeLessThan(140);
    await screen.shot('native-child-composer', { fullPage: false });
    await screen.slide('[data-send]');
    // Whatever the control plane answers for this generation is drawn on the
    // child's own screen: the echo, or an honest not-delivered mark.
    await page.locator(`[data-session="${writableNativeId}"] [data-tail] .tline, [data-chat-status="undelivered"]`)
      .filter({ hasText: probe }).first().waitFor({ timeout: 20_000 });
    await screen.shot('native-child-send-outcome', { fullPage: false });
    await page.locator('[data-back]').tap();
    await page.locator('[data-session-pane="conversation"]').tap();
    await page.locator('[data-tail]:not([hidden])').waitFor();
    expect(await page.locator(`[data-session="${ownerId}"] [data-tail]`).innerText(),
      'the child message never reaches the parent conversation').not.toContain(probe);
  });
}, 300_000);

runIf('WebKit workspace layouts and mixed removal', async () => {
  await deviceStory('multi-resident-layouts', async (stack, screen) => {
    const ownerId = await stack.startResident('alpha');
    const directory = path.join(stack.dir, 'work', 'alpha');
    const workFile = path.join(directory, 'ordinary-work.txt');
    const originalWork = Buffer.from('the workspace is user data\n');
    writeFileSync(workFile, originalWork);
    await screen.open();
    await screen.page.locator(`[data-resident-open="${ownerId}"]`).waitFor();
    await screen.shot('workspaces-direct-one');
    await screen.page.locator('[data-open-settings]').tap();
    await screen.page.locator('[data-settings]').waitFor();
    await screen.shot('workspace-settings');
    await screen.page.locator('[data-settings-back]').tap();
    await screen.page.locator('[data-workspaces-shell]').waitFor();

    const codexId = await launchIntoWorkspace(screen, 'shared-codex', 'codex');
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator('[data-workspaces-shell]').waitFor();
    await screen.shot('workspaces-inline-two');

    const thirdId = await launchIntoWorkspace(screen, 'shared-claude', 'claude-code');
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator(`[data-resident-open="${thirdId}"]`).waitFor();
    expect(await screen.page.locator('[data-open-workspace]').count(), 'no card folds its residents behind a tap').toBe(0);
    await screen.shot('workspaces-three-plus');

    const stopFromResidents = async (id: string) => {
      await screen.page.locator(`[data-resident-open="${id}"]`).tap();
      await screen.page.locator('[data-stop]').waitFor();
      await screen.slide('[data-stop]');
      await expect.poll(() => stack.registryState(id), { timeout: 25_000 }).toBe('stopped');
      await screen.page.locator('[data-back]').tap();
      await screen.page.locator('[data-workspaces-shell]').waitFor();
    };
    await stopFromResidents(codexId);
    await stopFromResidents(thirdId);
    const registryPath = path.join(stack.dir, 'residents.json');
    const sessionId = jsonRecord(registryPath)[thirdId]?.session_id as string | undefined;
    if (!sessionId) throw new Error(`stopped Claude resident ${thirdId} has no session id`);
    const terminal = spawn(FAKE_HARNESS, ['--resume', sessionId, '--hold-open'], { stdio: 'ignore' });
    try {
      await screen.page.locator('[data-edit-residents]').tap();
      const selected = `[data-bulk-select="${codexId}"]`;
      const held = `[data-bulk-select="${thirdId}"]`;
      await screen.page.locator(selected).waitFor();
      await expect.poll(() => screen.page.locator(selected).isEnabled()).toBe(true);
      await expect.poll(() => screen.page.locator(held).isEnabled()).toBe(true);
      await screen.page.locator(selected).tap();
      await screen.page.locator(held).tap();
      await screen.page.locator('[data-forget-many]').tap();
      await screen.page.locator('[data-bulk-confirmation]').waitFor();
      await screen.page.locator('[data-bulk-confirm-send]').tap();
      // Confirming leaves edit mode at once; the refusal then arrives as one
      // red line on the landing naming the resident the server kept.
      await screen.page.locator('[data-edit-residents]').waitFor();
      await expect.poll(async () => (await screen.page.locator('[data-bulk-outcome]').textContent()) ?? '',
        { timeout: 25_000 }).toContain('1 not removed: shared-claude is open in a terminal.');
      expect(await screen.page.locator('[data-bulk-outcome] [data-dismiss]').count(), 'the refusal can be dismissed').toBe(1);
      await screen.shot('workspace-mixed-partial-failure');
      expect(stack.registryState(codexId)).toBe('absent');
      expect(stack.registryState(thirdId)).toBe('stopped');
      expect(stack.registryState(ownerId)).toBe('running');
      expect(existsSync(directory)).toBe(true);
      expect(readFileSync(workFile).equals(originalWork)).toBe(true);
    } finally {
      terminal.kill('SIGKILL');
    }
  });
}, 300_000);

runIf('typed child, grant, native fallback, and coordinator projections', async () => {
  await deviceStory('multi-resident-projections', async (stack, screen) => {
    const ownerId = await stack.startResident('alpha');
    await expect.poll(() => {
      const owner = jsonRecord(path.join(stack.dir, 'residents.json'))[ownerId] as { session_id?: unknown } | undefined;
      return typeof owner?.session_id === 'string' && owner.session_id.length > 0;
    }, { timeout: 30_000 }).toBe(true);
    const { independentId, nativeId, deepId } = await seedTypedProjectionFixture(stack, ownerId);
    await screen.open();
    await screen.page.locator(`[data-resident-open="${ownerId}"]`).waitFor();
    await screen.page.locator(`[data-resident-open="${ownerId}"]`).tap();
    await screen.page.locator('[data-session]').waitFor();
    await screen.page.locator('[data-approval="mr-write-request"]').waitFor();
    await screen.page.locator('[data-grant-phase="awaiting-registration"]').waitFor();
    await screen.page.locator('[data-approval="mr-write-request"]').evaluate((card) =>
      card.scrollIntoView({ block: 'center' }));
    await screen.shot('write-grant-card-owner-scope');
    const cardText = await screen.page.locator('[data-approval="mr-write-request"]').innerText();
    expect(cardText).toContain('owner-unit');
    expect(cardText).toContain('The owner unit will restart');
    expect(cardText).not.toContain('/var/lib/tunel');
    // The first card capture centers a tall authority summary and is expected
    // to clip its heading and decision controls. Prove the actual decline
    // control can be brought above the fixed composer and hit-tested, rather
    // than interpreting one scrolled screenshot as proof it is unreachable.
    const decline = screen.page.locator('[data-approval="mr-write-request"] [data-decline]');
    await decline.scrollIntoViewIfNeeded();
    const declineBox = await decline.boundingBox();
    expect(declineBox).not.toBeNull();
    expect(declineBox!.height, 'the write-grant decline control is finger-sized').toBeGreaterThanOrEqual(44);
    expect(declineBox!.y, 'the write-grant decline control is below the phone').toBeGreaterThanOrEqual(0);
    expect(declineBox!.y + declineBox!.height, 'the write-grant decline control is below the phone')
      .toBeLessThanOrEqual(screen.page.viewportSize()!.height);
    const declineReceivesTap = await screen.page.evaluate((box) => {
      const hit = document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2);
      return Boolean(hit?.closest('[data-approval="mr-write-request"] [data-decline]'));
    }, declineBox!);
    expect(declineReceivesTap, 'the write-grant decline target is not covered by the fixed composer')
      .toBe(true);
    await screen.shot('write-grant-decision-visible');
    const phaseText = await screen.page.locator('[data-grant-phase="awaiting-registration"]').innerText();
    expect(phaseText.toLowerCase()).toContain('unknown');
    expect(phaseText).not.toMatch(/registered authority is effective/i);
    await screen.page.locator('[data-grant-phase="awaiting-registration"]').evaluate((phase) =>
      phase.scrollIntoView({ block: 'center' }));
    await screen.shot('reconfiguration-awaiting-registration');

    // A real operator message supplies the teal comparison bubble; only the
    // typed coordinator-origin projection is synthetic.
    await screen.page.locator('[data-chat]').fill('Operator comparison message.');
    await screen.slide('[data-send]');
    await screen.page.locator('.tline.is-user').filter({ hasText: 'Operator comparison message.' }).waitFor();
    await screen.page.locator('.tline.is-coordinator').first().waitFor();
    const colors = async () => screen.page.evaluate(() => ({
      coordinator: getComputedStyle(document.querySelector('.tline.is-coordinator .tbubble')!).backgroundColor,
      operator: getComputedStyle(document.querySelector('.tline.is-user .tbubble')!).backgroundColor,
    }));
    const light = await colors();
    expect(light.coordinator).not.toBe(light.operator);
    await screen.page.locator('[data-coordinator-message="mr-coordinator-message"]').evaluate((message) =>
      message.scrollIntoView({ block: 'center' }));
    await screen.shot('coordinator-messages-light');
    await screen.page.emulateMedia({ colorScheme: 'dark' });
    await screen.page.waitForFunction(() => matchMedia('(prefers-color-scheme: dark)').matches);
    const dark = await colors();
    expect(dark.coordinator).not.toBe(dark.operator);
    await screen.page.locator('[data-coordinator-message="mr-coordinator-message"]').evaluate((message) =>
      message.scrollIntoView({ block: 'center' }));
    await screen.shot('coordinator-messages-dark');

    await screen.page.locator('[data-session-pane="spawned"]').tap();
    await screen.page.locator('[data-spawned-child]').first().waitFor();
    await screen.page.locator('[data-finished-children] button').tap();
    await screen.page.locator(`[data-spawned-child="${nativeId}"]`).waitFor();
    await screen.page.locator('[data-spawned-child]').first().evaluate((child) =>
      child.scrollIntoView({ block: 'start' }));
    await screen.shot('spawned-selection-children');
    expect(await screen.page.locator(`[data-spawned-child="${deepId}"]`).count()).toBe(0);
    await screen.page.locator(`[data-spawned-pane] [data-open-spawned-child="${independentId}"]`).tap();
    await screen.page.getByText('Independent-child-only trace marker.').waitFor();
    expect(await screen.page.getByText('Parent-only trace marker.').count()).toBe(0);
    await screen.shot('independent-child-trace-separated');
    await screen.page.locator('[data-session-pane="spawned"]').tap();
    await screen.page.locator(`[data-spawned-pane] [data-open-spawned-child="${deepId}"]`).waitFor();
    await screen.shot('long-child-name');
    await screen.page.locator(`[data-spawned-pane] [data-open-spawned-child="${deepId}"]`).tap();
    await screen.page.getByText('Deep-child-only trace marker.').waitFor();
    await screen.shot('deep-child-trace-separated');
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator('[data-session-pane="spawned"]').waitFor();
    await screen.page.locator(`[data-spawned-pane] [data-open-spawned-child="${nativeId}"]`).tap();
    await screen.page.locator('[data-session]').waitFor();
    expect(await screen.page.locator('[data-open-files]').count()).toBe(0);
    await screen.shot('native-child-capabilities-disabled');
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator('[data-session-pane="spawned"]').waitFor();
    await screen.page.locator('[data-spawned-unidentified] [data-open-spawned-child]').tap();
    await expect.poll(async () => await screen.page.locator('[data-tail]').textContent() ?? '')
      .toContain('Unattributed native activity fixture.');
    await screen.shot('unattributed-native-activity');
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator('[data-session-pane="spawned"]').waitFor();
    await screen.page.locator('[data-spawned-edit]').tap();
    await screen.page.locator(`[data-bulk-select="${nativeId}"]`).tap();
    expect(await screen.page.locator(`[data-bulk-select="${nativeId}"]`).isChecked()).toBe(true);
    await screen.shot('spawned-bulk-selection');
  });
}, 300_000);
