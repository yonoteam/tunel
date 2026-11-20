// A sub-agent's message, read in real WebKit at iPhone metrics, stays on
// screen through a forced rebuild of the tail and a quiet window.
//
// The failure this exists for was seen in a live run on WebKit (the closure
// round's v12): a child's marker was on one DOM read and gone from the next,
// and nothing in jsdom could reproduce it. Here the tail is made to rebuild for
// a reason that belongs to the child view itself (the same child reactivated
// by a follow-up, which moves its generation), and the text is read again
// after two seconds with nothing arriving.
import { test, expect, afterEach } from 'vitest';
import { deviceStory, deviceReady, teardownLiveDeviceStory } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

const CHILD_WORDS = 'words only child sib-a wrote';

runIf('a child\'s message survives a tail rebuild and a quiet window', async () => {
  await deviceStory('spawned-child-holds', async (stack, screen) => {
    const ownerId = await stack.startResident('parent');
    await screen.open();
    await screen.tap('parent');
    await screen.waitForSelector('[data-chat]');
    await stack.waitForResidentSession(ownerId);
    await stack.emitRecord(ownerId, 'spawn-two-children');
    await screen.waitForText('launching two');

    const page = screen.page;
    await page.locator('[data-session-pane="spawned"]').tap();
    await page.locator('[data-finished-children]', { hasText: '2 finished' }).waitFor();
    await page.locator('[data-finished-children] button').tap();
    const row = page.locator('[data-spawned-child]', { hasText: 'sib-a' });
    await row.waitFor();
    await row.locator('[data-open-spawned-child]').tap();
    await screen.waitForText(CHILD_WORDS);
    expect(await page.locator('[data-session-title]').textContent()).toBe('sib-a');
    expect(await screen.text()).toMatch(/task from parent/i);

    const rebuilds = async () => Number(await page.locator('[data-tail]').getAttribute('data-tail-rebuilds') ?? 0);
    const before = await rebuilds();
    // The parent asks again: the same two children, reactivated, which moves
    // this child's generation and rebuilds its tail.
    await stack.emitRecord(ownerId, 'spawn-two-children');
    await expect.poll(rebuilds, { timeout: 15_000 }).toBeGreaterThan(before);
    const reason = await page.locator('[data-tail]').getAttribute('data-tail-rebuild');

    await testWindow(2_000, 'the quiet window this story is named for');
    const visible = await page.$eval('[data-tail]', (tail, words) => {
      const pane = (tail as HTMLElement).getBoundingClientRect();
      return Array.from(tail.querySelectorAll('[data-key]')).some((node) => {
        const box = node.getBoundingClientRect();
        return (node.textContent ?? '').includes(words) && box.height > 0
          && box.bottom > pane.top && box.top < pane.bottom;
      });
    }, CHILD_WORDS);
    expect(visible, `the child's words left the screen after a rebuild (${reason})`).toBe(true);
    await screen.shot('child-after-rebuild');
  });
}, 120_000);
