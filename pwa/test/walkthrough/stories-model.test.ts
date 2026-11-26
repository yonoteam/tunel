// @vitest-environment jsdom
//
// These stories verify model reports and signed `set_harness_model` requests across the
// shim, daemon, activity map, encrypted connection and view. Unit tests supply
// `HarnessModelState`, `Sink` transcripts and `ModelRow` values independently, so they
// can pass with a broken connection between components. Four inert controls previously
// passed unit tests in this repository. Separate story files let vitest run them in
// parallel.
//
// Claude receives `/model <alias>` on stdin and reports its model in each turn's `init`.
// The fake harness changes that report only after receiving the command. Its offered
// aliases differ from reported ids, so no Claude row is selected. The Codex story also
// checks a selected row to prevent the negative Claude assertion passing with selection
// rendering deleted.
//
// Codex receives `model` on the next `turn/start`. The request bytes in
// `Stack.codexJournal()` verify delivery more directly than a report in the trace.
//
// The sheet offers only reported models. Refusal stories therefore use
// `Phone.asThisDevice` to send an otherwise unavailable choice over that device's Noise
// session. They check the exact server sentences because an absent list requires
// restarting the session, while a model absent from a reported list requires a different
// choice. No capture of Claude's reply to an unknown model name exists, so no story
// asserts one. Asserting a guessed reply would only verify the parser against that guess.
import { test, expect } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));


async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}

function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

/** The Claude shim clears its running-turn flag only on `result`. Waiting only for the
 * assistant echo would race that record and could make the switch return `busy`. The
 * launch mandate is also a turn, so settle it before opening the picker.
 *
 * Read the closing record from the cache because the view suppresses a `result` that
 * repeats the assistant reply. Also check the rendered echo to verify the operator's
 * reply is visible. */
async function settleTurn(phone: Phone, modelId: string, text: string): Promise<void> {
  say(phone, text);
  await phone.until(`the turn started by "${text}" ends`,
    () => phone.screen().includes(`echo: ${text}`)
      && phone.frames(`trace/${modelId}`).some((frame) => {
        const body = frame.body as { type?: unknown; result?: unknown } | null;
        return body?.type === 'result' && body.result === `echo: ${text}`;
      }), 25000);
}

/** Read the visible context line as text, but read pending state from
 * `data-harness-model-pending`. Parsing the folder/model separator would couple a state
 * assertion to display punctuation. */
function eyebrow(phone: Phone): string {
  return phone.$('[data-session-context]')?.textContent ?? '';
}

function pendingArrow(phone: Phone): string | null {
  return phone.$('[data-session-context]')?.getAttribute('data-harness-model-pending') ?? null;
}

async function openModelSheet(phone: Phone, modelId: string): Promise<void> {
  phone.tap(`[data-model-picker="${modelId}"]`);
  await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${modelId}"]`), 5000);
}

function offeredModels(phone: Phone): (string | null)[] {
  return phone.all('[data-harness-model]').map((b) => b.getAttribute('data-harness-model'));
}

/** The registry shared by the daemon and CLI persists the chosen model independently of
 * the phone's display. The state reader `Stack.registryState` reads this file too. */
function registryRecord(stack: Stack, modelId: string): { harness_model?: string } | undefined {
  const registryPath = path.join(stack.dir, 'residents.json');
  if (!existsSync(registryPath)) return undefined;
  const raw = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, { harness_model?: string }>;
  return raw[modelId];
}

/** Launch through the app for stop stories: outside systemd, the daemon can confirm a
 * child's death only if it launched the process and retained its handle. A CLI-launched
 * resident returned "Nothing was running to stop." in the pick-up scenario. The helper is
 * copied from `launchFromTheApp` because importing a test file runs its stories twice. */
async function launchClaude(phone: Phone, folder: string): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap('[data-harness="claude-code"]');
  phone.tap('[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
  // Wait for `running`: chat sent before the shim reconnects is refused as not connected
  // and is not queued.
  await phone.untilTakesMessages(modelId);
  say(phone, 'still there');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
  return modelId;
}

/** This helper follows the Codex launch flow in `stories-codex.test.ts`. Importing that
 * test file would run its stories twice. */
