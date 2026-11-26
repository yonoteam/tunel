// @vitest-environment jsdom
//
// Drive Settings through the real app's `run()` entry point. Tests that supply
// `renderSettings` with state can verify controls and handlers independently without
// establishing that a gear tap navigates to a rendered screen. Separate files let vitest
// run stories in parallel.
import { test, expect } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { testWindow } from '../helpers/test-window.js';
import { binariesBuilt, USAGE_CACHE_MS } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

// Check both screens so duplicating administrative controls on the landing and Settings
// cannot pass.
runIf('the gear opens Settings; the build id and the deploy-key control are there, and the landing page has neither', async () => {
  await story('settings-open', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    expect(phone.$('[data-build-id]')).toBeNull();
    expect(phone.$('[data-deploy-enroll-slot]')).toBeNull();
    expect(phone.$('[data-open-settings]')).not.toBeNull();

    phone.tap('[data-open-settings]');
    await phone.until('the settings screen is open', () => phone.$('[data-settings]'), 10000);

    // Read the running bundle's compile-time identity, as the `build-id` story does.
    await phone.until('the build id is on the screen', () => phone.$('[data-build-id]'), 10000);
    expect(phone.$('[data-build-id]')?.textContent).toBe('Build0.0.0-test+tunel-shell-under-test');

    // Require an actionable enrolment control as well as key-status text.
    expect(phone.$('[data-deploy-enroll-slot]')).not.toBeNull();
    expect(phone.$('[data-has-deploy-key]')).not.toBeNull();
    expect(phone.screen()).toContain('No deploy key on this device.');

    // The registry listing identifies this device from the request's Noise session,
    // independently of an id held by the app.
    await phone.until('the devices list has arrived', () => phone.$('[data-device]'), 10000);
    expect(phone.all('[data-device]').length).toBeGreaterThanOrEqual(1);
    const thisOne = phone.$('[data-device] [data-this-one]');
    expect(thisOne).not.toBeNull();

    // Omit self-revoke entirely, rather than disabling a control that would remove this
    // phone's access.
    const own = thisOne!.closest('[data-device]') as HTMLElement;
    expect(own.querySelector('[data-revoke]')).toBeNull();

    // Settings must replace the landing, rather than overlay it while leaving launch
    // controls underneath.
    expect(phone.$('[data-open-settings]')).toBeNull();
    expect(phone.$('[data-new-resident]')).toBeNull();
  });
}, 60000);

// Settings tracks weekly limits for both harnesses with rings like the compaction gauge.
// Deliberate choice: weekly rings, a five-hour line, checks on Settings open and Check again.
// The real control plane launches both fake harnesses through the
// production usage path. Harness-side counters establish that a fresh check reaches them.
runIf('Weekly limits: opening Settings checks both harnesses, and Check again asks again', async () => {
  await story('settings-weekly-limits', async (stack) => {
    const claudeAsks = () => {
      const f = path.join(stack.dir, 'claude-usage.jsonl');
      return existsSync(f) ? readFileSync(f, 'utf8').split('\n').filter(Boolean).length : 0;
    };
    const codexAsks = () => {
      const f = path.join(stack.dir, 'codex-journal.jsonl');
      return existsSync(f)
        ? readFileSync(f, 'utf8').split('\n').filter((l) => l.includes('"method":"account/rateLimits/read"')).length
        : 0;
    };
    const pct = (h: string) => phone.$(`[data-limit="${h}"] [data-limit-pct]`)?.getAttribute('data-limit-pct');
    const button = () => phone.$('[data-limits-check]') as HTMLButtonElement | null;

    const phone = new Phone(stack);
    await phone.open();
    expect(claudeAsks()).toBe(0);
    phone.tap('[data-open-settings]');
    await phone.until('the settings screen is open', () => phone.$('[data-settings]'), 10000);
    expect(phone.$('[data-settings-group="weekly-limits"]')).not.toBeNull();

    // The Codex fixture reports no five-hour window, while Claude reports one. The view
    // must represent that difference.
    await phone.until('both readings are on the screen', () => pct('claude-code') === '86' && pct('codex') === '4', 20000);
    const claude = phone.$('[data-limit="claude-code"]')!;
    const codex = phone.$('[data-limit="codex"]')!;
    expect(claude.textContent).toContain('Claude Code');
    expect(claude.querySelector('[data-limit-resets]')!.textContent).toMatch(/^Resets (Mon|Tue|Wed|Thu|Fri|Sat|Sun) \d{1,2} [A-Z][a-z]{2}, \d\d:\d\d$/);
    expect(claude.querySelector('[data-limit-five-hour]')!.textContent).toBe('5-hour window: 60%');
    expect((codex.querySelector('[data-limit-five-hour]') as HTMLElement).hidden).toBe(true);
    expect(codex.querySelector('[data-limit-resets]')!.textContent).toMatch(/^Resets /);
    expect(button()!.textContent).toBe('Checked just now · Check again');
    expect([claudeAsks(), codexAsks()]).toEqual([1, 1]);

    // An immediate check must return cached readings without launching more harness
    // processes. It still answers, completing the button's Checking state.
    phone.tap('[data-limits-check]');
    expect(button()!.textContent).toBe('Checking…');
    await phone.until('the second ask is answered', () => button()?.textContent === 'Checked just now · Check again', 20000);
    expect([pct('claude-code'), pct('codex')]).toEqual(['86', '4']);
    expect([claudeAsks(), codexAsks()]).toEqual([1, 1]);

    // After cache expiry, require fresh harness queries and changed readings.
    await testWindow(USAGE_CACHE_MS + 500, `longer than the ${USAGE_CACHE_MS} ms usage cache this stack configures`);
    phone.tap('[data-limits-check]');
    await phone.until('the fresh reading is on the screen', () => pct('claude-code') === '87' && pct('codex') === '5', 20000);
    expect([claudeAsks(), codexAsks()]).toEqual([2, 2]);
  });
}, 90000);

