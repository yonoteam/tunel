import { afterEach, expect, test } from 'vitest';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { measured } from '../helpers/measured.js';
import { deviceReady, deviceStory, HOME_SCREEN, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';

afterEach(teardownLiveDeviceStory);

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

function instrumentHistoryPreference(source: string): string {
  const receive = '  conn.on((e) => {';
  const send = '  txSend(msg) {';
  expect(source.split(receive)).toHaveLength(2);
  expect(source.split(send)).toHaveLength(2);
  return 'globalThis.__historyReads = 0;\n' + source
    .replace(send, send + `
    if (msg.op === "range_request" || (msg.op === "subscribe" && msg.tail > 0)) globalThis.__historyReads++;`)
    .replace(receive, `
  globalThis.__historyReady = (channel) => conn.historyBounds(channel) !== void 0;
  globalThis.__setHistoryThinking = (on) => handlers.onSetDisplayPref("thinkingAnimation", on);
` + receive);
}

runIf('a thinking preference change reprojects retained Codex history without reopening it', async () => {
  await deviceStory('history-thinking-preference', async (stack, screen) => {
    await screen.open({ rewriteApp: instrumentHistoryPreference });
    const page = screen.page;
    const setThinking = (on: boolean) => page.evaluate((value) => {
      (globalThis as typeof globalThis & { __setHistoryThinking(on: boolean): void }).__setHistoryThinking(value);
    }, on);
    const reads = () => page.evaluate(() => (globalThis as typeof globalThis & { __historyReads: number }).__historyReads);

    await setThinking(false);
    await page.locator('[data-new-resident]').tap();
    await page.locator('[data-launch-here]').waitFor();
    await page.locator('[data-resident-name]').fill('history-codex');
    await page.locator('[data-new-dir]').fill('history-codex');
    await page.locator('[data-harness="codex"]').tap();
    await page.locator('[data-create-launch]').tap();
    await screen.waitForSelector('[data-chat]', 30_000);
    const modelId = (await page.locator('[data-session]').getAttribute('data-session'))!;
    await stack.waitForResidentSession(modelId);
    await page.locator('[data-back]').tap();
    await screen.waitForText('history-codex');
    const channel = `trace/${modelId}`;
    const emptyReasoning = measured('codex reasoning item/completed');
    // Codex on Ollama, nemotron-3-ultra-cloud, item/completed for rs_302708.
    const summaryText = 'The file contains "seven". I need to reply with only that word.';
    const reasoningNote = {
      item: { type: 'reasoning', id: 'rs_302708', summary: [summaryText], content: [] },
      completedAtMs: 234,
    };
    const reasoningRows = new Map<number, unknown>([[234, reasoningNote], [235, emptyReasoning]]);
    const frames = Array.from({ length: 280 }, (_, n) => ({
      v: 2, channel, model_id: modelId, seq: n + 1, ts: n + 1, type: 'trace', content_type: 'application/json',
      body: reasoningRows.get(n + 1) ?? {
        item: { type: 'agentMessage', id: `row-${n + 1}`, text: `history row ${n + 1}` }, completedAtMs: n + 1,
      },
    }));
    await stack.withControlPlaneStopped(({ traceDir }) => {
      writeFileSync(path.join(traceDir, `trace%2F${modelId}.jsonl`), frames.map((frame) => JSON.stringify(frame)).join('\n') + '\n');
    });

    await screen.tap('history-codex');
    await screen.waitForText('history row 280');
    await page.waitForFunction((channel) =>
      (globalThis as typeof globalThis & { __historyReady(channel: string): boolean }).__historyReady(channel), channel);
    const tail = page.locator('[data-tail]');
    const emptyRow = tail.locator('[data-history-row="235:0"][data-raw]');
    const summaryRow = tail.locator('[data-history-row="234:0"]');
    const expectEmptyReasoning = async () => {
      await expect.poll(() => emptyRow.count()).toBe(1);
      expect(await emptyRow.locator('[data-record-title]').textContent()).toBe('Unknown record');
      const rawLead = 'This record has no wording in this app.\n\n';
      const text = (await emptyRow.locator('[data-unfold-text]').textContent()) ?? '';
      expect(text.slice(0, rawLead.length)).toBe(rawLead);
      expect(JSON.parse(text.slice(rawLead.length))).toEqual(emptyReasoning);
    };
    const expectReasoningNote = async () => {
      expect(await summaryRow.locator('[data-record-title]').textContent()).toBe('thinking');
      expect(await summaryRow.locator('[data-record-preview]').textContent()).toBe(summaryText);
    };
    await expectEmptyReasoning();
    await expectReasoningNote();
    const readingRow = tail.locator('[data-history-row="236:0"]');
    await readingRow.evaluate((node) => node.scrollIntoView({ block: 'center' }));
    await screen.nextFrame();
    expect(await tail.evaluate((node) => node.scrollHeight - node.scrollTop - node.clientHeight)).toBeGreaterThan(100);
    const requestedBefore = await reads();
    expect(requestedBefore).toBeGreaterThan(0);

    await setThinking(true);
    await expect.poll(() => emptyRow.count()).toBe(0);
    await expectReasoningNote();
    expect(await readingRow.count()).toBe(1);
    await setThinking(false);
    await expectEmptyReasoning();
    await expectReasoningNote();
    expect(await readingRow.count()).toBe(1);
    await screen.nextFrame();
    expect(await reads()).toBe(requestedBefore);
    await screen.shot('scrolled-thinking-reprojected', { fullPage: false });
  }, {}, HOME_SCREEN);
}, 150_000);
