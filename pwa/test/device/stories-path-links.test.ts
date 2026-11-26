import { afterEach, expect, test } from 'vitest';
import { writeFileSync } from 'node:fs';
import path from 'node:path';
import { deviceReady, deviceStory, teardownLiveDeviceStory, type Screen } from './screen.js';
import { deviceCanRun } from './prerequisites.js';
import { DAEMON_PATH, HELD_PATH, OPERATOR_REPLY, seedPathLinks } from '../walkthrough/path-links-fixture.js';

afterEach(teardownLiveDeviceStory);
const runIf = test.runIf(deviceCanRun(deviceReady(), process.env.TUNEL_REQUIRE_DEVICE === '1'));

interface SocketHold { hold: boolean; queue: (() => void)[] }
declare global { interface Window { pathLinkSocket: SocketHold } }

// Hold encrypted WebSocket deliveries in order. Releasing the queue delivers
// the real resolver responses to `Conn` without constructing substitute answers.
function installSocketHold(): void {
  const state: SocketHold = { hold: false, queue: [] };
  window.pathLinkSocket = state;
  const add = WebSocket.prototype.addEventListener;
  WebSocket.prototype.addEventListener = function (type: string, listener: EventListenerOrEventListenerObject | null, options?: boolean | AddEventListenerOptions): void {
    if (listener === null) return;
    if (type !== 'message' || typeof listener !== 'function') { add.call(this, type, listener, options); return; }
    add.call(this, type, (event: Event) => {
      const deliver = () => listener.call(this, event);
      if (state.hold) state.queue.push(deliver); else deliver();
    }, options);
  };
}

async function positions(screen: Screen): Promise<{ scroll: number; tops: [string | null, number, number][] }> {
  return screen.page.evaluate(() => {
    const tail = document.querySelector('[data-tail]') as HTMLElement;
    return { scroll: tail.scrollTop, tops: [...tail.querySelectorAll('[data-key]')].map((row) =>
      [row.getAttribute('data-key'), row.getBoundingClientRect().top, row.getBoundingClientRect().height]) };
  });
}

runIf('path-links-screen', async () => {
  await deviceStory('path-links-screen', async (stack, screen) => {
    seedPathLinks(stack.dir);
    const modelId = await stack.startResident('path-links');
    await screen.open();
    await screen.page.setViewportSize({ width: 414, height: 896 });
    await screen.tap('path-links');
    await screen.waitForSelector('[data-chat]');
    await screen.waitForText('Ready. I am working in this folder.');
    await stack.emitRecord(modelId, 'Which files did you change?');
    await screen.waitForSelector(`[data-path-link="${HELD_PATH}"]`);
    await screen.waitForSelector(`[data-path-link="${DAEMON_PATH}"]`);
    expect(await screen.count('[data-path-link]')).toBe(2);
    expect(screen.page.viewportSize()).toEqual({ width: 414, height: 896 });
    await screen.assertNoOverflow();
    await screen.shot('path-links-screen');
    const words = await screen.box(`[data-path-link="${HELD_PATH}"] code`);
    await screen.page.touchscreen.tap(words.x + words.width / 2, words.y + words.height / 2);
    await screen.waitForText('HELD-IMPORT-FILE');
    expect(await screen.page.locator('[data-file-path]').inputValue()).toBe(HELD_PATH);
  });
}, 120000);

runIf('path-links-no-shift', async () => {
  await deviceStory('path-links-no-shift', async (stack, screen) => {
    const work = seedPathLinks(stack.dir);
    writeFileSync(path.join(work, '.path-links-reply.json'), JSON.stringify([
      OPERATOR_REPLY, '', '| Wide column |', '| --- |', `| ${'wide cell '.repeat(40)} |`,
      '', '```text', 'long_code_'.repeat(100), '```',
    ].join('\n')));
    const modelId = await stack.startResident('path-links');
    await screen.open();
    await screen.page.setViewportSize({ width: 414, height: 896 });
    await screen.tap('path-links');
    await screen.waitForSelector('[data-chat]');
    await screen.waitForText('Ready. I am working in this folder.');
    for (let i = 0; i < 5; i++) await stack.emitRecord(modelId, `Earlier message ${i}: ${'ordinary words to read '.repeat(8)}`);
    await screen.waitForText('Earlier message 4:');
    await screen.page.evaluate(() => { window.pathLinkSocket.hold = true; });
    await stack.emitRecord(modelId, 'Which files did you change?');
    await screen.waitFor(async () => screen.page.evaluate(async () => {
      window.pathLinkSocket.queue.shift()?.();
      await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
      return [...document.querySelectorAll('.is-model .tbubble')].some((b) => b.textContent?.includes('I changed held_import.rs'));
    }), 'the plain reply is drawn while its real answer is held');
    expect(await screen.count('[data-path-link]')).toBe(0);
    const horizontal = '.is-model .tbubble .md-table, .is-model .tbubble pre';
    const horizontalBefore = await screen.page.locator(horizontal).evaluateAll((scrollers) => scrollers.map((node) => {
      const el = node as HTMLElement;
      el.scrollLeft = Math.round((el.scrollWidth - el.clientWidth) / 2);
      return el.scrollLeft;
    }));
    expect(horizontalBefore).toHaveLength(2);
    expect(horizontalBefore.every((left) => left > 0)).toBe(true);
    await screen.page.evaluate(() => {
      const tail = document.querySelector('[data-tail]') as HTMLElement;
      tail.scrollTop = Math.round((tail.scrollHeight - tail.clientHeight) / 2);
    });
    await screen.waitForScrollSettle('[data-tail]');
    const before = await positions(screen);
    expect(before.scroll).toBeGreaterThan(0);
    await screen.shot('path-links-before-answer');
    await screen.page.evaluate(() => {
      window.pathLinkSocket.hold = false;
      for (const deliver of window.pathLinkSocket.queue.splice(0)) deliver();
    });
    await screen.waitForSelector(`[data-path-link="${DAEMON_PATH}"]`);
    await screen.waitForScrollSettle('[data-tail]');
    expect(await positions(screen)).toEqual(before);
    expect(await screen.page.locator(horizontal).evaluateAll((scrollers) => scrollers.map((node) => node.scrollLeft)))
      .toEqual(horizontalBefore);
    await screen.shot('path-links-after-answer');
  }, {}, { initScript: installSocketHold });
}, 120000);
