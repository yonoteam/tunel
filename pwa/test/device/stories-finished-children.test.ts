// Finished-child count, paging and nesting in real WebKit at iPhone metrics.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import type { Stack } from '../walkthrough/server.js';

afterEach(async () => { await teardownLiveDeviceStory(); });
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

type Seed = { agent: string; name: string; state: string; parentAgent?: string };

function nativeId(ownerId: string, sessionId: string, agent: string): string {
  const hash = createHash('sha256');
  for (const component of [ownerId, sessionId, agent]) {
    const bytes = Buffer.from(component);
    const size = Buffer.alloc(8); size.writeBigUInt64BE(BigInt(bytes.length));
    hash.update(size); hash.update(bytes);
  }
  return `native-${hash.digest('hex')}`;
}

async function ownerWithNative(stack: Stack, name: string, seeds: Seed[]): Promise<{ owner: string; ids: Record<string, string> }> {
  const owner = await stack.startResident(name);
  const registryPath = path.join(stack.dir, 'residents.json');
  await expect.poll(() => {
    const registry = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, any>;
    return registry[owner]?.session_id;
  }, { timeout: 30_000 }).toBeTruthy();
  let ids: Record<string, string> = {};
  await stack.withControlPlaneStopped(({ registryPath: stoppedRegistry, traceDir }) => {
    const registry = JSON.parse(readFileSync(stoppedRegistry, 'utf8')) as Record<string, any>;
    const sessionId = registry[owner].session_id as string;
    ids = Object.fromEntries(seeds.map((seed) => [seed.agent, nativeId(owner, sessionId, seed.agent)]));
    const control = path.join(traceDir, 'control');
    mkdirSync(control, { recursive: true });
    const storePath = path.join(control, 'native.json');
    const store = (() => {
      try { return JSON.parse(readFileSync(storePath, 'utf8')) as { records: Record<string, any> }; }
      catch { return { records: {} }; }
    })();
    const now = Date.now();
    seeds.forEach((seed, index) => {
      const id = ids[seed.agent]!;
      store.records[id] = {
        key: { execution_owner_id: owner, harness_session_id: sessionId, native_agent_id: seed.agent },
        parent_thread_id: seed.parentAgent ?? sessionId,
        display_name_hint: seed.name,
        model_id: id,
        generation: 1,
        source_cursor: index,
        scope: 'owner-unit',
        state: seed.state,
        capabilities: { direct_input: false, cooperative_cancel: false, context_usage: false,
          model_selection: false, compaction: false, file_root: false },
        tombstoned: false,
        created_at: now + index,
        updated_at: now + index,
      };
    });
    writeFileSync(storePath, `${JSON.stringify(store, null, 2)}\n`);
  });
  return { owner, ids };
}

async function openSpawned(stack: Stack, screen: Parameters<Parameters<typeof deviceStory>[1]>[1], owner: string) {
  await screen.open();
  const page = screen.page;
  expect(page.viewportSize()).toEqual({ width: 414, height: 896 });
  await page.locator(`[data-resident-open="${owner}"]`).tap();
  await page.locator('[data-session-pane="spawned"]').tap();
  return page;
}

runIf('the finished count row matches the normal Spawned row geometry', async () => {
  await deviceStory('finished-count-row', async (stack, screen) => {
    const { owner, ids } = await ownerWithNative(stack, 'count-row-owner', [
      { agent: 'live', name: 'Live native child', state: 'running' },
      { agent: 'done', name: 'Finished native child', state: 'completed' },
      { agent: 'failed', name: 'Failed native child', state: 'failed' },
    ]);
    const page = await openSpawned(stack, screen, owner);
    const live = page.locator(`[data-spawned-child="${ids.live}"]`);
    const count = page.locator('[data-finished-children]');
    await live.waitFor();
    await count.waitFor();
    expect(await count.innerText()).toContain('2 finished, 1 failed');
    expect(await count.innerText()).toContain('Tap to list them.');
    const geometry = await page.evaluate(({ liveId }) => {
      const liveRow = document.querySelector(`[data-spawned-child="${liveId}"]`)!.getBoundingClientRect();
      const countRow = document.querySelector('[data-finished-children]')!.getBoundingClientRect();
      return { liveBottom: liveRow.bottom, liveHeight: liveRow.height,
        countTop: countRow.top, countHeight: countRow.height };
    }, { liveId: ids.live! });
    expect(geometry.countTop).toBeGreaterThanOrEqual(geometry.liveBottom);
    expect(Math.abs(geometry.countHeight - geometry.liveHeight)).toBeLessThanOrEqual(1);
    await screen.assertNoOverflow();
    await page.evaluate(() => {
      const app = document.querySelector('#app') as HTMLElement;
      const pane = document.querySelector('[data-spawned-pane]') as HTMLElement;
      app.scrollTop = 0;
      pane.scrollTop = 0;
      document.scrollingElement!.scrollTop = 0;
      window.scrollTo(0, 0);
    });
    await screen.nextFrame();
    const segmented = await page.locator('[data-session-pane-switch]').boundingBox();
    expect(segmented).not.toBeNull();
    expect(segmented!.y).toBeGreaterThanOrEqual(0);
    expect(segmented!.y + segmented!.height).toBeLessThanOrEqual(896);
    const shot = await screen.shot('finished-count-row', { fullPage: false });
    console.log(`WebKit screenshot: ${shot}`);
  }, {}, { device: 'iPhone XR' });
}, 180_000);

