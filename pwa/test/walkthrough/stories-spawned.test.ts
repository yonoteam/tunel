// @vitest-environment jsdom
//
// Sub-agents on the phone, end to end: a real control plane, a real tunnel, a
// real resident shim, and the fake harness emitting the records Claude Code
// 2.1.296 emits for two background sub-agents (captured on
// 17 October 2026).
//
// The operator's requirement, verbatim: "The conversations are not
// intertwined in the app", and a sub-agent "should not flood the messages from
// its parent". So: both children are rows under their parent, each opens on its
// own words, none of those words is in the parent's conversation, and Back
// returns to where the operator was.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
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
    // The parent's own words stay in the parent's conversation.
    expect(phone.screen()).toContain('launching two');

    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the finished count is offered', () => phone.$('[data-finished-children]'), 10000);
    expect(phone.$('[data-finished-children]')?.textContent).toContain('2 finished');
    phone.tap('[data-finished-children] button');
    await phone.until('both children are rows under the parent',
      () => phone.all('[data-spawned-child]').length === 2, 10000);
    const rows = phone.all('[data-spawned-child]');
    expect(rows.map((row) => row.textContent ?? '').join(' ')).toMatch(/sib-a[\s\S]*sib-b|sib-b[\s\S]*sib-a/);
    // The harness said both finished, and the dots say so.
    expect(rows.every((row) => row.querySelector('[data-status-dot]')?.getAttribute('data-status-dot') === 'inactive')).toBe(true);
    expect(phone.$('[data-spawned-unidentified]')).toBeNull();

    const childA = rows.find((row) => row.textContent?.includes('sib-a'))!.getAttribute('data-spawned-child')!;
    phone.tap(`[data-open-spawned-child="${childA}"]`);
    await phone.until('the child opens on its own words',
      () => phone.screen().includes('words only child sib-a wrote'), 10000);
    await phone.until('the open child has its refreshed terminal row', () =>
      phone.$(`[data-session="${childA}"]`)?.getAttribute('data-mode') === 'stopped'
      && phone.$(`[data-session="${childA}"] [data-state]`)?.getAttribute('data-state') === 'completed', 10000);
    // Its task is its first message; the other child's words are not here.
    expect(phone.screen()).toContain('Reply with exactly: child sib-a done');
    expect(phone.screen()).not.toContain('words only child sib-b wrote');
    // The child cannot be typed to: Claude offers no direct input to a child.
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

    // Nothing a child wrote is anywhere in the parent's conversation.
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

// Operator, 2026-11-01, on Petunio: the trace showed "sub-agent completed" and
// the Spawned list "an 'unidentified sub-agent' with no visible trace", when no
// sub-agent had been launched. The first was a shell command's task ending; the
// second, heartbeats for the session's own Bash calls. On where those belong:
// "It should be an item of the trace, not in Spawned" — and a heartbeat in the
// trace draws nothing (2026-10-27).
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

    // Opening the Spawned pane is what subscribes the unidentified channel.
    // The heartbeat does reach the phone there, and still no row stands for it.
    phone.tap('[data-session-pane="spawned"]');
    await phone.until('the stray heartbeat has reached the phone',
      () => phone.frames(`native-unattributed/${ownerId}`).length > 0, 10000);
    expect(phone.$(`[data-session="${ownerId}"] [data-session-pane="spawned"][aria-selected="true"]`)).not.toBeNull();
    expect(phone.$('[data-spawned-unidentified]')).toBeNull();
  });
}, 90000);

// relayed from the operator: Petunio's conversation "shows only recent messages, and there is no 'Load 100 more' or 'Show N earlier' button."
// The observable quantity is whether `[data-expand-some]` is on the screen
// after a visit to the Spawned pane, by the tab and by Back.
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

    // A second, fresh phone: its tail leaves a gap, which the first phone
    // (that watched every record arrive) never has.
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
