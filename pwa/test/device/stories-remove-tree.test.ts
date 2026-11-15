// Complete-tree removal confirmations in real WebKit at Home Screen metrics.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { afterEach, expect, test } from 'vitest';
import type { Stack } from '../walkthrough/server.js';
import { deviceCanRun } from './prerequisites.js';
import { deviceReady, deviceStory, teardownLiveDeviceStory } from './screen.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

function nativeId(owner: string, session: string, agent: string): string {
  const hash = createHash('sha256');
  for (const part of [owner, session, agent]) {
    const bytes = Buffer.from(part); const size = Buffer.alloc(8);
    size.writeBigUInt64BE(BigInt(bytes.length)); hash.update(size); hash.update(bytes);
  }
  return `native-${hash.digest('hex')}`;
}

async function ownerWithFinished(stack: Stack, name: string): Promise<string> {
  const owner = await stack.startResident(name);
  await stack.emitRecord(owner, 'remove-tree-device-fixture-ready');
  await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
    const registry = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, { session_id?: string }>;
    const session = registry[owner]!.session_id!;
    const control = path.join(traceDir, 'control'); mkdirSync(control, { recursive: true });
    const storePath = path.join(control, 'native.json');
    const store = { records: {} as Record<string, unknown> }; const now = Date.now();
    ['first-finished', 'second-finished'].forEach((agent, index) => {
      const id = nativeId(owner, session, agent);
      store.records[id] = {
        key: { execution_owner_id: owner, harness_session_id: session, native_agent_id: agent },
        parent_thread_id: session, display_name_hint: agent, model_id: id,
        generation: 1, source_cursor: index, scope: 'owner-unit', state: 'completed',
        capabilities: { direct_input: false, cooperative_cancel: false, context_usage: false,
          model_selection: false, compaction: false, file_root: false },
        tombstoned: false, created_at: now + index, updated_at: now + index,
      };
    });
    writeFileSync(storePath, `${JSON.stringify(store, null, 2)}\n`);
  });
  return owner;
}

async function stopFromConversation(
  stack: Stack, screen: Parameters<Parameters<typeof deviceStory>[1]>[1], owner: string,
) {
  const page = screen.page;
  await page.locator(`[data-resident-open="${owner}"]`).tap();
  await page.locator('[data-stop]').waitFor();
  await screen.slide('[data-stop]');
  await expect.poll(() => stack.registryState(owner), { timeout: 30_000 }).toBe('stopped');
  await page.locator('[data-session-remove]').waitFor();
}

runIf('header tree confirmation names every finished sub-agent', async () => {
  await deviceStory('remove-tree-header-confirmation', async (stack, screen) => {
    const owner = await ownerWithFinished(stack, 'remove-tree-header-device');
    await screen.open();
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
    await stopFromConversation(stack, screen, owner);
    await screen.page.locator('[data-session-remove]').tap();
    const confirmation = screen.page.locator('[data-confirm-forget]');
    await confirmation.waitFor();
    expect(await confirmation.innerText()).toContain('This also removes 2 finished sub-agents.');
    expect(await screen.page.locator('[data-finished-removal-count]').boundingBox()).not.toBeNull();
    await screen.assertNoOverflow();
    const shot = await screen.shot('remove-tree-header-confirmation', { fullPage: false });
    console.log(`WebKit screenshot: ${shot}`);
  }, {}, { device: 'iPhone XR' });
}, 180_000);

runIf('landing tree confirmation names every finished sub-agent', async () => {
  await deviceStory('remove-tree-landing-confirmation', async (stack, screen) => {
    const owner = await ownerWithFinished(stack, 'remove-tree-landing-device');
    await screen.open();
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
    await stopFromConversation(stack, screen, owner);
    await screen.page.locator('[data-back]').tap();
    await screen.page.locator('[data-edit-residents]').tap();
    await screen.page.locator(`[data-bulk-select="${owner}"]`).tap();
    await screen.page.locator('[data-forget-many]').tap();
    const confirmation = screen.page.locator('[data-bulk-confirmation]');
    await confirmation.waitFor();
    expect(await confirmation.innerText()).toContain('This also removes 2 finished sub-agents.');
    expect(await screen.page.locator('[data-finished-removal-count]').boundingBox()).not.toBeNull();
    await screen.assertNoOverflow();
    const shot = await screen.shot('remove-tree-landing-confirmation', { fullPage: false });
    console.log(`WebKit screenshot: ${shot}`);
  }, {}, { device: 'iPhone XR' });
}, 180_000);