runIf('going back from Settings returns to the list with the sessions still on it', async () => {
  await story('settings-back', async (stack) => {
    const modelId = await stack.startResident('epsilon');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);

    phone.tap('[data-open-settings]');
    await phone.until('the settings screen is open', () => phone.$('[data-settings]'), 10000);

    phone.tap('[data-settings-back]');
    await phone.until('the workspace landing is back', () => phone.$('[data-new-resident]'), 10000);
    expect(phone.$('[data-settings]')).toBeNull();
    expect(phone.$(`[data-model="${modelId}"]`)).not.toBeNull();
  });
}, 60000);

// Settings must offer a toggle between rendered Markdown and plain message text,
// with a ? help control to explain it.
// The display preference is stored on the device and must persist across reopen.
// In-process IndexedDB supplies that storage across `dispose()` and a new `Phone`.
runIf('Format messages: flipped off, it is still off after the app is reopened, and its "?" explains it', async () => {
  await story('settings-display-pref', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    phone.tap('[data-open-settings]');
    await phone.until('the settings screen is open', () => phone.$('[data-settings]'), 10000);

    const box = () => phone.$('input[data-display-pref="formatMessages"]') as HTMLInputElement;
    expect(box().checked).toBe(true);
    expect(phone.$('[data-settings-group="conversation"]')).not.toBeNull();

    const help = phone.$('[data-display-help="formatMessages"]')!;
    expect(help.getAttribute('aria-expanded')).toBe('false');
    phone.tap('[data-display-help="formatMessages"]');
    expect(phone.$('[data-display-help="formatMessages"]')!.getAttribute('aria-expanded')).toBe('true');
    expect(phone.screen()).toContain("Shows tables, lists and headings in the model's messages.");

    phone.tap('input[data-display-pref="formatMessages"]');
    await phone.until('the switch reads off', () => !box().checked, 10000);
    // A preference redraw must preserve the open help control's node and expanded state.
    expect(phone.$('[data-display-help="formatMessages"]')).toBe(help);
    expect(help.getAttribute('aria-expanded')).toBe('true');

    phone.dispose();
    const again = new Phone(stack);
    await again.open();
    again.tap('[data-open-settings]');
    await again.until('the settings screen is open', () => again.$('[data-settings]'), 10000);
    await again.until('the preference was kept', () =>
      (again.$('input[data-display-pref="formatMessages"]') as HTMLInputElement | null)?.checked === false, 10000);

    // Restore the default shared by the file's other stories.
    again.tap('input[data-display-pref="formatMessages"]');
    await again.until('the switch reads on again', () =>
      (again.$('input[data-display-pref="formatMessages"]') as HTMLInputElement).checked, 10000);
    expect(again.$('input[data-display-pref="thinkingAnimation"]') as HTMLInputElement).toHaveProperty('checked', true);
  });
}, 90000);

