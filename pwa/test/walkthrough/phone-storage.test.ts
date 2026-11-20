// @vitest-environment jsdom
import { expect, test } from 'vitest';
import { Phone } from './phone.js';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { walkthroughCanRun } from './prerequisites.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));
runIf('simulated phones retain separate browser storage when one is reopened', async () => {
  await story('phone-storage', async (stack) => {
    const first = new Phone(stack); await first.open();
    localStorage.setItem('fixture-owner', 'first'); first.dispose();
    const second = new Phone(stack); await second.open();
    expect(localStorage.getItem('fixture-owner')).toBeNull();
    localStorage.setItem('fixture-owner', 'second'); second.dispose();
    const reopened = new Phone(stack); reopened.storage = first.storage;
    await reopened.open();
    expect(localStorage.getItem('fixture-owner')).toBe('first');
    expect(second.storage.get('fixture-owner')).toBe('second');
  });
}, 60_000);
