// @vitest-environment jsdom
//
// The settings screen, driven end to end.
//
// The unit tests (`views.test.ts`, `app-deploy-enroll.test.ts`) call
// `renderSettings` and the list with hand-made state and prove the gear opens
// something and the landing page no longer draws the build id or the deploy
// key. What none of them can say is whether tapping the *real* gear, against a
// *real* app booted the way `app.ts`'s own `run()` boots it, actually
// navigates — a control can be present, wired to a handler that fires, and
// still land on a screen this app never draws, and that is the "wired but
// nothing happens" failure this whole layer of testing exists to catch.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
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

// The move the whole round made: the build id and the deploy-key control came
// off the list and behind a gear. Both halves are checked in one story so a
// regression that merely duplicated the controls onto both screens — which
// would still pass a story that only looked at Settings — cannot pass this
// one.
runIf('the gear opens Settings; the build id and the deploy-key control are there, and the landing page has neither', async () => {
  await story('settings-open', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();

    // The landing page, before anything is tapped: neither administrative
    // control is drawn here any more, and the gear that replaces them is.
    expect(phone.$('[data-build-id]')).toBeNull();
    expect(phone.$('[data-deploy-enroll-slot]')).toBeNull();
    expect(phone.$('[data-open-settings]')).not.toBeNull();

    phone.tap('[data-open-settings]');
    await phone.until('the settings screen is open', () => phone.$('[data-settings]'), 10000);

    // The build id, read off the running bundle's own compile-time identity —
    // the same assertion `stories.test.ts`'s `build-id` story makes, now aimed
    // at the screen the id actually lives on today.
    await phone.until('the build id is on the screen', () => phone.$('[data-build-id]'), 10000);
    expect(phone.$('[data-build-id]')?.textContent).toBe('Build0.0.0-test+tunel-shell-under-test');

    // The deploy-key control, present as a control this phone can act on
    // rather than as a status string it can only read.
    expect(phone.$('[data-deploy-enroll-slot]')).not.toBeNull();
    expect(phone.$('[data-has-deploy-key]')).not.toBeNull();
    expect(phone.screen()).toContain('No deploy key on this device.');

    // The devices this server has enrolled, asked for by the tap that opened
    // the screen and answered by a real `tunneld` out of its own registry.
    // Nothing here is hand-made: the row below is this very phone, and it is
    // marked as such from the Noise session the listing was asked on rather
    // than from any id this app holds.
    await phone.until('the devices list has arrived', () => phone.$('[data-device]'), 10000);
    expect(phone.all('[data-device]').length).toBeGreaterThanOrEqual(1);
    const thisOne = phone.$('[data-device] [data-this-one]');
    expect(thisOne).not.toBeNull();

    // The phone in the operator's hand is never offered a slider. Absent, not
    // disabled — a control that could be made to work on the one row where
    // working would take this device's own access away.
    const own = thisOne!.closest('[data-device]') as HTMLElement;
    expect(own.querySelector('[data-revoke]')).toBeNull();

    // And the list this screen replaced is not sitting underneath it — the
    // gear navigated, rather than merely adding a panel over what was already
    // on screen.
    expect(phone.$('[data-open-settings]')).toBeNull();
    expect(phone.$('[data-new-resident]')).toBeNull();
  });
}, 60000);

// Operator: "Can we make tunel track the weekly session limits for both
// harnesses in the settings page? With a similar circle that we use for
// compaction?" Chosen from the phone: "Weekly ring + 5-hour line", checked
// "When Settings opens", and the "Check again" button.
//
// The real control plane starts both fake harnesses itself, the lean way it
// starts the real ones, and each fake counts the questions it was asked — so
// "Check again asks again" is read off the harness side, not off the app.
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

    // Both rows carry the fakes' first reading: the week as a ring, when it
    // resets, and Claude Code's 5-hour window — which Codex does not report
    // on this account, so its row has no such line.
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

    // At once: the server answers from a reading younger than its cache
    // rather than starting either harness again — "repeated opens cannot pile
    // up processes" — but it does answer, so the button goes through
    // Checking… and back.
    phone.tap('[data-limits-check]');
    expect(button()!.textContent).toBe('Checking…');
    await phone.until('the second ask is answered', () => button()?.textContent === 'Checked just now · Check again', 20000);
    expect([pct('claude-code'), pct('codex')]).toEqual(['86', '4']);
    expect([claudeAsks(), codexAsks()]).toEqual([1, 1]);

    // Past the server's cache, Check again reaches both harnesses, and the
    // screen shows the new reading rather than the one before it.
    await testWindow(USAGE_CACHE_MS + 500, `longer than the ${USAGE_CACHE_MS} ms usage cache this stack configures`);
    phone.tap('[data-limits-check]');
    await phone.until('the fresh reading is on the screen', () => pct('claude-code') === '87' && pct('codex') === '5', 20000);
    expect([claudeAsks(), codexAsks()]).toEqual([2, 2]);
  });
}, 90000);