// Replies commonly contain Markdown, but plain rendering made their tables difficult
// to read. Render Markdown so tables remain readable. Changing this preference requires
// leaving the conversation, which must not discard its draft.
runIf('Format messages off: an open conversation draws the plain words, and the draft survives', async () => {
  await story('settings-format-off', async (stack) => {
    const modelId = await stack.startResident('formatter');
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
    phone.openResident(modelId);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    await phone.untilTakesMessages(modelId);
    phone.typeInto('[data-chat]', 'answer-with-a-table');
    phone.slide('[data-send]');
    const bubble = () => phone.all('.tline.is-model .tbubble').at(-1) ?? null;
    await phone.until('the reply is a table', () => bubble()?.querySelector('table'), 20000);
    phone.typeInto('[data-chat]', 'half a thought');

    const flip = async () => {
      phone.tap('[data-back]');
      await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
      phone.tap('[data-open-settings]');
      await phone.until('the settings screen is open', () => phone.$('[data-settings]'), 10000);
      const was = (phone.$('input[data-display-pref="formatMessages"]') as HTMLInputElement).checked;
      phone.tap('input[data-display-pref="formatMessages"]');
      await phone.until('the switch moved', () =>
        (phone.$('input[data-display-pref="formatMessages"]') as HTMLInputElement).checked === !was, 10000);
      phone.tap('[data-settings-back]');
      await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
      phone.openResident(modelId);
      await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    };
    await flip();
    try {
      await phone.until('the reply is drawn as its words', () => bubble() && !bubble()!.querySelector('table'), 10000);
      expect(bubble()!.textContent).toContain('| File | Kind |\n|---|---|');
      expect(bubble()!.classList.contains('is-md')).toBe(false);
      expect((phone.$('[data-chat]') as HTMLTextAreaElement).value).toBe('half a thought');
    } finally {
      // Restore the default shared by the file's other stories.
      await flip();
    }
    await phone.until('the reply is a table again', () => bubble()?.querySelector('table'), 10000);
  });
}, 90000);

// Check registry-backed renaming and a server refusal that passes the phone's own
// validation. The latter must reopen the name field with the blank-name error.
runIf('the device in hand renames itself, and a refused name says why', async () => {
  await story('settings-rename', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    phone.tap('[data-open-settings]');
    await phone.until('the devices list has arrived', () => phone.$('[data-device] [data-this-one]'), 10000);
    const row = () => phone.$('[data-device] [data-this-one]')!.closest('[data-device]') as HTMLElement;
    expect(row().querySelector('[data-this-one]')?.textContent).toBe('This device');

    phone.tap('[data-rename]');
    phone.typeInto('[data-rename-input]', '  Work iPad  ');
    phone.tap('[data-rename-save]');
    await phone.until('the listing draws the new name',
      () => (row().querySelector('.name')?.textContent === 'Work iPad' ? true : null), 10000);
    // A fresh listing establishes server persistence beyond the local display.
    phone.tap('[data-settings-back]');
    phone.tap('[data-open-settings]');
    await phone.until('a fresh listing has the stored name',
      () => (phone.$('[data-device] [data-this-one]')?.closest('[data-device]')?.querySelector('.name')?.textContent === 'Work iPad' ? true : null),
      10000);

    // The server's `trim` treats U+0085 as whitespace, while JavaScript's does not. This
    // reaches a real blank-name refusal past client validation.
    phone.tap('[data-rename]');
    phone.typeInto('[data-rename-input]', '\u0085');
    phone.tap('[data-rename-save]');
    await phone.until('the refusal opens the name field with D5',
      () => (phone.$('[data-rename-error]')?.textContent === 'Enter a name.' ? true : null), 10000);
    expect((phone.$('[data-rename-editor]') as HTMLElement).hidden).toBe(false);
  });
}, 30000);
