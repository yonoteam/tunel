// Acceptance pictures for the harness refresh (Claude Code 2.1.332, Codex
// 0.172.0), one story per visible change, at the Home Screen app's size
// (414x896) and from the real triggers: the fakes speak the new versions'
// shapes, and the real shim, control plane and app draw them. Each story
// saves its full-screen picture and asserts what the picture shows.
// The model sheet and the launch wheel have their stories beside the older
// ones, in `stories-model.test.ts` and `stories-launch-wheel.test.ts`.
// A pass is `confirmed in simulator (WebKit, iPhone metrics)`, never
// `confirmed on device`.
import { test, expect, afterEach } from 'vitest';
import { readFileSync, readdirSync, readlinkSync } from 'node:fs';
import path from 'node:path';
import { deviceStory, deviceReady, teardownLiveDeviceStory, withEnv, HOME_SCREEN, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { FAKE_HARNESS, type Stack } from '../walkthrough/server.js';

// A timeout can leave `deviceStory` suspended before its `finally` runs.
// This hook stops the daemons and resident in that case. See `live` in `screen.ts`.
afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

const FINGER = 44;

/** Codex 0.172.0 as the operator runs it: the version's agent string and the
 *  account notice it adds, and the model the approved drawings show. */
const CODEX_0172 = { FAKE_CODEX_VERSION: '0.172.0', FAKE_CODEX_MODEL: 'gpt-6.2-sol' };

async function say(screen: Screen, text: string): Promise<void> {
  await screen.type('[data-chat]', text);
  await screen.slide('[data-send]');
}

/** Launch Codex from the app, the operator's route, and return once the shim
 *  has registered, so the first message is not refused. */
async function launchCodex(stack: Stack, screen: Screen, folder: string): Promise<string> {
  await screen.open();
  await screen.waitForSelector('[data-new-resident]');
  await screen.page.locator('[data-new-resident]').first().tap();
  await screen.waitForSelector('[data-launch-here]');
  await screen.type('[data-resident-name]', folder);
  await screen.type('[data-new-dir]', folder);
  await screen.page.locator('[data-harness="codex"]').tap();
  await screen.page.locator('[data-create-launch]').first().tap();
  await screen.waitForSelector('[data-chat]', 30_000);
  const modelId = (await screen.page.locator('[data-session]').first().getAttribute('data-session'))!;
  await stack.waitForResidentSession(modelId);
  return modelId;
}

/** Start Claude from the desk, open its conversation, and return once the
 *  shim has registered. */
async function openClaude(stack: Stack, screen: Screen, folder: string): Promise<string> {
  const modelId = await stack.startResident(folder);
  await screen.open();
  await screen.waitForSelector(`[data-resident-open="${modelId}"]`);
  await screen.page.locator(`[data-resident-open="${modelId}"]`).tap();
  await screen.waitForSelector('[data-open-files]');
  await stack.waitForResidentSession(modelId);
  return modelId;
}

async function recordTitles(screen: Screen): Promise<string[]> {
  return screen.page.$$eval('[data-record-title]', (nodes) => nodes.map((n) => (n.textContent ?? '').trim()));
}

async function assertOnScreen(screen: Screen, selector: string): Promise<void> {
  const box = await screen.box(selector);
  const viewport = screen.page.viewportSize()!;
  expect(box.height, `${selector} is a finger target`).toBeGreaterThanOrEqual(FINGER);
  expect(box.width, `${selector} is a finger target`).toBeGreaterThanOrEqual(FINGER);
  expect(box.x, `${selector} starts off the left of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.x + box.width, `${selector} runs off the right of the phone`).toBeLessThanOrEqual(viewport.width + 0.5);
  expect(box.y, `${selector} sits above the top of the phone`).toBeGreaterThanOrEqual(-0.5);
  expect(box.y + box.height, `${selector} sits below the bottom of the phone`)
    .toBeLessThanOrEqual(viewport.height + 0.5);
}

/** Bring a card's buttons into view, as the operator's scroll would. */
async function showCard(screen: Screen, card: string): Promise<void> {
  await screen.page.locator(`${card} [data-decline]`).scrollIntoViewIfNeeded();
  await screen.nextFrame();
}

/** The resident's harness was started with `flag`: some process whose
 *  working directory is inside this stack carries it. Read from `/proc`, so
 *  the story knows the echo it says nothing about was really switched on. */
function aHarnessCarries(stack: Stack, flag: string): boolean {
  for (const pid of readdirSync('/proc').filter((p) => /^\d+$/.test(p))) {
    try {
      const argv = readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0');
      if (!argv.includes(flag)) continue;
      if (readlinkSync(`/proc/${pid}/cwd`).startsWith(stack.dir + path.sep)) return true;
    } catch {
      // The process ended between the listing and the read.
    }
  }
  return false;
}

// Mutation: remove "0.172.0" from `MEASURED_VERSIONS` in
// `crates/tunel-cp/src/bin/harness/codex/session.rs`, and an "Untested
// version" bubble heads the conversation.
runIf('a Codex conversation on 0.172 shows no Untested version and no Unknown record', async () => {
  await withEnv(CODEX_0172, () => deviceStory('harness-refresh-codex-0172', async (stack, screen) => {
    await launchCodex(stack, screen, 'tunel');
    await say(screen, 'Push the branch when the gate passes.');
    await screen.waitForText('echo: Push the branch when the gate passes.', 30_000);
    // The version check and the account notice both precede this turn in the
    // trace, so by the echo both have been drawn or dropped.
    await screen.waitFor(async () => ((await screen.page.locator('[data-session-context]').textContent()) ?? '')
      .includes('gpt-6.2-sol'), 'the session to name the model it runs');
    const titles = await recordTitles(screen);
    expect(titles, 'an Untested version bubble is drawn').not.toContain('Untested version');
    expect(titles, 'an Unknown record bubble is drawn').not.toContain('Unknown record');
    expect(await screen.count('[data-raw]'), `a record is drawn raw: ${JSON.stringify(titles)}`).toBe(0);
    await screen.assertNoOverflow();
    await screen.shot('codex-0172-conversation', { fullPage: false });
  }, {}, HOME_SCREEN));
}, 120_000);

// Mutation: in `crates/tunel-cp/src/bin/harness/claude.rs`, let a replayed
// copy through (drop the `return` after `is_replayed_input`), and each of the
// operator's messages is drawn twice, the copy as a "context" bubble.
runIf('a Claude chat with confirmation on shows one bubble per message', async () => {
  await withEnv({ TUNEL_TEST_CLAUDE_CORRELATED_ECHO_FIXTURE: FAKE_HARNESS }, () =>
    deviceStory('harness-refresh-claude-echo', async (stack, screen) => {
      const modelId = await openClaude(stack, screen, 'tunel');
      expect(aHarnessCarries(stack, '--replay-user-messages'),
        'the harness was not asked to echo its input, so nothing here is tested').toBe(true);
      const sent = ['Check the totals again', 'Then push the branch'];
      for (const text of sent) {
        await say(screen, text);
        await screen.waitForText(`echo: ${text}`, 30_000);
      }
      // Wait one more turn so each replayed copy, written before its echo,
      // has had a whole turn to arrive.
      await stack.emitRecord(modelId, 'still there');
      await screen.waitForText('echo: still there', 30_000);
      // A copy let through is not drawn as the operator's: it carries no
      // operator marker, so it reads as the harness's own context. Count every
      // conversation row that carries the words, except the model's echo.
      const rows = await screen.page.$$eval('[data-line]', (nodes) => nodes.map((n) => (n.textContent ?? '').trim()));
      for (const text of sent) {
        const carrying = rows.filter((t) => t.includes(text) && !t.includes(`echo: ${text}`));
        expect(carrying.length, `"${text}" is not one bubble: ${JSON.stringify(carrying)}`).toBe(1);
        expect(await screen.page.locator('.tline.is-user .tbubble', { hasText: text }).count(),
          `"${text}" is not drawn as the operator's`).toBe(1);
      }
      await screen.assertNoOverflow();
      await screen.shot('claude-echo-one-bubble', { fullPage: false });
    }, { syntheticMcp: true }, HOME_SCREEN));
}, 120_000);