// The way back, and the one thing it must not cost: the sessions the operator
// was looking at before they went looking for the build id.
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

// Operator: "There should be a toggle in the settings page that enables a user
// to see the messages nicely formatted (as intended) or plainly"; "the toggles
// in the settings will need their '?' icons for users who want to understand
// that". The choice is kept on the phone, so it must be there after the app
// is closed and opened again; the in-process IndexedDB stands in for the
// phone's own across `dispose()` and a new `Phone`.
runIf('Format messages: flipped off, it is still off after the app is reopened, and its "?" explains it', async () => {
  await story('settings-display-pref', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    phone.tap('[data-open-settings]');
    await phone.until('the settings screen is open', () => phone.$('[data-settings]'), 10000);

    const box = () => phone.$('input[data-display-pref="formatMessages"]') as HTMLInputElement;
    expect(box().checked).toBe(true);
    expect(phone.$('[data-settings-group="conversation"]')).not.toBeNull();

    // The "?" opens its one line.
    const help = phone.$('[data-display-help="formatMessages"]')!;
    expect(help.getAttribute('aria-expanded')).toBe('false');
    phone.tap('[data-display-help="formatMessages"]');
    expect(phone.$('[data-display-help="formatMessages"]')!.getAttribute('aria-expanded')).toBe('true');
    expect(phone.screen()).toContain("Shows tables, lists and headings in the model's messages.");

    phone.tap('input[data-display-pref="formatMessages"]');
    await phone.until('the switch reads off', () => !box().checked, 10000);
    // The "?" is the same node and still open after the redraw the tap caused.
    expect(phone.$('[data-display-help="formatMessages"]')).toBe(help);
    expect(help.getAttribute('aria-expanded')).toBe('true');

    phone.dispose();
    const again = new Phone(stack);
    await again.open();
    again.tap('[data-open-settings]');
    await again.until('the settings screen is open', () => again.$('[data-settings]'), 10000);
    await again.until('the preference was kept', () =>
      (again.$('input[data-display-pref="formatMessages"]') as HTMLInputElement | null)?.checked === false, 10000);

    // Put back, so the file's other stories start from the default.
    again.tap('input[data-display-pref="formatMessages"]');
    await again.until('the switch reads on again', () =>
      (again.$('input[data-display-pref="formatMessages"]') as HTMLInputElement).checked, 10000);
    expect(again.$('input[data-display-pref="thinkingAnimation"]') as HTMLInputElement).toHaveProperty('checked', true);
  });
}, 90000);

// Operator: "the messages that the agents send tend to be in markdown.
// However, tunel displays them plainly and reading the tables the agents make
// is difficult." With the switch on (the default) a model's table is a table;
// turned off, the same conversation, still open, draws the plain words — and a
// half-typed message in its box is still there when the operator comes back.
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
      // Put back, so the file's other stories start from the default.
      await flip();
    }
    await phone.until('the reply is a table again', () => bubble()?.querySelector('table'), 10000);
  });
}, 90000);

// Rename, against a real tunneld: the name is stored in its registry and the
// listing it answers with draws the new name. Then a name the server refuses,
// sent past the phone's own check, comes back as the D5 sentence.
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
    // Stored by the server, not only drawn: a fresh listing says the same.
    phone.tap('[data-settings-back]');
    phone.tap('[data-open-settings]');
    await phone.until('a fresh listing has the stored name',
      () => (phone.$('[data-device] [data-this-one]')?.closest('[data-device]')?.querySelector('.name')?.textContent === 'Work iPad' ? true : null),
      10000);

    // The server's own refusal, through the real wire. U+0085 is whitespace
    // to the server's `trim` and not to JavaScript's, so the phone's own
    // check passes it and the registry refuses it as blank.
    phone.tap('[data-rename]');
    phone.typeInto('[data-rename-input]', '\u0085');
    phone.tap('[data-rename-save]');
    await phone.until('the refusal opens the name field with D5',
      () => (phone.$('[data-rename-error]')?.textContent === 'Enter a name.' ? true : null), 10000);
    expect((phone.$('[data-rename-editor]') as HTMLElement).hidden).toBe(false);
  });
}, 30000);
