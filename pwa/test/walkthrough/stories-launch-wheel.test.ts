// @vitest-environment jsdom
//
// The model wheel at launch, driven end to end against real daemons.
//
// The operator's words:
//   "shouldn't it be a spinning wheel (like the one shown when choosing a time
//    in a phone)"
//   "just the wheel without the alphabet on the right but with the models most
//    recently used at the top"
//   "this model picker could be generalised to both Claude Code and Codex, so
//    that users can choose from launch"
//
// What these stories prove that no unit test can: that choosing a harness row
// asks a real control plane over a signed frame, that the order the wheel
// draws is the one the server's answer and its recents produce, that the row
// in the band is what a real launch carries to a real harness, that a launch
// and an accepted switch are remembered as recent by the server, that a render
// while the wheel is turned does not reset it, and that a launch naming a model
// the server has since stopped offering is refused in the operator's sentence.
//
// jsdom has no layout, so the wheel is turned here by writing `scrollTop` or by
// a row's own click (which scrolls to it). How it turns under a finger is the
// device layer's question, and in the end a manual one on the phone.
//
// Its own file because vitest runs files in parallel.
import { test, expect } from 'vitest';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** One wheel row's height (`WHEEL_ROW_PX` in `views/model-wheel.ts`). */
const ROW_PX = 44;

/** The refusal of a launch whose model is no longer offered. Operator (second
 *  card, 11 November): "That model is no longer available. Pick another." */
const NOT_OFFERED = 'That model is no longer available. Pick another.';

/* ---------------------------------------------------------------------------
 * The small rituals every story below needs. Copied rather than imported:
 * importing from a test file runs its stories twice.
 * ------------------------------------------------------------------------- */

/** Opens the launch picker on the browse root with a name and a new folder. */
async function openPicker(phone: Phone, folder: string): Promise<void> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
}

/** The wheel's rows, top to bottom, by id. */
function rows(phone: Phone): (string | null)[] {
  return phone.all('[data-wheel-row]').map((b) => b.getAttribute('data-wheel-row'));
}

/** The row the wheel marks as in the band. */
function centred(phone: Phone): string | null {
  return phone.$('[data-wheel-row][data-centred]')?.getAttribute('data-wheel-row') ?? null;
}

function scroller(phone: Phone): HTMLElement {
  const node = phone.$('[data-model-wheel]');
  if (!node) throw new Error(`no wheel on screen; it reads: ${phone.screen().slice(0, 400)}`);
  return node;
}

/** The index of the row carrying `[data-wheel-first-other]`, or -1. */
function firstOtherIndex(phone: Phone): number {
  return phone.all('[data-wheel-row]').findIndex((b) => b.hasAttribute('data-wheel-first-other'));
}

/** Chooses a harness row and waits for its wheel. */
async function choose(phone: Phone, harness: string): Promise<void> {
  phone.tap(`[data-harness="${harness}"]`);
  await phone.until(`the ${harness} wheel is drawn`, () => rows(phone).length > 0, 20000);
}

/** Chooses the Codex row until its wheel starts with `first`. Each choice asks
 *  the server again, so a recent model the server records just after its
 *  ack is read on the next ask rather than raced. Choosing a row that is
 *  already chosen asks nothing, so the probe chooses Claude Code in between. */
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

/** Taps the launch that creates the typed folder, then waits for its session
 *  to open and take a message. */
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

/** The model the fake Codex was handed on its first `thread/start`. */
function threadStartModels(stack: Stack): (string | undefined)[] {
  return stack.codexJournal()
    .filter((e) => e.method === 'thread/start')
    .map((e) => (e.params as { model?: string } | null)?.model);
}

/** The server's own record of a resident's chosen model. */
function registryModel(stack: Stack, modelId: string): string | undefined {
  const file = path.join(stack.dir, 'residents.json');
  if (!existsSync(file)) return undefined;
  const raw = JSON.parse(readFileSync(file, 'utf8')) as Record<string, { harness_model?: string }>;
  return raw[modelId]?.harness_model;
}

