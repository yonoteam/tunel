// @vitest-environment jsdom
//
// Codex on Ollama, driven end to end against a fake Ollama.
//
// The operator: "using Ollama to launch the Codex harness with the model of
// my choice". So the story is the launch picker's third row, the model list it
// asks Ollama for, the launch that carries the chosen name to a real control
// plane and a real shim, and what the operator then reads on the row, in the
// banner and in the model sheet.
//
// Since the launch wheel, the row is the wheel's third: the operator's
// "this model picker could be generalised to both Claude Code and Codex, so
// that users can choose from launch", with the row reading "Ollama", the
// local and cloud models on one wheel, and the tag for a model on this
// computer the operator's word: "“this computer” could be replaced with
// “local”".
//
// What only the fake Codex's journal can say is asserted there: that the
// app-server was told its provider is Ollama, and that the chosen model went
// out on `thread/start` and, after a switch, on `turn/start`. A screen naming
// the model would pass just as well if the name had never left the phone.
//
// Its own file because vitest runs files in parallel.
import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The local Ollama's list, in the order it answers it: a local model that
 *  is not alphabetically first leads, so "opens on the first local" is not
 *  also "opens on the top row", and a cloud model pulled under its run name
 *  that the catalogue also lists. */
const OLLAMA_LOCAL = ['qwen3:0.6b', 'gemma4:e4b', 'nemotron-3-ultra:cloud'];
/** Ollama's cloud catalogue, as ollama.com lists it: bare names. */
const OLLAMA_CATALOG = ['glm-5.3', 'clef:27b', 'nemotron-3-ultra'];
/** What the shim offers the session: the local list in Ollama's order, then
 *  each catalogue model not already pulled, under its run name. */
const OFFERED_IDS = ['qwen3:0.6b', 'gemma4:e4b', 'nemotron-3-ultra:cloud', 'glm-5.3:cloud', 'clef:27b-cloud'];

const OLLAMA_ROW = '[data-harness="codex-ollama"]';

/** Sends a message from the composer, the way a thumb does. */
function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

/** The line under the session bar: folder, harness on Ollama, model. */
function eyebrow(phone: Phone): string {
  return phone.$('[data-session-context]')?.textContent ?? '';
}

/** The wheel's rows, top to bottom, as what each shows: its label and its tag. */
function wheelRows(phone: Phone): string[] {
  return phone.all('[data-wheel-row]').map((row) => {
    const name = row.querySelector('.model-wheel-name')?.textContent ?? '';
    const place = row.querySelector('[data-wheel-place]')?.textContent ?? '';
    return `${name} ${place}`;
  });
}

function centred(phone: Phone): string | null {
  return phone.$('[data-wheel-row][data-centred]')?.getAttribute('data-wheel-row') ?? null;
}

function note(phone: Phone): string {
  return phone.$('[data-ollama-models-note]')?.textContent ?? '';
}

/** Opens the launch picker on the browse root and picks the Ollama row. */
async function pickOllama(phone: Phone, folder: string): Promise<void> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap(OLLAMA_ROW);
}

/** Whether a launch control can be used: drawn, shown, and enabled. */
function usable(phone: Phone, selector: string): boolean {
  const button = phone.$(selector) as HTMLButtonElement | null;
  return button !== null && !button.hidden && !button.disabled;
}

