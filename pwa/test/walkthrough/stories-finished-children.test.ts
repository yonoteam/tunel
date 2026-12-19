// @vitest-environment jsdom
// Exercise paging and rendering through real daemons and phone connections.
// Seed durable native records for exact tree shapes. Harness replay tests
// separately cover native ingestion.
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const required = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, required));

type NativeSeed = { agent: string; name: string; state: string; parentAgent?: string };

function nativeId(ownerId: string, sessionId: string, agent: string): string {
  const hash = createHash('sha256');
  for (const component of [ownerId, sessionId, agent]) {
    const bytes = Buffer.from(component);
    const size = Buffer.alloc(8); size.writeBigUInt64BE(BigInt(bytes.length));
    hash.update(size); hash.update(bytes);
  }
  return `native-${hash.digest('hex')}`;
}

async function seedNative(stack: Parameters<Parameters<typeof story>[1]>[0], ownerId: string, seeds: NativeSeed[]) {
  let ids: Record<string, string> = {};
  await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
    const registry = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, any>;
    const sessionId = registry[ownerId]?.session_id as string | undefined;
    if (!sessionId) throw new Error(`owner ${ownerId} has no harness session`);
    ids = Object.fromEntries(seeds.map((seed) => [seed.agent, nativeId(ownerId, sessionId, seed.agent)]));
    const control = path.join(traceDir, 'control');
    mkdirSync(control, { recursive: true });
    const storePath = path.join(control, 'native.json');
    const store = (() => {
      try { return JSON.parse(readFileSync(storePath, 'utf8')) as { records: Record<string, any> }; }
      catch { return { records: {} }; }
    })();
    const now = Date.now();
    for (const seed of seeds) {
      const id = ids[seed.agent]!;
      store.records[id] = {
        key: { execution_owner_id: ownerId, harness_session_id: sessionId, native_agent_id: seed.agent },
        parent_thread_id: seed.parentAgent ?? sessionId,
        display_name_hint: seed.name,
        model_id: id,
        generation: 1,
        source_cursor: 0,
        scope: 'owner-unit',
        state: seed.state,
        capabilities: { direct_input: false, cooperative_cancel: false, context_usage: false,
          model_selection: false, compaction: false, file_root: false },
        tombstoned: false,
        created_at: now,
        updated_at: now,
      };
    }
    writeFileSync(storePath, `${JSON.stringify(store, null, 2)}\n`);
  });
  return ids;
}

async function openOwner(stack: Parameters<Parameters<typeof story>[1]>[0], ownerId: string) {
  const phone = new Phone(stack);
  await phone.open();
  await phone.until('the owner is listed', () => phone.$(`[data-model="${ownerId}"]`), 10000);
  phone.openResident(ownerId);
  await phone.until('the owner session is open', () => phone.$(`[data-session="${ownerId}"]`), 10000);
  phone.tap('[data-session-pane="spawned"]');
  return phone;
}

async function startOwner(stack: Parameters<Parameters<typeof story>[1]>[0], name: string): Promise<string> {
  const owner = await stack.startResident(name);
  await stack.waitForResidentSession(owner);
  return owner;
}

function listFinished(phone: Phone): void {
  phone.tap('[data-finished-children] button');
}

runIf('finished-count-row', async () => {
  await story('finished-count', async (stack) => {
    const owner = await startOwner(stack, 'finished-count-owner');
    await seedNative(stack, owner, [
      { agent: 'done-a', name: 'Done A', state: 'completed' },
      { agent: 'done-b', name: 'Done B', state: 'failed' },
    ]);
    const phone = await openOwner(stack, owner);
    await phone.until('the count row appears', () => phone.$('[data-finished-children]'), 10000);
    expect(phone.$('[data-finished-children]')?.textContent).toContain('2 finished, 1 failed');
    expect(phone.$('[data-finished-children]')?.textContent).toContain('Tap to list them.');
    expect(phone.all('[data-spawned-child]')).toHaveLength(0);
  });
}, 90000);

