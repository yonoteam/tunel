// @vitest-environment jsdom
//
// These stories use real daemons and a resident shim with a fake harness replaying two
// background sub-agents captured from Claude Code 2.1.296 on 17 October 2026. Each child
// must have its own row and conversation, with no child text in the parent's
// conversation. Back must return to the parent. Separate files let vitest run stories in
// parallel.
//
// Keep parent and child conversations separate so sub-agent messages cannot overwhelm
// the parent's conversation.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

runIf('two sub-agents are rows of their own, each read alone, and Back returns to the parent', async () => {
  await story('spawned-children', async (stack) => {
    const ownerId = await stack.startResident('parent');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${ownerId}"]`), 10000);
    phone.openResident(ownerId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(ownerId);
    await phone.until('the parent renders its running state', () => {
      const session = phone.$(`[data-session="${ownerId}"]`);
      return session?.getAttribute('data-mode') === 'running' && !session.querySelector('[data-state]');
    });
    expect(phone.$(`[data-session="${ownerId}"]`)?.getAttribute('data-execution-kind')).toBe('independent');
    expect(phone.$(`[data-session="${ownerId}"]`)?.getAttribute('data-mode')).toBe('running');
    expect(phone.$(`[data-session="${ownerId}"] [data-state]`)).toBeNull();
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).disabled).toBe(false);
    expect(phone.$('[data-stop]')?.closest('[hidden]')).toBeNull();
    expect(phone.$('[data-stop]')).not.toBeNull();
    expect(phone.$('[data-pick-up]')).toBeNull();
    phone.typeInto('[data-chat]', 'spawn-two-children');
    phone.slide('[data-send]');
    await phone.until('the parent finishes its turn', () => phone.screen().includes('echo: spawn-two-children'), 15000);
    expect(phone.screen()).toContain('launching two');

    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the finished count is offered', () => phone.$('[data-finished-children]'), 10000);
    expect(phone.$('[data-finished-children]')?.textContent).toContain('2 finished');
    phone.tap('[data-finished-children] button');
    await phone.until('both children are rows under the parent',
      () => phone.all('[data-spawned-child]').length === 2, 10000);
    const rows = phone.all('[data-spawned-child]');
    expect(rows.map((row) => row.textContent ?? '').join(' ')).toMatch(/sib-a[\s\S]*sib-b|sib-b[\s\S]*sib-a/);
    // The inactive dots must reflect the harness's completed reports.
    expect(rows.every((row) => row.querySelector('[data-status-dot]')?.getAttribute('data-status-dot') === 'inactive')).toBe(true);
    expect(phone.$('[data-spawned-unidentified]')).toBeNull();

    const childA = rows.find((row) => row.textContent?.includes('sib-a'))!.getAttribute('data-spawned-child')!;
    phone.tap(`[data-open-spawned-child="${childA}"]`);
    await phone.until('the child opens on its own words',
      () => phone.screen().includes('words only child sib-a wrote'), 10000);
    await phone.until('the open child has its refreshed terminal row', () =>
      phone.$(`[data-session="${childA}"]`)?.getAttribute('data-mode') === 'stopped'
      && phone.$(`[data-session="${childA}"] [data-state]`)?.getAttribute('data-state') === 'completed', 10000);
    // Keep the child's task as its first message and exclude its sibling's text.
    expect(phone.screen()).toContain('Reply with exactly: child sib-a done');
    expect(phone.screen()).not.toContain('words only child sib-b wrote');
    // Claude offers no direct input to native children, so the child conversation must
    // remain read-only.
    expect(phone.$('[data-native-read-only]')).not.toBeNull();
    expect(phone.$(`[data-session="${childA}"]`)?.getAttribute('data-execution-kind')).toBe('native');
    expect(phone.$(`[data-session="${childA}"]`)?.getAttribute('data-mode')).toBe('stopped');
    expect(phone.$(`[data-session="${childA}"] [data-state]`)?.getAttribute('data-state')).toBe('completed');
    expect((phone.$('[data-chat]') as HTMLTextAreaElement).disabled).toBe(true);
    expect(phone.$('[data-send]')?.getAttribute('aria-disabled')).toBe('true');
    expect(phone.$('[data-pick-up]')).toBeNull();
    expect(phone.$('[data-cancel-native]')).toBeNull();
    expect(phone.$('[data-native-owner-stop]')?.getAttribute('data-stop-owner-id')).toBe(ownerId);
    expect(phone.$('[data-native-owner-stop]')?.closest('[hidden]')).toBeNull();

    // Check the underlying parent trace too, since view filtering alone could hide mixed
    // records.
    const parentTrace = phone.frames(`trace/${ownerId}`).map((frame) => JSON.stringify(frame.body)).join('\n');
    expect(parentTrace).toContain('launching two');
    expect(parentTrace).not.toContain('words only child sib-a wrote');
    expect(parentTrace).not.toContain('words only child sib-b wrote');

    phone.tap('[data-back]');
    await phone.until('Back lands on the parent Spawned pane',
      () => phone.$(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`), 10000);
    phone.tap('[data-session-pane="conversation"]');
    await phone.until('the parent conversation is back with its tail shown',
      () => phone.$(`[data-session="${ownerId}"] [data-tail]`)?.hasAttribute('hidden') === false
        && phone.screen().includes('launching two'), 10000);
  });
}, 90000);

// The conversation showed sub-agent completion and Spawned listed an unidentified
// sub-agent with no visible trace, although no sub-agent had been launched. Shell-task
// completion was mislabelled and Bash heartbeats created unidentified sub-agent rows.
// Show shell completion in the conversation as a background-task item and no heartbeat rows
// in the conversation or Spawned pane. The `run-a-shell-task` fixture emits an owner
// tool-progress heartbeat without `agent_id`.
runIf('a shell task is not called a sub-agent, and a stray heartbeat puts up no Spawned row', async () => {
  await story('shell-task-not-sub-agent', async (stack) => {
    const ownerId = await stack.startResident('petunio');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${ownerId}"]`), 10000);
    phone.openResident(ownerId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));

    await phone.untilTakesMessages(ownerId);
    phone.typeInto('[data-chat]', 'run-a-shell-task');
    phone.slide('[data-send]');
    await phone.until('the turn finishes', () => phone.screen().includes('echo: run-a-shell-task'), 15000);
    expect(phone.screen()).toContain('Background task completed');
    expect(phone.screen()).not.toContain('Sub-agent completed');

    // Opening Spawned subscribes to the unidentified channel. Verify heartbeat delivery
    // before asserting that no row appears.
    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the stray heartbeat has reached the phone',
      () => phone.frames(`native-unattributed/${ownerId}`).length > 0, 10000);
    expect(phone.$(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`)).not.toBeNull();
    expect(phone.$('[data-spawned-unidentified]')).toBeNull();
  });
}, 90000);

// A conversation showed only recent messages, with neither Load 100 more nor Show N earlier.
// Preserve the earlier-history control across visits to Spawned.
// Regression: visiting Spawned removed the conversation's earlier-history control. Check
// `[data-expand-some]` after returning through both the tab and Back.
runIf('a long conversation keeps its Load earlier button across a visit to the Spawned pane', async () => {
  await story('spawned-keeps-load-earlier', async (stack) => {
    const ownerId = await stack.startResident('parent');
    const first = new Phone(stack);
    await first.open();
    await first.until('the session is listed', () => first.$(`[data-model="${ownerId}"]`), 10000);
    first.openResident(ownerId);
    await first.until('the session screen is open', () => first.$('[data-chat]'));

    await first.untilTakesMessages(ownerId);
    first.typeInto('[data-chat]', 'say-a-lot');
    first.slide('[data-send]');
    await first.until('the resident has said all of it',
      () => first.screen().includes('record-600'), 60000);
    first.typeInto('[data-chat]', 'spawn-two-children');
    first.slide('[data-send]');
    await first.until('the parent finishes the spawning turn',
      () => first.screen().includes('echo: spawn-two-children'), 15000);

    // The first phone received the records live. Use a fresh phone so the gap comes from
    // its opening tail omitting older history, independently of live cache eviction.
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${ownerId}"]`), 15000);
    phone.openResident(ownerId);
    await phone.until('the Load earlier button is offered', () => phone.$('[data-expand-some]'), 20000);

    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the finished count is offered', () => phone.$('[data-finished-children]'), 10000);
    phone.tap('[data-finished-children] button');
    await phone.until('the finished children are listed', () => phone.all('[data-spawned-child]').length === 2, 10000);
    await phone.until('the Spawned pane is open',
      () => phone.$(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`), 10000);
    phone.tap('[data-session-pane="conversation"]');
    await phone.until('the conversation is back',
      () => phone.$(`[data-session="${ownerId}"] [data-session-pane="conversation"][aria-selected="true"]`), 10000);
    expect(phone.$('[data-expand-some]')).toBeTruthy();

    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the Spawned pane is open again',
      () => phone.$(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`), 10000);
    phone.tap('[data-back]');
    await phone.until('Back lands on the conversation',
      () => phone.$(`[data-session="${ownerId}"] [data-session-pane="conversation"][aria-selected="true"]`), 10000);
    expect(phone.$('[data-expand-some]')).toBeTruthy();
  });
}, 150000);