async function launchCodex(phone: Phone, folder: string): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap('[data-harness="codex"]');
  phone.tap('[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
  // The launch acknowledgement precedes the shim's connection. Wait for `running`, since
  // chat arriving before that connection is refused and is not queued.
  await phone.untilTakesMessages(modelId);
  say(phone, 'still there');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
  return modelId;
}


// The harness's next-turn report verifies that the selected alias reached the process and
// changed its model.
runIf('a Claude session names its model, and a tap on the banner switches what the harness runs', async () => {
  await story('model-switch-claude', async (stack) => {
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);
    await phone.untilTakesMessages(modelId);
    // The launch mandate is a turn. Switching during it returns `busy` without changing
    // the harness, so settle it before testing the switch.
    await settleTurn(phone, modelId, 'good morning');

    // A default launch passes no `--model`. This report must therefore propagate the
    // harness default through the shim, daemon slot, activity map and view.
    await phone.until('the session names the model it is running',
      () => eyebrow(phone).includes('claude-opus-5'), 20000);

    await openModelSheet(phone, modelId);
    // The current-model line preserves the reported id without mapping it to an alias.
    expect(phone.$('[data-model-now]')?.getAttribute('data-model-now')).toBe('claude-opus-5');
    expect(phone.$('[data-model-none]'), 'a session that has reported is not shown the never-reported sentence')
      .toBeNull();
    expect(offeredModels(phone)).toEqual(['opus', 'sonnet', 'haiku', 'fable']);
    // Offered aliases differ from the reported id. The Codex story checks positive
    // selection too, so deleting selection rendering cannot satisfy both stories.
    expect(phone.all('[data-model-current]'), 'a Claude row was ticked against an id it cannot equal')
      .toHaveLength(0);

    phone.tap('[data-harness-model="sonnet"]');
    // Choosing a model submits immediately, matching the harness chooser's single-tap
    // interaction.
    await phone.until('the sheet closes on the tap that picks',
      () => phone.$('[data-model-sheet-wrap]') === null, 5000);

    // The arrow shows the reported model and accepted choice while the change is pending
    // until the next turn.
    await phone.until('the eyebrow shows the switch is owed',
      () => pendingArrow(phone) === 'sonnet', 20000);
    expect(eyebrow(phone)).toContain('claude-opus-5 → sonnet');

    // The fake harness emits this sentence only after a `/model` command. Wait for it
    // before sending chat: inbound workers can deliver frames out of order. If chat
    // starts a turn first, the switch returns `busy` without changing the harness.
    // Sending chat immediately after the tap reproduced a `busy` acknowledgement on both
    // observed attempts.
    await phone.until('the harness says what it was asked to do',
      // Markdown renders the harness sentence's backticks as a code span, without literal
      // backticks.
      () => phone.screen().includes('Set model to Sonnet 5 for this session only'), 20000);

    // The next `init` changes only after the fake harness receives `/model sonnet`,
    // establishing that the command reached the process.
    say(phone, 'which model are you');
    await phone.until('the resident answers', () => phone.screen().includes('echo: which model are you'), 20000);
    await phone.until('the harness reports the model it was switched to',
      () => eyebrow(phone).includes('claude-sonnet-5'), 20000);
    // Clear the arrow on the changed report, since the reported id never equals the
    // chosen alias.
    expect(pendingArrow(phone), 'the arrow is still owed after the harness moved').toBeNull();
    expect(eyebrow(phone)).not.toContain('→');

    // Persistence enables relaunch with this choice. The stop-and-pick-up story verifies
    // that behavior.
    expect(registryRecord(stack, modelId)?.harness_model).toBe('sonnet');
  });
}, 90000);


