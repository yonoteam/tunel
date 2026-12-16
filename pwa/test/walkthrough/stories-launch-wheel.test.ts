// @vitest-environment jsdom
//
// Exercise signed model offers, recent-first ordering, selected-model
// launch, accepted-switch recency, preserved wheel state across renders,
// and refusal when a cached offer is no longer available. These require
// real daemon requests and harness launches rather than view-only state.
//
// jsdom has no layout. Select using `scrollTop` or row clicks here. The
// device suite and manual phone checks cover finger gestures. Keep this
// file separate for vitest concurrency.
import { test, expect } from 'vitest';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';
import { WHEEL_ROW_PX } from '../../src/views/model-wheel.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

const NOT_OFFERED = 'wheel-stale not started: that model is no longer available. Pick another.';

/** Keep helpers local or import a plain module. Importing a test file
 * registers its stories a second time. */

async function openPicker(phone: Phone, folder: string): Promise<void> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
}

function rows(phone: Phone): (string | null)[] {
  return phone.all('[data-wheel-row]').map((b) => b.getAttribute('data-wheel-row'));
}

function centred(phone: Phone): string | null {
  return phone.$('[data-wheel-row][data-centred]')?.getAttribute('data-wheel-row') ?? null;
}

function scroller(phone: Phone): HTMLElement {
  const node = phone.$('[data-model-wheel]');
  if (!node) throw new Error(`no wheel on screen; it reads: ${phone.screen().slice(0, 400)}`);
  return node;
}

function firstOtherIndex(phone: Phone): number {
  return phone.all('[data-wheel-row]').findIndex((b) => b.hasAttribute('data-wheel-first-other'));
}

async function choose(phone: Phone, harness: string): Promise<void> {
  phone.tap(`[data-harness="${harness}"]`);
  await phone.until(`the ${harness} wheel is drawn`, () => rows(phone).length > 0, 20000);
}

/** The helper refreshes offers until the newly recorded recent model appears first.
 * The server can record recency after acknowledgement. Switch through
 * Claude because selecting the already active Codex row sends no request. */
async function chooseCodexUntilFirst(phone: Phone, first: string): Promise<void> {
  let asked = false;
  await phone.until(`the Codex wheel opens with ${first} first`, () => {
    const drawn = rows(phone);
    if (drawn[0] === first) return true;
    if (!asked || drawn.length > 0) {
      asked = true;
      phone.tap('[data-harness="claude-code"]');
      phone.tap('[data-harness="codex"]');
    }
    return false;
  }, 30000);
}

