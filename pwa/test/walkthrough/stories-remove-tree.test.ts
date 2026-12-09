// @vitest-environment jsdom
import { createHash } from 'node:crypto';
import { spawn } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { expect, test } from 'vitest';
import { MAX_IDS_PER_REQUEST } from '../../src/model/bulk-removal.js';
import { binariesBuilt, FAKE_HARNESS } from './server.js';
import type { Stack } from './server.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { story } from './story.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));
type Seed = { agent: string; state?: string; parentAgent?: string };

function nativeId(owner: string, session: string, agent: string): string {
  const hash = createHash('sha256');
  for (const part of [owner, session, agent]) {
    const bytes = Buffer.from(part); const size = Buffer.alloc(8);
    size.writeBigUInt64BE(BigInt(bytes.length)); hash.update(size); hash.update(bytes);
  }
  return `native-${hash.digest('hex')}`;
}

async function seedTree(stack: Stack, owner: string, seeds: Seed[]): Promise<Record<string, string>> {
  let ids: Record<string, string> = {};
  await stack.withControlPlaneStopped(({ registryPath, traceDir }) => {
    const registry = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, { session_id?: string }>;
    const session = registry[owner]?.session_id;
    if (!session) throw new Error(`owner ${owner} has no session id`);
    ids = Object.fromEntries(seeds.map((seed) => [seed.agent, nativeId(owner, session, seed.agent)]));
    const control = path.join(traceDir, 'control'); mkdirSync(control, { recursive: true });
    const storePath = path.join(control, 'native.json');
    const store = (() => { try { return JSON.parse(readFileSync(storePath, 'utf8')); }
      catch { return { records: {} }; } })() as { records: Record<string, unknown> };
    const now = Date.now();
    seeds.forEach((seed, index) => {
      const id = ids[seed.agent]!;
      store.records[id] = {
        key: { execution_owner_id: owner, harness_session_id: session, native_agent_id: seed.agent },
        parent_thread_id: seed.parentAgent ?? session, display_name_hint: seed.agent,
        model_id: id, generation: 1, source_cursor: index, scope: 'owner-unit',
        state: seed.state ?? 'completed', capabilities: { direct_input: false,
          cooperative_cancel: false, context_usage: false, model_selection: false,
          compaction: false, file_root: false }, tombstoned: false,
        created_at: now + index, updated_at: now + index,
      };
    });
    writeFileSync(storePath, `${JSON.stringify(store, null, 2)}\n`);
  });
  return ids;
}

async function stoppedOwner(stack: Stack, name: string, seeds: Seed[]) {
  const owner = await stack.startResident(name);
  await stack.waitForResidentSession(owner);
  const ids = await seedTree(stack, owner, seeds);
  const phone = new Phone(stack); await phone.open();
  await phone.until('owner is listed', () => phone.$(`[data-resident-open="${owner}"]`), 10_000);
  phone.openResident(owner);
  await phone.until('Stop is available', () => phone.$('[data-stop]'), 10_000);
  phone.slide('[data-stop]');
  await phone.until('owner is stopped in the registry', () => stack.registryState(owner) === 'stopped', 25_000);
  await phone.until('header removal becomes available', () => phone.$('[data-session-remove]'), 10_000);
  return { owner, ids, phone };
}

function forgetManyAcks(phone: Phone) {
  return phone.frames('control').filter((frame) => frame.type === 'forget_many_ack');
}

runIf('remove-tree-from-header', async () => {
  await story('remove-tree-header', async (stack) => {
    const { owner, ids, phone } = await stoppedOwner(stack, 'remove-tree-header', [
      { agent: 'outer' }, { agent: 'inner', parentAgent: 'outer' },
    ]);
    phone.tap('[data-session-remove]');
    await phone.until('the complete walk opens confirmation', () => phone.$('[data-confirm-forget]'), 20_000);
    expect(phone.$('[data-confirm-forget]')?.textContent)
      .toContain('This also removes 2 finished sub-agents.');
    phone.tap('[data-confirm-yes]');
    await phone.until('the root is removed', () => stack.registryState(owner) === 'absent', 25_000);
    await phone.until('the tree removal acknowledgement arrives', () => forgetManyAcks(phone).length >= 1);
    const results = forgetManyAcks(phone).flatMap((frame) =>
      ((frame.body as { results?: Array<{ model_id: string }> }).results ?? []).map((result) => result.model_id));
    expect(results).toEqual(expect.arrayContaining([ids.outer!, ids.inner!, owner]));
    await phone.until('tree removal returns to landing', () => phone.$('[data-workspaces-shell]'));
    await phone.until('the retired tree leaves the activity map',
      () => !phone.$(`[data-resident-open="${owner}"]`));
    expect(phone.$('[data-forget-result]')).toBeNull();
  });
}, 150_000);