// Persist the choice in the registry rather than on the `resume` action: both
// `stop --interrupt` and the terminal's `tunel-cp resume` relaunch without a signed phone
// payload. Both must preserve the model when running unwatched. Stop after the choice is
// stored but before another turn, leaving `claude-opus-5` as the last report. A later
// `claude-haiku-5` report must then come from a fresh harness launched with `--model haiku`
// from the registry.
runIf('a model chosen from the phone comes back after a stop and a pick-up', async () => {
  await story('model-survives-a-stop', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchClaude(phone, 'beta');
    await settleTurn(phone, modelId, 'good morning');

    await phone.until('the session names the model it is running',
      () => eyebrow(phone).includes('claude-opus-5'), 20000);

    await openModelSheet(phone, modelId);
    phone.tap('[data-harness-model="haiku"]');
    await phone.until('the sheet closes on the tap that picks',
      () => phone.$('[data-model-sheet-wrap]') === null, 5000);

    await phone.until('the harness says what it was asked to do',
      // Markdown renders the harness sentence's backticks as a code span, without literal
      // backticks.
      () => phone.screen().includes('Set model to Haiku 5 for this session only'), 20000);

    // Wait for the registry write so the stop cannot race persistence of the chosen
    // model.
    await until('the server records the chosen model',
      () => registryRecord(stack, modelId)?.harness_model === 'haiku', 30000);
    // No further turn has run, so the current report must still name the launch model.
    expect(eyebrow(phone)).toContain('claude-opus-5');

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'), 15000);
    phone.tap('[data-pick-up]');
    await phone.until('the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'), 30000);

    // The new harness reports its launch model in its first `init`. No other action in
    // this story applies `haiku` to a running harness.
    await phone.until('the relaunched resident came back on the chosen model',
      () => eyebrow(phone).includes('claude-haiku-5'), 30000);
    expect(eyebrow(phone), 'the relaunch reverted to the harness default')
      .not.toContain('claude-opus-5');
  });
}, 120000);


// Reject an unoffered model before forwarding to the harness. Return the refusal in the
// nonce-correlated acknowledgement, since a trace record without the nonce would leave
// the sheet waiting.
runIf('a model this session does not offer is refused, in the server\'s own words', async () => {
  await story('model-refused-not-offered', async (stack) => {
    const modelId = await stack.startResident('gamma');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);
    await settleTurn(phone, modelId, 'good morning');

    // A reported list distinguishes an unoffered-model refusal from an absent-list
    // refusal.
    await phone.until('the session has reported what it offers',
      () => eyebrow(phone).includes('claude-opus-5'), 20000);
    await openModelSheet(phone, modelId);
    expect(offeredModels(phone)).toContain('sonnet');
    expect(offeredModels(phone), 'the sheet offered a model the resident never did')
      .not.toContain('gpt-5-fake');
    phone.tap('[data-model-sheet-no]');
    await phone.until('the sheet closes', () => phone.$('[data-model-sheet-wrap]') === null, 5000);

    // The sheet cannot compose this choice. Send through this device so its own nonce
    // correlates the acknowledgement. Another device's switch must not produce a result
    // on this phone.
    phone.asThisDevice((conn) => conn.sendSetHarnessModel(modelId, 'gpt-5-fake'));

    await openModelSheet(phone, modelId);
    await phone.until('the server refuses the switch',
      () => phone.$('[data-model-result="refused"]'), 30000);
    expect(phone.$('[data-model-status]')?.getAttribute('data-model-status')).toBe('acknowledged');
    // Preserve the server's sentence, which distinguishes the refusal reasons.
    expect(phone.screen()).toContain('That model is not one this session offers.');
    expect(phone.screen(), 'the other refusal\'s sentence was shown for this condition')
      .not.toContain('has not said which models it offers');
    // A refused choice schedules no model change, so showing a pending arrow would
    // misrepresent it.
    expect(pendingArrow(phone)).toBeNull();
    expect(eyebrow(phone)).toContain('claude-opus-5');
  });
}, 90000);