// Mutation: in `crates/tunel-cp/src/bin/harness/codex/approvals.rs`, give a
// `humanCommand` card the session offer an ordinary command card gets, and
// "Don't ask again until it restarts" appears on it.
runIf('a command an administrator holds for a person is a card with its reason, Allow and Decline, and no Don\'t ask again', async () => {
  await withEnv(CODEX_0172, () => deviceStory('harness-refresh-human-command', async (stack, screen) => {
    await launchCodex(stack, screen, 'tunel');
    await say(screen, 'ask-a-person');
    await screen.waitForSelector('[data-approval] [data-approve]', 30_000);
    const id = (await screen.page.locator('[data-approval]').first().getAttribute('data-approval'))!;
    const card = `[data-approval="${id}"]`;
    await showCard(screen, card);

    const words = (await screen.page.locator(card).textContent()) ?? '';
    expect(words, 'the card does not give the rule\'s reason')
      .toContain('requires human approval: A person must approve every push.');
    expect(words).toContain("/bin/bash -lc 'git push origin main'");
    expect(await screen.page.locator(`${card} [data-approve]`).innerText()).toBe('Allow');
    expect(await screen.page.locator(`${card} [data-decline]`).innerText()).toBe('Decline');
    expect(await screen.count(`${card} [data-suggest]`), 'the card offers more than Allow and Decline').toBe(0);
    expect(words).not.toContain('ask again');
    await assertOnScreen(screen, `${card} [data-approve]`);
    await assertOnScreen(screen, `${card} [data-decline]`);
    await screen.assertNoOverflow();
    await screen.shot('human-command-card', { fullPage: false });

    await screen.page.locator(`${card} [data-approve]`).tap();
    await screen.waitForText('decision-was-accept', 30_000);
  }, {}, HOME_SCREEN));
}, 120_000);