runIf('finished-listed-and-paged', async () => {
  await story('finished-paged', async (stack) => {
    const owner = await startOwner(stack, 'finished-paged-owner');
    const seeds = Array.from({ length: 158 }, (_, index) => ({
      agent: `paged-${String(index).padStart(3, '0')}`,
      name: `Paged finished child ${String(index).padStart(3, '0')} with enough identity text for a real byte-bounded page`,
      state: index < 6 ? 'failed' : 'completed',
    }));
    await seedNative(stack, owner, seeds);
    const phone = await openOwner(stack, owner);
    await phone.until('the count row appears', () => phone.$('[data-finished-children]'), 10000);
    expect(phone.$('[data-finished-children]')?.textContent).toContain('158 finished, 6 failed');
    listFinished(phone);
    await phone.until('the first page and continuation arrive', () => {
      const listed = phone.all('[data-spawned-child]').length;
      return listed > 0 && listed < 158 && phone.$('[data-finished-children]')?.textContent?.includes(`Showing ${listed}. Tap for more.`);
    }, 20000);
    const firstPage = phone.all('[data-spawned-child]').length;
    for (let page = 2; page <= 10 && phone.all('[data-spawned-child]').length < 158; page += 1) {
      const before = phone.all('[data-spawned-child]').length;
      listFinished(phone);
      await phone.until(`finished page ${page} arrives`, () => phone.all('[data-spawned-child]').length > before, 20000);
    }
    expect(phone.all('[data-spawned-child]')).toHaveLength(158);
    expect(phone.all('[data-spawned-child]').length).toBeGreaterThan(firstPage);
    expect(phone.$('[data-finished-children]')?.textContent).not.toContain('Tap for more.');
  });
}, 120000);

runIf('finished-child-opened-and-back', async () => {
  await story('finished-open-back', async (stack) => {
    const owner = await startOwner(stack, 'finished-open-owner');
    const ids = await seedNative(stack, owner, [{ agent: 'open-child', name: 'Open child', state: 'completed' }]);
    const phone = await openOwner(stack, owner);
    await phone.until('the count row appears', () => phone.$('[data-finished-children]'), 10000);
    listFinished(phone);
    await phone.until('the fetched child appears', () => phone.$(`[data-open-spawned-child="${ids['open-child']}"]`), 10000);
    phone.tap(`[data-open-spawned-child="${ids['open-child']}"]`);
    await phone.until('the fetched child opens', () => phone.$(`[data-session="${ids['open-child']}"]`), 10000);
    phone.tap('[data-back]');
    await phone.until('Back restores the owner Spawned pane', () =>
      phone.$(`[data-session="${owner}"] [data-session-pane="spawned"][aria-selected="true"]`), 10000);
    expect(phone.$(`[data-open-spawned-child="${ids['open-child']}"]`)).not.toBeNull();
  });
}, 90000);

runIf('a-child-finishes-while-open', async () => {
  await story('finishes-open', async (stack) => {
    const owner = await startOwner(stack, 'finish-open-owner');
    const ids = await seedNative(stack, owner, [{ agent: 'changing-child', name: 'Changing child', state: 'running' }]);
    const child = ids['changing-child']!;
    const phone = await openOwner(stack, owner);
    await phone.until('the running child appears', () => phone.$(`[data-open-spawned-child="${child}"]`), 10000);
    phone.tap(`[data-open-spawned-child="${child}"]`);
    await phone.until('the child is open and running', () =>
      phone.$(`[data-session="${child}"]`)?.getAttribute('data-mode') === 'running', 10000);
    const modes: string[] = [];
    const observer = new MutationObserver(() => {
      const mode = phone.$(`[data-session="${child}"]`)?.getAttribute('data-mode');
      if (mode && modes.at(-1) !== mode) modes.push(mode);
    });
    observer.observe(phone.root, { subtree: true, childList: true, attributes: true, attributeFilter: ['data-mode'] });
    await seedNative(stack, owner, [{ agent: 'changing-child', name: 'Changing child', state: 'completed' }]);
    await phone.until('the open child is replaced by its fetched terminal row', () =>
      phone.$(`[data-session="${child}"]`)?.getAttribute('data-mode') === 'stopped'
      && phone.$(`[data-session="${child}"] [data-state]`)?.getAttribute('data-state') === 'completed', 20000);
    observer.disconnect();
    const afterRunning = modes.slice(modes.indexOf('running') + 1);
    expect(afterRunning.at(-1)).toBe('stopped');
    expect(afterRunning).not.toContain('running');
    phone.tap('[data-back]');
    await phone.until('Back returns to Spawned', () =>
      phone.$(`[data-session="${owner}"] [data-session-pane="spawned"][aria-selected="true"]`), 10000);
  });
}, 120000);