// Exercise an absent list with an app-server that does not implement `model/list`, as
// older versions may not. Do not simulate it by clearing client state.
runIf('a session that named no models offers none, and every switch is refused with the sentence that has an answer', async () => {
  process.env.FAKE_CODEX_MODEL_LIST = 'none';
  try {
    await story('model-refused-no-list', async (stack) => {
      const phone = new Phone(stack);
      await phone.open();
      const modelId = await launchCodex(phone, 'codex-nolist');

      // The reply to `thread/start` reports the running model independently of the
      // available-model list. The sheet must represent both facts.
      await phone.until('the session names the model it is running',
        () => eyebrow(phone).includes('gpt-5-fake'), 20000);
      await openModelSheet(phone, modelId);
      expect(phone.$('[data-model-now]')?.getAttribute('data-model-now')).toBe('gpt-5-fake');
      expect(offeredModels(phone), 'a session that reported no list still offered rows').toHaveLength(0);
      // With no offered models, dismissal is the only way out of this modal.
      expect(phone.$('[data-model-sheet-no]')).not.toBeNull();

      // An absent list causes refusal even when the requested name matches the running
      // model.
      phone.asThisDevice((conn) => conn.sendSetHarnessModel(modelId, 'gpt-5-fake'));
      await phone.until('the server refuses the switch',
        () => phone.$('[data-model-result="refused"]'), 30000);
      expect(phone.screen()).toContain('This session has not said which models it offers yet.');
      expect(phone.screen()).toContain('stop and start it to change the model.');
      expect(phone.screen(), 'the other refusal\'s sentence was shown for this condition')
        .not.toContain('That model is not one this session offers.');
    });
  } finally {
    delete process.env.FAKE_CODEX_MODEL_LIST;
  }
}, 120000);


// Check the actual `turn/start` request in `codexJournal()`. A visible name alone does
// not establish delivery to the harness. Codex also verifies positive row selection,
// without which Claude's no-selection assertion could pass with selection rendering
// deleted.
runIf('a Codex session offers the models it listed, ticks the one it runs, and a switch reaches the next turn', async () => {
  await story('model-switch-codex', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-model');

    await phone.until('the session names the model it is running',
      () => eyebrow(phone).includes('gpt-5-fake'), 20000);

    await openModelSheet(phone, modelId);
    expect(phone.$('[data-model-now]')?.getAttribute('data-model-now')).toBe('gpt-5-fake');
    // Exclude models marked `hidden` and offer ids. Sending a display name back as a
    // choice would be refused.
    expect(offeredModels(phone)).toEqual(['gpt-5-fake', 'gpt-5-fake-mini']);
    expect(phone.screen(), 'a display name reached the operator instead of an id')
      .not.toContain('GPT-5 Fake Mini');
    expect(phone.all('[data-model-current]')).toHaveLength(1);
    expect(phone.$('[data-model-current]')?.getAttribute('data-harness-model')).toBe('gpt-5-fake');

    phone.tap('[data-harness-model="gpt-5-fake-mini"]');
    await phone.until('the sheet closes on the tap that picks',
      () => phone.$('[data-model-sheet-wrap]') === null, 5000);

    // The choice applies on the next fresh `turn/start`, without changing a turn in
    // progress. Keep the arrow until the accepted request reports the model.
    await phone.until('the eyebrow shows the switch is owed',
      () => pendingArrow(phone) === 'gpt-5-fake-mini', 20000);

    // Inbound workers can deliver chat before the switch even if the device sends the
    // switch first. That turn has no model parameter, leaving the choice for a subsequent
    // turn. Send further messages rather than requiring the first attempt to apply it.
    const deadline = Date.now() + 25000;
    for (let n = 1; ; n += 1) {
      say(phone, `after the switch ${n}`);
      try {
        // Codex reports the model accepted for the turn. Require the pending arrow to
        // disappear too: the pending text `gpt-5-fake → gpt-5-fake-mini` already contains
        // the new name and satisfied an earlier check before the change applied.
        await phone.until('the resident reports the model it took a turn under',
          () => pendingArrow(phone) === null && eyebrow(phone).includes('gpt-5-fake-mini'), 6000);
        break;
      } catch (e) {
        if (Date.now() > deadline) throw e;
      }
    }
    expect(eyebrow(phone), 'the arrow is still owed after the harness moved').not.toContain('→');

    // The journal records request bytes, while the trace records the harness response.
    const starts = stack.codexJournal().filter((e) => e.method === 'turn/start');
    const carried = starts.map((e) => (e.params as { model?: string } | null)?.model);
    expect(carried, 'the chosen model never reached the harness on a turn')
      .toContain('gpt-5-fake-mini');
    // The initial request must omit the model, establishing that only the switch adds the
    // parameter.
    expect(carried[0], 'a model reached the harness before anything asked for one').toBeUndefined();
  });
}, 120000);