/** Wait for harness readiness after opening, not merely launch acknowledgement. */
async function launch(phone: Phone): Promise<string> {
  phone.tap('[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session carries no id; it reads: ${phone.screen().slice(0, 400)}`);
  await phone.untilTakesMessages(modelId);
  return modelId;
}

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

function eyebrow(phone: Phone): string {
  return phone.$('[data-session-context]')?.textContent ?? '';
}

function threadStartModels(stack: Stack): (string | undefined)[] {
  return stack.codexJournal()
    .filter((e) => e.method === 'thread/start')
    .map((e) => (e.params as { model?: string } | null)?.model);
}

/** Read persisted model choice independently of what the harness reports running. */
function registryModel(stack: Stack, modelId: string): string | undefined {
  const file = path.join(stack.dir, 'residents.json');
  if (!existsSync(file)) return undefined;
  const raw = JSON.parse(readFileSync(file, 'utf8')) as Record<string, { harness_model?: string }>;
  return raw[modelId]?.harness_model;
}

function residentCount(phone: Phone): number {
  const latest = phone.frames('control').filter((f) => f.type === 'models').at(-1);
  const models = (latest?.body as { models?: unknown[] } | undefined)?.models;
  return Array.isArray(models) ? models.length : 0;
}


/** Claude 2.1.332's catalogue (`crates/tunel-cp/tests/fixtures/claude-catalog-2.1.332.json`),
 * as the wheel orders it: by display name. Each row is `[value, display name]`. */
const CLAUDE_BY_NAME: readonly (readonly [string, string])[] = [
  ['claude-fable-5', 'Fable 5'],
  ['claude-fable-5-1', 'Fable 5.1'],
  ['fable', 'Fable 5.2'],
  ['claude-haiku-4-5-20251001', 'Haiku 4.5'],
  ['haiku', 'Haiku 5.5'],
  ['claude-opus-4-6', 'Opus 4.6'],
  ['claude-opus-4-7', 'Opus 4.7'],
  ['claude-opus-4-8', 'Opus 4.8'],
  ['claude-opus-5', 'Opus 5'],
  ['opus', 'Opus 5.5'],
  ['claude-sonnet-4-6', 'Sonnet 4.6'],
  ['claude-sonnet-5', 'Sonnet 5'],
  ['sonnet', 'Sonnet 5.5'],
];

function names(phone: Phone): string[] {
  return phone.all('[data-wheel-row]').map((b) => (b.textContent ?? '').trim());
}

function centredName(phone: Phone): string {
  return (phone.$('[data-wheel-row][data-centred]')?.textContent ?? '').trim();
}

runIf('the Claude Code wheel shows Claude\'s models by name, opens on Opus 5.5, and an untouched launch runs opus', async () => {
  await story('launch-wheel-claude-default', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await openPicker(phone, 'wheel-claude');
    await choose(phone, 'claude-code');

    expect(names(phone), 'the rows are not Claude\'s display names in order')
      .toEqual(CLAUDE_BY_NAME.map(([, name]) => name));
    expect(rows(phone), 'a row does not carry its catalogue value')
      .toEqual(CLAUDE_BY_NAME.map(([value]) => value));
    expect(firstOtherIndex(phone), 'a separator was drawn with no recent model').toBe(-1);
    // Deliberate choice: Claude's default, Opus 5.5, is preselected.
    expect(centred(phone)).toBe('opus');
    expect(centredName(phone)).toBe('Opus 5.5');
    const opusAt = CLAUDE_BY_NAME.findIndex(([value]) => value === 'opus');
    expect(scroller(phone).scrollTop, 'the band is not on Opus 5.5').toBe(opusAt * WHEEL_ROW_PX);

    const modelId = await launch(phone);
    // Check the persisted launch choice: the fake also reports opus without
    // a `--model` argument, so screen text alone cannot establish selection.
    expect(registryModel(stack, modelId), 'the launch did not carry the centred model').toBe('opus');

    phone.tap(`[data-model-picker="${modelId}"]`);
    await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${modelId}"]`), 5000);
    await phone.until('the sheet says the harness runs opus',
      () => phone.$('[data-model-now]')?.getAttribute('data-model-now') === 'claude-opus-5', 20000);
  });
}, 90000);


/** The helper refreshes the Claude offer until the newly recorded recent
 * model appears first. The server can record recency after acknowledgement.
 * Switch through Codex because selecting the already active Claude row sends
 * no request. */
async function chooseClaudeUntilFirst(phone: Phone, first: string): Promise<void> {
  let asked = false;
  await phone.until(`the Claude wheel opens with ${first} first`, () => {
    const drawn = rows(phone);
    if (drawn[0] === first) return true;
    if (!asked || drawn.length > 0) {
      asked = true;
      phone.tap('[data-harness="codex"]');
      phone.tap('[data-harness="claude-code"]');
    }
    return false;
  }, 30000);
}

runIf('the wheel opens on a saved recent, by name, and a launch carries its exact id', async () => {
  await story('launch-wheel-claude-recent', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await openPicker(phone, 'wheel-claude-recent-one');
    await choose(phone, 'claude-code');
    expect(centredName(phone), 'with no recent model the wheel did not open on Opus 5.5').toBe('Opus 5.5');

    phone.tap('[data-wheel-row="claude-opus-4-8"]');
    await phone.until('Opus 4.8 is in the band', () => centredName(phone) === 'Opus 4.8');
    const modelId = await launch(phone);
    expect(registryModel(stack, modelId), 'the launch did not carry the exact id').toBe('claude-opus-4-8');

    phone.tap('[data-back]');
    await phone.until('the landing is back', () => phone.$('[data-new-resident]'), 10000);
    await openPicker(phone, 'wheel-claude-recent-two');
    await chooseClaudeUntilFirst(phone, 'claude-opus-4-8');
    expect(names(phone)[0], 'the recent model is not first by name').toBe('Opus 4.8');
    expect(firstOtherIndex(phone), 'the separator is not below the recent model').toBe(1);
    expect(centred(phone), 'the wheel did not open on the saved recent').toBe('claude-opus-4-8');
    expect(centredName(phone)).toBe('Opus 4.8');
  });
}, 120000);