runIf('nested-finished-children', async () => {
  await story('nested-finished', async (stack) => {
    const owner = await startOwner(stack, 'nested-finished-owner');
    const ids = await seedNative(stack, owner, [
      { agent: 'outer', name: 'Finished outer', state: 'completed' },
      { agent: 'inner', name: 'Finished inner', state: 'completed', parentAgent: 'outer' },
    ]);
    const phone = await openOwner(stack, owner);
    await phone.until('the owner count appears', () => phone.$('[data-finished-children]'), 10000);
    listFinished(phone);
    await phone.until('the outer child is listed', () => phone.$(`[data-open-spawned-child="${ids.outer}"]`), 10000);
    phone.tap(`[data-open-spawned-child="${ids.outer}"]`);
    await phone.until('the outer child opens', () => phone.$(`[data-session="${ids.outer}"]`), 10000);
    phone.tap(`[data-session="${ids.outer}"] [data-session-pane="spawned"]`);
    await phone.until('the nested count appears', () => phone.$('[data-finished-children]'), 10000);
    expect(phone.$('[data-finished-children]')?.textContent).toContain('1 finished');
    phone.tap('[data-edit-residents]');
    expect(phone.$(`[data-bulk-select="${ids.outer}"]`)).toBeNull();
    phone.tap('[data-forget-many]');
    listFinished(phone);
    await phone.until('the nested child is listed', () => phone.$(`[data-open-spawned-child="${ids.inner}"]`), 10000);
  });
}, 120000);

runIf('finished-with-unknown-descendant-stays-live', async () => {
  await story('unknown-stays-live', async (stack) => {
    const owner = await startOwner(stack, 'unknown-descendant-owner');
    const ids = await seedNative(stack, owner, [
      { agent: 'outer', name: 'Finished but visible', state: 'completed' },
      { agent: 'unknown-inner', name: 'Unknown inner', state: 'unknown', parentAgent: 'outer' },
    ]);
    const phone = await openOwner(stack, owner);
    await phone.until('the terminal parent stays in the live map', () => phone.$(`[data-open-spawned-child="${ids.outer}"]`), 10000);
    expect(phone.$('[data-finished-children]')).toBeNull();
  });
}, 90000);

