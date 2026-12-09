// @vitest-environment jsdom
import { test, expect } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { added, demand, keys, openAtNewest, start } from './history-demand.js';
import { walkthroughCanRun } from './prerequisites.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

async function untilStored(stack: Stack, modelId: string, prompt: string): Promise<void> {
  const file = path.join(stack.dir, 'traces', `trace%2F${modelId}.jsonl`);
  await until(`the store holds the end of "${prompt}"`,
    () => existsSync(file) && readFileSync(file, 'utf8').includes(`"result":"echo: ${prompt}"`), 60_000);
}

async function longConversation(stack: Stack, name: string) {
  const modelId = await stack.startResident(name);
  await stack.waitForResidentSession(modelId);
  await stack.emitRecord(modelId, 'work-a-long-time');
  await untilStored(stack, modelId, 'work-a-long-time');
  const phone = new Phone(stack);
  await phone.open();
  await openAtNewest(phone, modelId, 'turn-40-reply');
  return { phone, modelId };
}

runIf('two phones keep independent positions in mixed stored history', async () => {
  await story('load-more-real-shape', async (stack) => {
    const { phone, modelId } = await longConversation(stack, 'lambda');
    const before = keys(phone);
    demand(phone);
    expect(await added(phone, before)).toBe(100);
    for (let i = 0; i < 10 && !start(phone); i++) {
      const current = keys(phone);
      demand(phone);
      await added(phone, current);
    }
    expect(start(phone)).toBe(true);
    const parked = keys(phone);

    const other = new Phone(stack);
    await other.open();
    await openAtNewest(other, modelId, 'turn-40-reply');
    expect(keys(other)).toEqual(before);
    expect(keys(phone)).toEqual(parked);
  });
}, 240_000);

runIf('an unchanged app resumes ordered history when the tunnel restarts', async () => {
  await story('load-more-after-tunnel-restart', async (stack) => {
    const { phone } = await longConversation(stack, 'alpha');
    const before = keys(phone);
    demand(phone);
    await Promise.resolve();
    await stack.restartTunnel();
    await phone.until('the link is back', () => phone.connectionState() === 'live', 30_000);
    expect(await added(phone, before)).toBe(100);
  });
}, 240_000);

runIf('repeated qualifying geometry reveals one visible batch', async () => {
  await story('load-more-double-tap', async (stack) => {
    const { phone } = await longConversation(stack, 'bravo');
    const before = keys(phone);
    demand(phone, 3);
    expect(await added(phone, before)).toBe(100);
  });
}, 240_000);

runIf('live burst eviction keeps the earlier window boundary ordered', async () => {
  await story('load-more-while-live', async (stack) => {
    const { phone, modelId } = await longConversation(stack, 'charlie');
    await stack.emitRecord(modelId, 'say-a-lot');
    await phone.until('the live burst is on screen', () => phone.screen().includes('record-600'), 60_000);
    const before = keys(phone);
    expect(before).toHaveLength(300);
    demand(phone);
    expect(await added(phone, before)).toBe(100);
    expect(keys(phone)).toHaveLength(300);
  });
}, 240_000);

runIf('dropping the link during a read settles one batch after reconnect', async () => {
  await story('load-more-link-drop', async (stack) => {
    const { phone, modelId } = await longConversation(stack, 'echo');
    const channel = `trace/${modelId}`;
    const record = phone.frames(channel).find((frame) =>
      (frame.body as { type?: string } | null)?.type === 'assistant'
      && JSON.stringify(frame.body).includes('turn-39-reply'));
    expect(record).toBeDefined();
    const before = keys(phone);
    phone.holdInCache(channel, record!.seq, { unjoined: true, omitted_bytes: 7 });
    demand(phone);
    await Promise.resolve();
    phone.asThisDevice((conn) => conn.refetchRecord(channel, record!.seq));
    phone.dropLink();
    await phone.until('the link is back', () => phone.connectionTransitions('live') >= 2 && phone.connectionState() === 'live', 30_000);
    expect(await added(phone, before)).toBe(100);
    await phone.until('the queued refetch restores its own record', () =>
      JSON.stringify(phone.frames(channel).find((frame) => frame.seq === record!.seq)?.body)
      === JSON.stringify(record!.body), 30_000);
  });
}, 240_000);

runIf('history joins a split record while reaching the oldest visible rows', async () => {
  await story('load-more-split-record', async (stack) => {
    const modelId = await stack.startResident('delta');
    await stack.waitForResidentSession(modelId);
    await stack.emitRecord(modelId, 'say-something-enormous');
    await stack.emitRecord(modelId, 'say-a-lot');
    await untilStored(stack, modelId, 'say-a-lot');
    const phone = new Phone(stack);
    await phone.open();
    await openAtNewest(phone, modelId, 'record-600');
    for (let i = 0; i < 10 && !start(phone); i++) {
      const before = keys(phone);
      demand(phone);
      await added(phone, before);
    }
    expect(start(phone)).toBe(true);
    expect(phone.screen()).toContain('BEGIN-');
    expect(phone.screen()).toContain('-END');
  });
}, 240_000);

runIf('returning to a conversation reads past quiet work that arrived while away', async () => {
  await story('load-more-after-switching-away', async (stack) => {
    const { phone, modelId } = await longConversation(stack, 'healthbot');
    const otherId = await stack.startResident('petunio');
    await stack.waitForResidentSession(otherId);
    phone.tap('[data-back]');
    await openAtNewest(phone, otherId, '');
    await stack.emitRecord(modelId, 'work-quietly');
    await untilStored(stack, modelId, 'work-quietly');
    phone.tap('[data-back]');
    await openAtNewest(phone, modelId, 'quiet-work-done');
    const before = keys(phone);
    demand(phone);
    expect(await added(phone, before)).toBe(100);
  });
}, 240_000);