/** How many residents the latest activity map this phone holds lists. */
function residentCount(phone: Phone): number {
  const latest = phone.frames('control').filter((f) => f.type === 'models').at(-1);
  const models = (latest?.body as { models?: unknown[] } | undefined)?.models;
  return Array.isArray(models) ? models.length : 0;
}

/* ---------------------------------------------------------------------------
 * Claude Code: the four aliases, opening on the default, launched untouched
 * ------------------------------------------------------------------------- */

runIf('the Claude Code wheel lists its four models alphabetically, opens on opus, and an untouched launch runs opus', async () => {
  await story('launch-wheel-claude-default', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await openPicker(phone, 'wheel-claude');
    await choose(phone, 'claude-code');

    expect(rows(phone), 'the rows are not the four aliases in alphabetical order')
      .toEqual(['fable', 'haiku', 'opus', 'sonnet']);
    // Nothing used yet, so nothing is set apart as recent.
    expect(firstOtherIndex(phone), 'a separator was drawn with no recent model').toBe(-1);
    // The harness default, by the operator's ruling.
    expect(centred(phone)).toBe('opus');
    expect(scroller(phone).scrollTop, 'the band is not on opus').toBe(2 * ROW_PX);

    const modelId = await launch(phone);
    // What the launch carried, from the server's own record: the fake reports
    // opus with no `--model` too, so the screen alone could not tell.
    expect(registryModel(stack, modelId), 'the launch did not carry the centred model').toBe('opus');

    phone.tap(`[data-model-picker="${modelId}"]`);
    await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${modelId}"]`), 5000);
    await phone.until('the sheet says the harness runs opus',
      () => phone.$('[data-model-now]')?.getAttribute('data-model-now') === 'claude-opus-5', 20000);
  });
}, 90000);

/* ---------------------------------------------------------------------------
 * Codex: a launch and an accepted switch come back first, newest first
 * ------------------------------------------------------------------------- */