runIf('second-device-removes-a-hidden-grandchild', async () => {
  await story('second-removes-grandchild', async (stack) => {
    const owner = await startOwner(stack, 'second-device-owner');
    const ids = await seedNative(stack, owner, [
      { agent: 'outer', name: 'Outer child', state: 'completed' },
      { agent: 'grandchild', name: 'Grandchild to remove', state: 'completed', parentAgent: 'outer' },
    ]);
    const first = await openOwner(stack, owner);
    await first.until('the owner count appears', () => first.$('[data-finished-children]'), 10000);
    listFinished(first);
    await first.until('the outer is listed', () => first.$(`[data-open-spawned-child="${ids.outer}"]`), 10000);
    first.tap(`[data-open-spawned-child="${ids.outer}"]`);
    first.tap(`[data-session="${ids.outer}"] [data-session-pane="spawned"]`);
    await first.until('the nested count appears', () => first.$('[data-finished-children]'), 10000);
    listFinished(first);
    await first.until('the grandchild is listed', () => first.$(`[data-open-spawned-child="${ids.grandchild}"]`), 10000);
    const listAsksBeforeRemoval = first.finishedRequestCount('list');

    const second = await openOwner(stack, owner);
    await second.until('the second phone has the owner count', () => second.$('[data-finished-children]'), 10000);
    listFinished(second);
    await second.until('the second phone lists the outer', () => second.$(`[data-open-spawned-child="${ids.outer}"]`), 10000);
    second.tap(`[data-open-spawned-child="${ids.outer}"]`);
    second.tap(`[data-session="${ids.outer}"] [data-session-pane="spawned"]`);
    await second.until('the second phone has the nested count', () => second.$('[data-finished-children]'), 10000);
    listFinished(second);
    await second.until('the second phone lists the grandchild', () => second.$(`[data-open-spawned-child="${ids.grandchild}"]`), 10000);
    second.tap(`[data-open-spawned-child="${ids.grandchild}"]`);
    await second.until('the leaf has a Remove action', () => second.$('[data-session-remove]'), 10000);
    second.tap('[data-session-remove]');
    await second.until('the confirmation appears', () => second.$('[data-confirm-forget]'), 10000);
    const refresh = first.watchFinishedRemoval(ids.outer!, owner);
    const outcome = () => second.forgetOutcome(ids.grandchild!);
    expect(first.$(`[data-session="${ids.outer}"] [data-session-pane="spawned"][aria-selected="true"]`))
      .not.toBeNull();
    second.tap('[data-confirm-yes]');
    try {
      await first.until('the changed generation re-lists the open Spawned pane', () =>
        first.finishedRequestCount('list') > listAsksBeforeRemoval && refresh().complete
        && outcome() === 'forgotten', 20000);
      await first.until('the first phone re-walk removes the grandchild', () =>
        first.$(`[data-session="${ids.outer}"] [data-native-read-only-slot]:not([hidden]) [data-native-read-only]`)
        && first.$(`[data-session="${ids.outer}"] [data-spawned-pane][hidden]`)
        && first.$(`[data-open-spawned-child="${ids.grandchild}"]`) === null
        && first.$('[data-finished-children]') === null, 25000);
    } catch (error) {
      throw new Error(`${error}\n${JSON.stringify({ ...refresh(), removal: outcome() })}`, { cause: error });
    }
  });
}, 150000);

runIf('reconnect-with-a-finished-child-open', async () => {
  await story('reconnect-finished-open', async (stack) => {
    const owner = await startOwner(stack, 'reconnect-child-owner');
    const ids = await seedNative(stack, owner, [{ agent: 'reconnect-child', name: 'Reconnect child', state: 'completed' }]);
    const child = ids['reconnect-child']!;
    const phone = await openOwner(stack, owner);
    await phone.until('the count appears', () => phone.$('[data-finished-children]'), 10000);
    listFinished(phone);
    await phone.until('the child is listed', () => phone.$(`[data-open-spawned-child="${child}"]`), 10000);
    phone.tap(`[data-open-spawned-child="${child}"]`);
    await phone.until('the fetched child is open', () => phone.$(`[data-session="${child}"]`), 10000);
    const idsAsksBefore = phone.finishedRequestCount('ids');
    phone.dropLink();
    await phone.until('the link enters reconnecting', () => phone.connectionState() === 'reconnecting', 10000);
    await phone.until('the link returns', () => phone.connectionState() === 'live', 20000);
    await phone.until('the open child is asked for again after reconnect', () =>
      phone.finishedRequestCount('ids') > idsAsksBefore, 20000);
    await phone.until('the open child is refetched after reconnect', () =>
      phone.$(`[data-session="${child}"]`)?.getAttribute('data-mode') === 'stopped', 20000);
    phone.tap('[data-back]');
    await phone.until('Back restores the owner Spawned pane', () =>
      phone.$(`[data-session="${owner}"] [data-session-pane="spawned"][aria-selected="true"]`), 10000);
  });
}, 120000);