runIf('a Codex model launched, then one switched to, open the wheel next time, newest first', async () => {
  await story('launch-wheel-recent-first', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await openPicker(phone, 'wheel-recent-one');
    await choose(phone, 'codex');
    const alphabetical = ['beta-fake', 'delta-fake', 'gpt-5-fake', 'kappa-fake', 'omega-fake', 'zeta-fake'];
    // Exclude hidden models while sorting visible offers alphabetically.
    expect(rows(phone)).toEqual(alphabetical);
    expect(centred(phone), 'the wheel did not open on the first model Codex listed').toBe('gpt-5-fake');

    phone.tap('[data-wheel-row="kappa-fake"]');
    await phone.until('kappa-fake is in the band', () => centred(phone) === 'kappa-fake');
    const first = await launch(phone);
    expect(threadStartModels(stack), 'the centred model did not reach thread/start').toContain('kappa-fake');

    phone.tap('[data-back]');
    await phone.until('the landing is back', () => phone.$('[data-new-resident]'), 10000);
    await openPicker(phone, 'wheel-recent-two');
    await chooseCodexUntilFirst(phone, 'kappa-fake');
    expect(rows(phone), 'the launched model is not first, or the rest are not alphabetical')
      .toEqual(['kappa-fake', 'beta-fake', 'delta-fake', 'gpt-5-fake', 'omega-fake', 'zeta-fake']);
    expect(firstOtherIndex(phone), 'the separator is not above the first model not used recently').toBe(1);
    expect(centred(phone), 'the wheel did not open on the newest recent model').toBe('kappa-fake');

    // An accepted model switch must update recency as a launch does.
    phone.tap('[data-close-browser]');
    await phone.until('the session is listed', () => phone.$(`[data-resident-open="${first}"]`), 10000);
    phone.openResident(first);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    phone.tap(`[data-model-picker="${first}"]`);
    await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${first}"]`), 5000);
    phone.tap('[data-model-sheet] [data-wheel-row="zeta-fake"]');
    await phone.until('zeta-fake is in the band',
      () => phone.$('[data-model-sheet] [data-wheel-row][data-centred]')?.getAttribute('data-wheel-row') === 'zeta-fake',
      5000);
    phone.tap('[data-model-sheet] [data-model-sheet-switch]');
    await phone.until('the sheet closes', () => phone.$('[data-model-sheet-wrap]') === null, 5000);
    // The switch applies at `turn/start`. Chat processed before the switch
    // misses it, so subsequent attempts send another message.
    let n = 0;
    await phone.until('the harness took a turn under the switched model', () => {
      const took = eyebrow(phone).includes('zeta-fake') && !eyebrow(phone).includes('→');
      if (!took && !phone.$('[data-chat]')?.matches(':disabled')) {
        n += 1;
        if (n % 40 === 1) say(phone, `after the switch ${n}`);
      }
      return took;
    }, 30000);

    phone.tap('[data-back]');
    await phone.until('the landing is back', () => phone.$('[data-new-resident]'), 10000);
    await openPicker(phone, 'wheel-recent-three');
    await chooseCodexUntilFirst(phone, 'zeta-fake');
    expect(rows(phone), 'the switched model is not first and the launched one second')
      .toEqual(['zeta-fake', 'kappa-fake', 'beta-fake', 'delta-fake', 'gpt-5-fake', 'omega-fake']);
    expect(firstOtherIndex(phone)).toBe(2);
    expect(centred(phone)).toBe('zeta-fake');
  }, { codexModelList: 'many' });
}, 150000);