runIf('the finished listing follows every byte-bounded page', async () => {
  await deviceStory('finished-paged-list', async (stack, screen) => {
    const seeds = Array.from({ length: 158 }, (_, index) => ({
      agent: `paged-${String(index).padStart(3, '0')}`,
      name: `Paged finished child ${String(index).padStart(3, '0')} with enough identity text for byte paging`,
      state: index < 6 ? 'failed' : 'completed',
    }));
    const { owner } = await ownerWithNative(stack, 'paged-list-owner', seeds);
    const page = await openSpawned(stack, screen, owner);
    await page.locator('[data-finished-children] button').tap();
    await expect.poll(async () => await page.locator('[data-spawned-child]').count(), { timeout: 30_000 })
      .toBeGreaterThan(0);
    const firstCount = await page.locator('[data-spawned-child]').count();
    expect(firstCount).toBeLessThan(158);
    expect(await page.locator('[data-finished-children]').innerText()).toContain(`Showing ${firstCount}. Tap for more.`);
    await page.evaluate(() => {
      (document.activeElement as HTMLElement | null)?.blur();
      const pane = document.querySelector('[data-spawned-pane]')!;
      pane.scrollTop = pane.scrollHeight;
      document.scrollingElement!.scrollTop = 0;
      window.scrollTo(0, 0);
    });
    await screen.nextFrame();
    await page.evaluate(() => { document.scrollingElement!.scrollTop = 0; window.scrollTo(0, 0); });
    expect(await page.evaluate(() => window.scrollY)).toBe(0);
    const firstShot = await screen.shot('finished-paged-first', { fullPage: false });
    for (let pageNumber = 2; pageNumber <= 10 && await page.locator('[data-spawned-child]').count() < 158; pageNumber += 1) {
      const before = await page.locator('[data-spawned-child]').count();
      await page.locator('[data-finished-children] button').tap();
      await expect.poll(async () => await page.locator('[data-spawned-child]').count(), { timeout: 30_000 })
        .toBeGreaterThan(before);
    }
    expect(await page.locator('[data-spawned-child]').count()).toBe(158);
    expect(await page.locator('[data-finished-children]').innerText()).not.toContain('Tap for more.');
    await screen.assertNoOverflow();
    await page.evaluate(() => {
      (document.activeElement as HTMLElement | null)?.blur();
      const pane = document.querySelector('[data-spawned-pane]')!;
      pane.scrollTop = pane.scrollHeight;
      document.scrollingElement!.scrollTop = 0;
      window.scrollTo(0, 0);
    });
    await screen.nextFrame();
    await page.evaluate(() => { document.scrollingElement!.scrollTop = 0; window.scrollTo(0, 0); });
    expect(await page.evaluate(() => window.scrollY)).toBe(0);
    const finalShot = await screen.shot('finished-paged-complete', { fullPage: false });
    console.log(`WebKit screenshots: ${firstShot} ${finalShot}`);
  }, {}, { device: 'iPhone XR' });
}, 240_000);

runIf('a listed finished child can list its own finished child', async () => {
  await deviceStory('finished-nested-list', async (stack, screen) => {
    const { owner, ids } = await ownerWithNative(stack, 'nested-list-owner', [
      { agent: 'outer', name: 'Finished outer child', state: 'completed' },
      { agent: 'inner', name: 'Finished nested child', state: 'completed', parentAgent: 'outer' },
    ]);
    const page = await openSpawned(stack, screen, owner);
    await page.locator('[data-finished-children] button').tap();
    await page.locator(`[data-open-spawned-child="${ids.outer}"]`).tap();
    await page.locator(`[data-session="${ids.outer}"]`).waitFor();
    await page.locator(`[data-session="${ids.outer}"] [data-session-pane="spawned"]`).tap();
    const nestedCount = page.locator('[data-finished-children]');
    await nestedCount.waitFor();
    expect(await nestedCount.innerText()).toContain('1 finished');
    expect(await nestedCount.innerText()).toContain('Tap to list them.');
    await nestedCount.locator('button').tap();
    await page.locator(`[data-open-spawned-child="${ids.inner}"]`).waitFor();
    await screen.assertNoOverflow();
    const shot = await screen.shot('finished-nested-listed', { fullPage: false });
    console.log(`WebKit screenshot: ${shot}`);
  }, {}, { device: 'iPhone XR' });
}, 180_000);