runIf('remove-tree-from-landing', async () => {
  await story('remove-tree-landing', async (stack) => {
    const { owner, phone } = await stoppedOwner(stack, 'remove-tree-landing', [
      { agent: 'outer' }, { agent: 'inner', parentAgent: 'outer' },
    ]);
    phone.tap('[data-back]');
    await phone.until('landing is back', () => phone.$('[data-workspaces-shell]'), 10_000);
    phone.tap('[data-edit-residents]'); phone.tap(`[data-bulk-select="${owner}"]`);
    phone.tap('[data-forget-many]');
    await phone.until('landing confirms after its walk', () => phone.$('[data-bulk-confirmation]'), 20_000);
    expect(phone.$('[data-bulk-confirmation]')?.textContent)
      .toContain('This also removes 2 finished sub-agents.');
    phone.tap('[data-bulk-confirm-send]');
    await phone.until('landing tree is gone', () => stack.registryState(owner) === 'absent', 25_000);
  });
}, 150_000);

runIf('remove-tree-over-several-batches', async () => {
  await story('remove-tree-batches', async (stack) => {
    const seeds = Array.from({ length: MAX_IDS_PER_REQUEST + 1 }, (_, index) => ({
      agent: `child-${String(index).padStart(3, '0')}`,
    }));
    const { owner, phone } = await stoppedOwner(stack, 'remove-tree-batches', seeds);
    phone.tap('[data-session-remove]');
    await phone.until('all hidden rows are walked', () => phone.$('[data-confirm-forget]'), 40_000);
    expect(phone.$('[data-confirm-forget]')?.textContent)
      .toContain(`This also removes ${MAX_IDS_PER_REQUEST + 1} finished sub-agents.`);
    phone.tap('[data-confirm-yes]');
    await phone.until('multi-batch root is gone', () => stack.registryState(owner) === 'absent', 40_000);
    await phone.until('both removal batches are acknowledged', () => forgetManyAcks(phone).length >= 2);
    const acks = forgetManyAcks(phone);
    expect(acks.length).toBeGreaterThanOrEqual(2);
    for (const ack of acks) {
      expect((ack.body as { results: unknown[] }).results.length).toBeLessThanOrEqual(MAX_IDS_PER_REQUEST);
    }
  });
}, 240_000);

runIf('remove-tree-root-refused', async () => {
  await story('remove-tree-root-refused', async (stack) => {
    const { owner, ids, phone } = await stoppedOwner(stack, 'remove-tree-refused', [{ agent: 'child' }]);
    const registry = JSON.parse(readFileSync(path.join(stack.dir, 'residents.json'), 'utf8')) as Record<string, { session_id?: string }>;
    const terminal = spawn(FAKE_HARNESS, ['--resume', registry[owner]!.session_id!, '--hold-open'], { stdio: 'ignore' });
    try {
      phone.tap('[data-session-remove]');
      await phone.until('confirmation opens', () => phone.$('[data-confirm-forget]'), 20_000);
      phone.tap('[data-confirm-yes]');
      await phone.until('root refusal is shown in header', () => phone.$('[data-forget-result="in-use"]'), 25_000);
      expect(stack.registryState(owner)).toBe('stopped');
      const results = forgetManyAcks(phone).flatMap((frame) =>
        (frame.body as { results: Array<{ model_id: string; result: string }> }).results);
      expect(results).toContainEqual({ model_id: ids.child!, result: 'forgotten' });
      expect(results).toContainEqual({ model_id: owner, result: 'in-use' });
    } finally { terminal.kill('SIGKILL'); }
  });
}, 180_000);

runIf('remove-tree-link-lost-during-walk', async () => {
  await story('remove-tree-link-lost', async (stack) => {
    const { owner, phone } = await stoppedOwner(stack, 'remove-tree-link-lost', [
      { agent: 'outer' }, { agent: 'inner', parentAgent: 'outer' },
    ]);
    phone.tap('[data-session-remove]');
    phone.dropLink();
    await phone.until('link is reconnecting', () => phone.connectionState() === 'reconnecting', 10_000);
    expect(phone.$('[data-confirm-forget]')).toBeNull();
    expect(forgetManyAcks(phone)).toHaveLength(0);
    expect(stack.registryState(owner)).toBe('stopped');
    await phone.until('link returns without restoring confirmation', () =>
      phone.connectionState() === 'live' && phone.$('[data-session-remove]') !== null, 25_000);
    expect(phone.$('[data-confirm-forget]')).toBeNull();
  });
}, 150_000);