runIf('a render while the wheel is turned keeps the same wheel, its position and its centred row', async () => {
  await story('launch-wheel-survives-renders', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await openPicker(phone, 'wheel-render');
    // Use a colliding default name so an activity update changes the
    // placeholder, establishing that a render actually occurred.
    phone.typeInto('[data-resident-name]', '');
    phone.typeInto('[data-new-dir]', 'other');
    await choose(phone, 'claude-code');
    expect(phone.$('[data-resident-name]')?.getAttribute('placeholder')).toBe('other');

    // Move away from initial opus so reconstruction and recentering can
    // be detected by position as well as node identity.
    const wheel = scroller(phone);
    wheel.scrollTop = 3 * WHEEL_ROW_PX;
    wheel.dispatchEvent(new Event('scroll'));
    await phone.until('Haiku 4.5 is in the band', () => centred(phone) === 'claude-haiku-4-5-20251001');

    const other = await stack.startResident('other');
    await phone.until('the new resident is on the activity map', () => phone.activityState(other) !== undefined, 20000);
    await phone.until('the screen drew with the new resident',
      () => phone.$('[data-resident-name]')?.getAttribute('placeholder') === 'other 2', 10000);
    // Await a heartbeat after the redraw too. Unchanged activity maps
    // are not republished on a quiet screen.
    const heartbeat = (): number => phone.frames('control')
      .filter((f) => f.type === 'heartbeat').reduce((max, f) => Math.max(max, f.seq), 0);
    const seen = heartbeat();
    await phone.until('a later heartbeat arrives', () => heartbeat() > seen, 10000);

    expect(phone.$('[data-model-wheel]'), 'the wheel was rebuilt by a render').toBe(wheel);
    expect(wheel.scrollTop, 'a render moved the wheel').toBe(3 * WHEEL_ROW_PX);
    expect(centred(phone), 'a render moved the band').toBe('claude-haiku-4-5-20251001');
  });
}, 90000);


runIf('a launch from a wheel that still shows a model Codex no longer offers is refused, and nothing starts', async () => {
  const scratch = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..', 'tmp', 't');
  mkdirSync(scratch, { recursive: true });
  const listFile = path.join(scratch, `launch-wheel-not-offered-${process.pid}.json`);
  writeFileSync(listFile, JSON.stringify(['x', 'y', 'z']));
  await story('launch-wheel-not-offered', async (stack) => {
    const one = new Phone(stack);
    await one.open();
    await openPicker(one, 'wheel-stale');
    await choose(one, 'codex');
    expect(rows(one)).toEqual(['x', 'y', 'z']);
    one.tap('[data-wheel-row="y"]');
    await one.until('y is in the band', () => centred(one) === 'y');

    // Refresh the server offer through a second device after removing y,
    // while the first device retains its stale wheel.
    writeFileSync(listFile, JSON.stringify(['x', 'z']));
    const two = new Phone(stack);
    await two.open();
    await openPicker(two, 'wheel-fresh');
    // Assign the second phone a separate radio group. Both simulated
    // phones share a jsdom document, unlike real devices. Shared names
    // would uncheck the first phone's harness and remove its wheel on
    // a later render. The app queries `data-harness`, not `name`.
    for (const input of two.all('[data-harness]') as HTMLInputElement[]) input.name = 'launch-harness-second-phone';
    await choose(two, 'codex');
    expect(rows(two), 'the second device was offered the model Codex stopped listing').toEqual(['x', 'z']);

    const residentsBefore = residentCount(one);
    const startsBefore = threadStartModels(stack).length;
    expect((one.$('[data-harness="codex"]') as HTMLInputElement).checked,
      'the first device\'s harness choice changed under it').toBe(true);
    expect(rows(one), 'the first device\'s wheel changed under it').toEqual(['x', 'y', 'z']);
    one.tap('[data-create-launch]');
    await one.until('the refusal is on the browse screen',
      () => one.$('[data-browse-notice]')?.textContent === NOT_OFFERED, 20000);
    // Allow time for an incorrectly launched resident to reach both map
    // and journal before asserting absence.
    await testWindow(2000, 'no resident follows the refusal');
    expect(one.$('[data-chat]'), 'a session opened for a refused launch').toBeNull();
    expect(residentCount(one), 'a resident appeared for a refused launch').toBe(residentsBefore);
    expect(threadStartModels(stack).length, 'a Codex thread started for a refused launch').toBe(startsBefore);

    // Launch an available model from the same stale wheel to attribute
    // the refusal specifically to y rather than a broken launch control.
    one.tap('[data-wheel-row="x"]');
    await one.until('x is in the band', () => centred(one) === 'x');
    one.tap('[data-create-launch]');
    await one.until('the session for x opens', () => one.$('[data-chat]'), 30000);
    await one.until('Codex is handed x', () => threadStartModels(stack).includes('x'), 20000);
    expect(threadStartModels(stack), 'only x started').toEqual(['x']);
  }, { codexModelListFile: listFile });
}, 120000);
