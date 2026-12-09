// @vitest-environment jsdom
//
// These stories launch Codex against fake Ollama through the picker, real control plane
// and shim. The Ollama row offers local and cloud models on one wheel, using the
// labels Ollama and local. The session row, banner and model sheet must
// reflect the choice.
//
// Launch Codex through Ollama with the selected model. Both Claude Code and Codex
// offer model selection at launch. Label locally served models local rather than
// this computer.
//
// The fake Codex journal verifies provider configuration and the model sent on
// `thread/start` and, after a switch, `turn/start`. Screen text alone would pass even if
// the choice never reached the harness. Separate files let vitest run stories in
// parallel.
import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** The first local model is not alphabetically first, distinguishing initial selection
 * from the top displayed row. The pulled cloud model is also in the catalogue to check
 * deduplication by run name. */
const OLLAMA_LOCAL = ['qwen3:0.6b', 'gemma4:e4b', 'nemotron-3-ultra:cloud'];
/** The cloud catalogue supplies bare names, as ollama.com does. */
const OLLAMA_CATALOG = ['glm-5.3', 'clef:27b', 'nemotron-3-ultra'];
/** The offered ids list preserves local response order, then lists unpulled catalogue
 * models under their run names. */
const OFFERED_IDS = ['qwen3:0.6b', 'gemma4:e4b', 'nemotron-3-ultra:cloud', 'glm-5.3:cloud', 'clef:27b-cloud'];

const OLLAMA_ROW = '[data-harness="codex-ollama"]';

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

function eyebrow(phone: Phone): string {
  return phone.$('[data-session-context]')?.textContent ?? '';
}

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

async function pickOllama(phone: Phone, folder: string): Promise<void> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap(OLLAMA_ROW);
}

function usable(phone: Phone, selector: string): boolean {
  const button = phone.$(selector) as HTMLButtonElement | null;
  return button !== null && !button.hidden && !button.disabled;
}

runIf('the Ollama row offers local and cloud models on one wheel, and a cloud model launches under its run name', async () => {
  await story('ollama-launch', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    // The Ollama row must be labelled Ollama.
    expect(phone.screen()).not.toContain('Codex on Ollama');
    await pickOllama(phone, 'ollama-alpha');
    expect(phone.$(OLLAMA_ROW)?.closest('label')?.textContent?.trim()).toBe('Ollama');

    await phone.until('the wheel is drawn', () => wheelRows(phone).length > 0, 10000);
    // Sort by displayed label and tag each row with where it runs, independently of
    // initial selection. The pulled cloud model and its catalogue entry produce one row.
    expect(wheelRows(phone), 'the rows are not the local and cloud models, alphabetical, each tagged')
      .toEqual(['clef:27b cloud', 'gemma4:e4b local', 'glm-5.3 cloud', 'nemotron-3-ultra cloud', 'qwen3:0.6b local']);
    // Initial selection follows Ollama's local response order rather than displayed
    // alphabetical order.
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

    // The journal verifies what the resident's harness process received, beyond what the
    // screen displays.
    const journal = stack.codexJournal();
    const threadStart = journal.find((e) => e.method === 'thread/start');
    expect((threadStart?.params as { model?: string } | undefined)?.model,
      'the centred model did not reach thread/start under its run name').toBe('glm-5.3:cloud');
    const argv = journal.find((e) => e.argv !== undefined && e.pid === threadStart?.pid)?.argv ?? [];
    expect(argv, 'the app-server was not told its provider is Ollama').toContain('model_provider=ollama');
    // Codex reads model metadata from this catalogue. Include every offered id to avoid
    // fallback-metadata warnings on turns using those models.
    const flag = argv.find((a) => a.startsWith('model_catalog_json='));
    expect(flag, 'the app-server was not given a model catalog').toBeDefined();
    const catalogPath = JSON.parse(flag!.slice('model_catalog_json='.length)) as string;
    // Keep the generated catalogue in the stack's scratch directory for teardown. The
    // machine's temporary directory is outside that cleanup.
    expect(path.dirname(catalogPath), 'the catalog was written outside the stack')
      .toBe(path.join(stack.dir, 'tmp'));
    const catalog = JSON.parse(readFileSync(catalogPath, 'utf8')) as { models: { slug: string }[] };
    expect(catalog.models.map((m) => m.slug).sort(), 'the catalog does not list every offered model')
      .toEqual([...OFFERED_IDS].sort());

    await phone.until('the banner names the harness on Ollama and the model',
      () => eyebrow(phone).includes('Codex · Ollama') && eyebrow(phone).includes('glm-5.3:cloud'), 20000);

    phone.tap(`[data-model-picker="${modelId}"]`);
    await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${modelId}"]`), 5000);
    expect(phone.all('[data-model-sheet] [data-wheel-row]').map((b) => b.getAttribute('data-wheel-row')).sort(),
      'the sheet does not offer what the session offers').toEqual([...OFFERED_IDS].sort());
    phone.tap('[data-model-sheet] [data-wheel-row="qwen3:0.6b"]');
    await phone.until('qwen3:0.6b is in the band',
      () => phone.$('[data-model-sheet] [data-wheel-row][data-centred]')?.getAttribute('data-wheel-row') === 'qwen3:0.6b',
      5000);
    phone.tap('[data-model-sheet] [data-model-sheet-switch]');
    await phone.until('the sheet closes on Switch',
      () => phone.$('[data-model-sheet-wrap]') === null, 5000);
    // Inbound workers can deliver chat before the switch, omitting the new model
    // parameter. Send another message until a turn includes it.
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