runIf('a Codex model launched, then one switched to, open the wheel next time, newest first', async () => {
  await story('launch-wheel-recent-first', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await openPicker(phone, 'wheel-recent-one');
    await choose(phone, 'codex');
    const alphabetical = ['beta-fake', 'delta-fake', 'gpt-5-fake', 'kappa-fake', 'omega-fake', 'zeta-fake'];
    // Six listed, one hidden left out, and no order but the alphabet.
    expect(rows(phone)).toEqual(alphabetical);
    expect(centred(phone), 'the wheel did not open on the first model Codex listed').toBe('gpt-5-fake');

    // The fourth row, tapped: it scrolls into the band.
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

    // A switch in the session the harness accepts is a use as well.
    phone.tap('[data-close-browser]');
    await phone.until('the session is listed', () => phone.$(`[data-resident-open="${first}"]`), 10000);
    phone.openResident(first);
    await phone.until('the session screen is open', () => phone.$('[data-chat]'));
    phone.tap(`[data-model-picker="${first}"]`);
    await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${first}"]`), 5000);
    phone.tap('[data-harness-model="zeta-fake"]');
    await phone.until('the sheet closes', () => phone.$('[data-model-sheet-wrap]') === null, 5000);
    // A switch rides the next turn/start, and a chat handled ahead of it
    // carries none, so each attempt sends another message.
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

/* ---------------------------------------------------------------------------
 * A render while the wheel is turned leaves it where the finger left it
 * ------------------------------------------------------------------------- */

runIf('a render while the wheel is turned keeps the same wheel, its position and its centred row', async () => {
  await story('launch-wheel-survives-renders', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await openPicker(phone, 'wheel-render');
    // A folder named like the resident started below, so the placeholder's
    // predicted name moves when the activity map does: proof the screen drew
    // again, rather than a story that hoped it did.
    phone.typeInto('[data-resident-name]', '');
    phone.typeInto('[data-new-dir]', 'other');
    await choose(phone, 'claude-code');
    expect(phone.$('[data-resident-name]')?.getAttribute('placeholder')).toBe('other');

    // Turned off the row it opened on (opus, the third), so a wheel rebuilt
    // and centred again would be caught by position as well as by identity.
    const wheel = scroller(phone);
    wheel.scrollTop = 3 * ROW_PX;
    wheel.dispatchEvent(new Event('scroll'));
    await phone.until('sonnet is in the band', () => centred(phone) === 'sonnet');

    const other = await stack.startResident('other');
    await phone.until('the new resident is on the activity map', () => phone.activityState(other) !== undefined, 20000);
    await phone.until('the screen drew with the new resident',
      () => phone.$('[data-resident-name]')?.getAttribute('placeholder') === 'other 2', 10000);
    // And a heartbeat after that redraw. The activity map is published only
    // when it changes, so the heartbeat is what keeps arriving on a quiet
    // screen.
    const heartbeat = (): number => phone.frames('control')
      .filter((f) => f.type === 'heartbeat').reduce((max, f) => Math.max(max, f.seq), 0);
    const seen = heartbeat();
    await phone.until('a later heartbeat arrives', () => heartbeat() > seen, 10000);

    expect(phone.$('[data-model-wheel]'), 'the wheel was rebuilt by a render').toBe(wheel);
    expect(wheel.scrollTop, 'a render moved the wheel').toBe(3 * ROW_PX);
    expect(centred(phone), 'a render moved the band').toBe('sonnet');
  });
}, 90000);

/* ---------------------------------------------------------------------------
 * A model Codex stopped offering is refused in the operator's sentence
 * ------------------------------------------------------------------------- */

runIf('a launch from a wheel that still shows a model Codex no longer offers is refused, and nothing starts', async () => {
  const listFile = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..', '..', 'tmp',
    `launch-wheel-not-offered-${process.pid}.json`);
  writeFileSync(listFile, JSON.stringify(['x', 'y', 'z']));
  await story('launch-wheel-not-offered', async (stack) => {
    const one = new Phone(stack);
    await one.open();
    await openPicker(one, 'wheel-stale');
    await choose(one, 'codex');
    expect(rows(one)).toEqual(['x', 'y', 'z']);
    one.tap('[data-wheel-row="y"]');
    await one.until('y is in the band', () => centred(one) === 'y');

    // Codex stops offering y, and another device asks after it did, so the
    // server's last answered offer for the row lacks it.
    writeFileSync(listFile, JSON.stringify(['x', 'z']));
    const two = new Phone(stack);
    await two.open();
    await openPicker(two, 'wheel-fresh');
    // Both phones are drawn into one jsdom document, where radios sharing a
    // name are one group: the second phone choosing Codex would uncheck the
    // first's, and any render of the first phone after that (a reconnect, any
    // frame that redraws its screen) reads no harness chosen and takes its
    // wheel away. Two real devices share no document, so the second phone's
    // radios are given a group of their own before it chooses. The app reads
    // its rows by `data-harness`, never by `name`.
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
    // A refused launch starts nothing, so nothing is waited for: a window
    // long enough for a started resident to reach the map and the journal.
    await testWindow(2000, 'no resident follows the refusal');
    expect(one.$('[data-chat]'), 'a session opened for a refused launch').toBeNull();
    expect(residentCount(one), 'a resident appeared for a refused launch').toBe(residentsBefore);
    expect(threadStartModels(stack).length, 'a Codex thread started for a refused launch').toBe(startsBefore);

    // The control: the same stale wheel, turned to a model still offered,
    // launches, and Codex is handed that model. So the refusal above was
    // about y, not about this wheel or this row.
    one.tap('[data-wheel-row="x"]');
    await one.until('x is in the band', () => centred(one) === 'x');
    one.tap('[data-create-launch]');
    await one.until('the session for x opens', () => one.$('[data-chat]'), 30000);
    await one.until('Codex is handed x', () => threadStartModels(stack).includes('x'), 20000);
    expect(threadStartModels(stack), 'only x started').toEqual(['x']);
  }, { codexModelListFile: listFile });
}, 120000);
