// @vitest-environment jsdom
import { test, expect } from 'vitest';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));
const capacity = (available: number) => JSON.stringify({ blocks: 100 * 1024 ** 3, available: available * 1024 ** 3, free: 100 * 1024 ** 3, block_size: 1 });

runIf('low disk stays visible through activity updates, permits a cleanup resident, and clears on recovery', async () => {
  await story('disk-warning', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the persistent warning arrives from the disk observer', () => phone.$('[data-disk-warning]'));
    expect(phone.$('[data-disk-warning] summary')?.textContent).toBe('Low disk space. Avoid large writes.');
    expect(phone.$('[data-disk-warning] [data-unfold-text]')?.textContent).toContain('free: 15.0 GiB of 100.0 GiB (15.0%)');
    phone.tap('[data-new-resident]');
    await phone.until('the folder picker opens during the warning', () => phone.$('[data-launch-here]'));
    phone.typeInto('[data-resident-name]', 'cleanup');
    phone.typeInto('[data-new-dir]', 'cleanup');
    phone.tap('[data-harness="claude-code"]');
    phone.tap('[data-create-launch]');
    await phone.until('the new cleanup resident opens', () => phone.$('[data-chat]'));
    const id = phone.$('[data-session]')!.getAttribute('data-session');
    await phone.until('the resident receives the neutral notice', () => phone.screen().includes('avoid large writes'));
    expect(phone.screen()).toContain('filesystem');
    phone.tap('[data-back]');
    await phone.until('the warning survives navigation', () => phone.$('[data-disk-warning]'));
    expect(phone.all('[data-disk-warning]')).toHaveLength(1);
    writeFileSync(path.join(stack.dir, 'disk-stats.json'), capacity(16));
    await phone.until('a later activity map updates rather than duplicates the warning', () => phone.$('[data-disk-warning] [data-unfold-text]')?.textContent?.includes('free: 16.0 GiB'));
    expect(phone.all('[data-disk-warning]')).toHaveLength(1);
    writeFileSync(path.join(stack.dir, 'disk-stats.json'), capacity(30));
    await phone.until('a later sampled activity map clears the warning', () => !phone.$('[data-disk-warning]'));
    expect(phone.$(`[data-model="${id}"]`)).not.toBeNull();
  }, { diskStats: capacity(15) });
}, 60000);

runIf('disk emergency stops every resident, refuses a start, and re-admits cleanup above reserve while warned', async () => {
  await story('disk-emergency', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the first sample reports warning-only capacity', () => phone.$('[data-disk-warning]'));
    phone.tap('[data-new-resident]');
    await phone.until('the launch picker opens', () => phone.$('[data-launch-here]'));
    phone.typeInto('[data-resident-name]', 'before-emergency');
    phone.typeInto('[data-new-dir]', 'before-emergency');
    phone.tap('[data-harness="claude-code"]');
    phone.tap('[data-create-launch]');
    await phone.until('the resident starts while warned', () => phone.$('[data-chat]'));
    phone.tap('[data-back]');
    writeFileSync(path.join(stack.dir, 'disk-stats.json'), capacity(10));
    await phone.until('the stopped row says the disk stopped it', () =>
      phone.$('[data-resident-reason]')?.textContent === 'Stopped because the disk is almost full.');
    expect(phone.screen()).not.toContain('emergency reserve.');
    expect(phone.$('[data-disk-warning] [data-unfold-text]')?.textContent).toContain('free: 10.0 GiB of 100.0 GiB (10.0%)');
    const card = phone.$('[data-resident-reason]')!.closest('[data-workspace]')!;
    expect(phone.$('[data-disk-warning]')!.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    phone.tap('[data-new-resident]');
    await phone.until('the emergency launch picker opens', () => phone.$('[data-launch-here]'));
    phone.typeInto('[data-resident-name]', 'cleanup-after-emergency');
    phone.typeInto('[data-new-dir]', 'cleanup-after-emergency');
    phone.tap('[data-harness="claude-code"]');
    phone.tap('[data-create-launch]');
    await phone.until('the emergency launch refusal is visible',
      () => phone.$('[data-browse-notice]')?.textContent === 'cleanup-after-emergency not started: the disk is almost full. Free space, then try again.');
    expect(phone.screen()).not.toContain('emergency reserve');
    writeFileSync(path.join(stack.dir, 'disk-stats.json'), capacity(11));
    // Return to the list to observe the coordinator's later sampled warning.
    phone.tap('[data-close-browser]');
    await phone.until('capacity rises above reserve but remains warned', () => phone.$('[data-disk-warning] [data-unfold-text]')?.textContent?.includes('free: 11.0 GiB'));
    phone.tap('[data-new-resident]');
    await phone.until('cleanup can be requested again', () => phone.$('[data-launch-here]'));
    phone.typeInto('[data-resident-name]', 'cleanup-after-emergency');
    phone.typeInto('[data-new-dir]', 'cleanup-after-emergency');
    phone.tap('[data-harness="claude-code"]');
    phone.tap('[data-create-launch]');
    await phone.until('cleanup is running above the emergency reserve', () => phone.$('[data-chat]'));
  }, { diskStats: capacity(15) });
}, 60000);
