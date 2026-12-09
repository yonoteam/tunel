// @vitest-environment jsdom
//
// Pick up and Stop tapped with no link must say so, keep the operator's words, and
// send nothing. The server's own record is the witness that no frame went out.
import { test, expect } from 'vitest';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

const NOT_DELIVERED = 'Not delivered. Try again.';

async function linkGone(phone: Phone): Promise<void> {
  phone.takeLinkDown();
  await phone.until('the app has seen its link go',
    () => phone.connectionState() !== undefined && phone.connectionState() !== 'live');
}

runIf('pick up and stop with no link keep the words and say so', async () => {
  await story('offline-actions', async (stack) => {
    const modelId = await stack.startResident('omega');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session is live', () => phone.$('[data-stop]'), 20000);

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop', () => phone.$('[data-stop-result="stopped"]'), 30000);
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'), 15000);
    expect(stack.registryState(modelId)).toBe('stopped');

    const liveBefore = phone.connectionTransitions('live');
    await linkGone(phone);
    const input = phone.$('[data-chat]') as HTMLTextAreaElement;
    phone.typeInto('[data-chat]', 'Check the totals again');
    phone.tap('[data-pick-up]');
    await phone.until('Pick up says it was not delivered',
      () => phone.$('[data-resume-status="not-sent"]'), 10000);
    expect(phone.$('[data-resume-status="not-sent"]')?.textContent).toContain(NOT_DELIVERED);
    expect(input.value, 'the words are still in the composer').toBe('Check the totals again');
    expect(stack.registryState(modelId), 'nothing left the phone').toBe('stopped');

    // Dismissing the first line does not hide the second attempt's line.
    phone.tap('[data-resume-status="not-sent"] [data-dismiss]');
    expect(phone.$('[data-resume-status="not-sent"]')).toBeNull();
    phone.slide('[data-send]');
    await phone.until('Send on a stopped resident says the same',
      () => phone.$('[data-resume-status="not-sent"]'), 10000);
    expect(phone.$('[data-resume-status="not-sent"]')?.textContent).toContain(NOT_DELIVERED);
    expect(input.value).toBe('Check the totals again');
    expect(stack.registryState(modelId)).toBe('stopped');

    // The link returns: the next Pick up shows the ordinary states.
    phone.restoreLink();
    await phone.until('the link is live again', () => phone.connectionTransitions('live') > liveBefore, 20000);
    phone.tap('[data-pick-up]');
    await phone.until('the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'), 30000);
    expect(phone.$('[data-resume-status="not-sent"]'), 'the old line is replaced').toBeNull();
    await phone.until('the server has the resident running, not only starting',
      () => stack.registryState(modelId) === 'running', 20000);

    const liveAgain = phone.connectionTransitions('live');
    await linkGone(phone);
    phone.slide('[data-stop]');
    await phone.until('Stop says it was not delivered',
      () => phone.$('[data-stop-status="not-sent"]'), 10000);
    expect(phone.$('[data-stop-status="not-sent"]')?.textContent).toContain(NOT_DELIVERED);
    expect(stack.registryState(modelId), 'no stop left the phone').toBe('running');
    phone.restoreLink();
    await phone.until('the link is live once more', () => phone.connectionTransitions('live') > liveAgain, 20000);
  });
}, 150000);