// Mutation: in `pwa/src/model/trace-rows.ts`, let `withheldMode` return only `hide`, and
// the blocked answer is drawn as an ordinary message carrying its words, so
// no withheld bubble ever appears.
runIf('an answer withheld by moderation is one bubble, Answer withheld: Blocked by moderation., with nothing to open', async () => {
  await withEnv(CODEX_0172, () => deviceStory('harness-refresh-withheld', async (stack, screen) => {
    await launchCodex(stack, screen, 'tunel');
    await say(screen, 'answer-withheld');
    await screen.waitForSelector('[data-answer-withheld]', 30_000);
    // A second bubble for the same item would arrive with its own frame.
    await screen.nextFrame();
    expect(await screen.count('[data-answer-withheld]'), 'the withheld answer is not one bubble').toBe(1);
    const bubble = screen.page.locator('[data-answer-withheld]');
    expect(await bubble.getAttribute('data-answer-withheld')).toBe('block');
    expect(await bubble.locator('[data-record-title]').textContent()).toBe('Answer withheld');
    expect(await bubble.locator('[data-record-preview]').textContent()).toBe('Blocked by moderation.');
    const words = (await bubble.textContent()) ?? '';
    expect(words.startsWith('Answer withheld: Blocked by moderation.'), words).toBe(true);
    expect(await bubble.evaluate((el) => el.tagName), 'the bubble is a disclosure').not.toBe('DETAILS');
    expect(await bubble.locator('summary, details, .tri').count(), 'the bubble has a triangle').toBe(0);
    expect(await screen.text(), 'the withheld words reached the screen')
      .not.toContain('Words moderation withheld');
    await screen.assertNoOverflow();
    await screen.shot('answer-withheld', { fullPage: false });
  }, {}, HOME_SCREEN));
}, 120_000);

// Mutation: in `crates/tunel-cp/src/approval.rs`, ignore
// `suppress_always_allow_rule`, and an "Always allow Bash: echo:*" button
// appears on the card.
runIf('a Claude card for a rule Claude will not save offers no rule button', async () => {
  await deviceStory('harness-refresh-no-rule', async (_stack, screen) => {
    await openClaude(_stack, screen, 'tunel');
    await say(screen, 'ask-without-a-rule');
    await screen.waitForSelector('[data-approval] [data-approve]', 30_000);
    const id = (await screen.page.locator('[data-approval]').first().getAttribute('data-approval'))!;
    const card = `[data-approval="${id}"]`;
    await showCard(screen, card);

    expect(await screen.page.locator(`${card} [data-approve]`).innerText()).toBe('Allow');
    expect(await screen.page.locator(`${card} [data-decline]`).innerText()).toBe('Decline');
    expect(await screen.count(`${card} [data-suggest]`), 'the card offers a rule Claude will not save').toBe(0);
    expect((await screen.page.locator(card).textContent()) ?? '').not.toContain('Always allow');
    await assertOnScreen(screen, `${card} [data-approve]`);
    await assertOnScreen(screen, `${card} [data-decline]`);
    await screen.assertNoOverflow();
    await screen.shot('claude-card-no-rule', { fullPage: false });

    await screen.page.locator(`${card} [data-approve]`).tap();
    await screen.waitForText('decision-was-allow', 30_000);
  }, {}, HOME_SCREEN);
}, 120_000);