runIf('the Ollama row offers local and cloud models on one wheel, and a cloud model launches under its run name', async () => {
  await story('ollama-launch', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    // The operator: the Ollama row says "Ollama".
    expect(phone.screen()).not.toContain('Codex on Ollama');
    await pickOllama(phone, 'ollama-alpha');
    expect(phone.$(OLLAMA_ROW)?.closest('label')?.textContent?.trim()).toBe('Ollama');

    await phone.until('the wheel is drawn', () => wheelRows(phone).length > 0, 10000);
    // Alphabetical by what each row shows, each tagged where it runs, and the
    // pulled cloud model and its catalogue entry one row.
    expect(wheelRows(phone), 'the rows are not the local and cloud models, alphabetical, each tagged')
      .toEqual(['clef:27b cloud', 'gemma4:e4b local', 'glm-5.3 cloud', 'nemotron-3-ultra cloud', 'qwen3:0.6b local']);
    // Opens on the first local model Ollama listed, by the operator's ruling.
    expect(centred(phone), 'the wheel did not open on the first local model').toBe('qwen3:0.6b');
    expect(usable(phone, '[data-create-launch]'), 'the launch is not offered with a model in the band').toBe(true);

    phone.tap('[data-wheel-row="glm-5.3:cloud"]');
    await phone.until('glm-5.3 is in the band', () => centred(phone) === 'glm-5.3:cloud');
    phone.tap('[data-create-launch]');
    await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
    const modelId = phone.$('[data-session]')?.getAttribute('data-session');
    if (!modelId) throw new Error(`the launched session carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
    await phone.untilTakesMessages(modelId);
    say(phone, 'still there');
    await phone.until('the resident answers', () => phone.screen().includes('echo: still there'), 20000);

    // What the client asked the harness for, which no screen can show. The
    // resident's own process is the one that started the thread.
    const journal = stack.codexJournal();
    const threadStart = journal.find((e) => e.method === 'thread/start');
    expect((threadStart?.params as { model?: string } | undefined)?.model,
      'the centred model did not reach thread/start under its run name').toBe('glm-5.3:cloud');
    const argv = journal.find((e) => e.argv !== undefined && e.pid === threadStart?.pid)?.argv ?? [];
    expect(argv, 'the app-server was not told its provider is Ollama').toContain('model_provider=ollama');
    // The catalog Codex reads its model metadata from names every offered id.
    const flag = argv.find((a) => a.startsWith('model_catalog_json='));
    expect(flag, 'the app-server was not given a model catalog').toBeDefined();
    const catalogPath = JSON.parse(flag!.slice('model_catalog_json='.length)) as string;
    // Written in the stack's own temporary directory, which goes with the
    // stack, never in the machine's, which nothing here empties.
    expect(path.dirname(catalogPath), 'the catalog was written outside the stack')
      .toBe(path.join(stack.dir, 'tmp'));
    const catalog = JSON.parse(readFileSync(catalogPath, 'utf8')) as { models: { slug: string }[] };
    expect(catalog.models.map((m) => m.slug).sort(), 'the catalog does not list every offered model')
      .toEqual([...OFFERED_IDS].sort());

    await phone.until('the banner names the harness on Ollama and the model',
      () => eyebrow(phone).includes('Codex · Ollama') && eyebrow(phone).includes('glm-5.3:cloud'), 20000);

    // The session's own sheet offers the same models, and a switch rides the
    // next turn.
    phone.tap(`[data-model-picker="${modelId}"]`);
    await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${modelId}"]`), 5000);
    expect(phone.all('[data-harness-model]').map((b) => b.getAttribute('data-harness-model')).sort(),
      'the sheet does not offer what the session offers').toEqual([...OFFERED_IDS].sort());
    phone.tap('[data-harness-model="qwen3:0.6b"]');
    await phone.until('the sheet closes on the tap that picks',
      () => phone.$('[data-model-sheet-wrap]') === null, 5000);
    // A chat handled ahead of the switch carries none, so each attempt sends
    // another message.
    const carried = (): (string | undefined)[] => stack.codexJournal()
      .filter((e) => e.method === 'turn/start')
      .map((e) => (e.params as { model?: string } | null)?.model);
    let tick = 0;
    await phone.until('the next turn carries the switched model', () => {
      if (carried().includes('qwen3:0.6b')) return true;
      if (tick++ % 40 === 0) say(phone, `after the switch ${tick}`);
      return false;
    }, 30000);
  }, { ollama: OLLAMA_LOCAL, ollamaCatalog: OLLAMA_CATALOG });
}, 120000);

runIf('with no Ollama answering, the picker says so and offers no launch', async () => {
  await story('ollama-unreachable', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await pickOllama(phone, 'ollama-none');
    await phone.until('the picker says Ollama is not answering',
      () => note(phone) === 'Ollama is not answering on this computer.', 10000);
    expect(wheelRows(phone)).toEqual([]);
    expect(usable(phone, '[data-create-launch]'), 'a launch was offered with no Ollama').toBe(false);
    expect(usable(phone, '[data-launch-here]'), 'a launch was offered with no Ollama').toBe(false);

    // The other rows are untouched by it: plain Codex launches as it always did.
    phone.tap('[data-harness="codex"]');
    expect(phone.$('[data-ollama-models-note]'), 'the Ollama sentence outlived its row').toBeNull();
    expect(usable(phone, '[data-create-launch]')).toBe(true);
  });
}, 60000);

runIf('with Ollama and its catalogue both answering empty lists, the picker says to pull a model', async () => {
  await story('ollama-empty', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await pickOllama(phone, 'ollama-empty');
    await phone.until('the picker says Ollama has no models',
      () => note(phone) === 'Ollama has no models yet. Pull one on this computer first.', 10000);
    expect(wheelRows(phone)).toEqual([]);
    expect(usable(phone, '[data-create-launch]'), 'a launch was offered with no model to run').toBe(false);
    expect(usable(phone, '[data-launch-here]'), 'a launch was offered with no model to run').toBe(false);
  }, { ollama: [], ollamaCatalog: [] });
}, 60000);
