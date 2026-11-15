// @vitest-environment jsdom
//
// Choosing which model a resident runs, driven end to end.
//
// Every layer below this one is green with the chain broken. The Rust units
// hand a hand-made `HarnessModelState` to the daemon's own slot; the shim
// units feed a canned transcript to a `Sink` with no daemon behind it; the
// view units call `renderModelSheet` with a hand-made `ModelRow`. None of them
// says whether a real harness's account of its own model survives the adapter,
// folds into the activity map, rides the wire and reaches the banner — or
// whether a signed `set_harness_model` a real device sends actually reaches a
// real harness process and changes what it runs. A control can be present,
// wired and inert and pass every one of those tests; that has happened four
// times in this repository.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
//
// ## What each half proves, and why the two harnesses are asked differently
//
// **Claude** is switched by writing `/model <alias>` onto the stdin the shim
// already writes to, and it states its model only in the `init` record at the
// head of each turn. So "the model reached the harness process" is proved
// here by what the *harness* reports afterwards: `fixtures/fake-harness.sh`
// changes what its `init` names only on receiving that line, so a banner that
// comes to read `claude-sonnet-5` cannot have got there any other way. The
// aliases it offers (`opus`, `sonnet`, `haiku`, `fable`) are never equal to
// the ids it reports, so no Claude row is ever ticked — an assertion that is
// worth nothing unless the tick renders for the harness whose ids do match,
// which is why the Codex story below asserts the positive half.
//
// **Codex** takes `model` as a parameter of the next `turn/start`, so the
// proof there is stronger and more direct: `Stack.codexJournal()` is the bytes
// the client actually sent, and the assertion is that the chosen id is on the
// request the harness was given. A trace cannot answer that; only the journal
// can.
//
// ## The refusals are the control plane's, and they are reached from a device
//
// The sheet can only offer what the resident reported, so no tap on it can
// ever name a model the control plane will refuse — which is the design
// working, not a gap. The refusal is provoked the way it actually happens: a
// device sending a switch for a model this resident does not offer, over its
// own real Noise session (`Phone.asThisDevice`, whose doc comment names
// exactly this — a frame this device sends that the app itself will never
// compose). Both refusal sentences are asserted verbatim, because they are
// answered differently — one by restarting the session, the other not — and
// the whole reason there are two is that explaining either with the other
// sends the operator somewhere useless.
//
// Nothing here tests what Claude answers for a name it does not know. That
// was never captured, and a test written to a guessed sentence proves only
// that the parser matches the guess.
import { test, expect } from 'vitest';
import { existsSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/* ---------------------------------------------------------------------------
 * The small rituals every story below needs
 * ------------------------------------------------------------------------- */

/** Opens a session from the list, the way a thumb does. */
async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}

/** Sends a message from the composer, the way a thumb does. */
function say(phone: Phone, text: string): void {
  phone.typeInto('[data-chat]', text);
  phone.slide('[data-send]');
}

/** Sends a message and waits for the `result` record that ends its turn.
 *
 *  Not merely for the echo. The Claude shim refuses a switch while a turn is
 *  running and clears that flag on the `result` record and nothing else, so a
 *  story that tapped the sheet after seeing only the assistant line would be
 *  racing the record that makes the tap answerable. A resident's own launch
 *  mandate is a turn like any other, which is why every Claude story here
 *  settles one before it touches the picker: the tap would otherwise land
 *  mid-mandate and be answered `busy`, which is not a failure but is not what
 *  these stories are about.
 *
 *  The `result` is read from the phone's cache, not from the screen: it says
 *  again what the assistant line already said, so the conversation draws
 *  nothing for it. The echo is still asked of the screen, because the reply is
 *  what the operator sees. */
async function settleTurn(phone: Phone, modelId: string, text: string): Promise<void> {
  say(phone, text);
  await phone.until(`the turn started by "${text}" ends`,
    () => phone.screen().includes(`echo: ${text}`)
      && phone.frames(`trace/${modelId}`).some((frame) => {
        const body = frame.body as { type?: unknown; result?: unknown } | null;
        return body?.type === 'result' && body.result === `echo: ${text}`;
      }), 25000);
}

/** The line under the session bar — folder, model, and the pending arrow. Read
 *  as text where the sentence matters and off `data-harness-model-pending`
 *  where the state does, because the line is one string with a folder in it
 *  and parsing the separator back out would be asserting on the separator. */
function eyebrow(phone: Phone): string {
  return phone.$('[data-session-context]')?.textContent ?? '';
}

function pendingArrow(phone: Phone): string | null {
  return phone.$('[data-session-context]')?.getAttribute('data-harness-model-pending') ?? null;
}

/** Opens the model sheet from the title in the session bar. */
async function openModelSheet(phone: Phone, modelId: string): Promise<void> {
  phone.tap(`[data-model-picker="${modelId}"]`);
  await phone.until('the model sheet opens', () => phone.$(`[data-model-sheet="${modelId}"]`), 5000);
}

function offeredModels(phone: Phone): (string | null)[] {
  return phone.all('[data-harness-model]').map((b) => b.getAttribute('data-harness-model'));
}

/** The server's own record for a resident, read out of the registry file the
 *  daemon and the one-shot CLI share — the same source `Stack.registryState`
 *  reads a state word from, and the only place the *chosen* model is kept.
 *  What the phone believes is a separate question, asked separately. */
function registryRecord(stack: Stack, modelId: string): { harness_model?: string } | undefined {
  const registryPath = path.join(stack.dir, 'residents.json');
  if (!existsSync(registryPath)) return undefined;
  const raw = JSON.parse(readFileSync(registryPath, 'utf8')) as Record<string, { harness_model?: string }>;
  return raw[modelId];
}

/** Starts a Claude resident the way the operator does — the folder picker,
 *  name, Claude selection, then Create & launch. Copied from
 *  `stories.test.ts`'s own `launchFromTheApp`, for the reason every helper in
 *  these files is copied: importing from a test file runs its stories twice.
 *
 *  Used rather than `Stack.startResident` wherever a story stops a resident.
 *  A resident the daemon launched is a child it holds a handle on; one started
 *  by the one-shot `tunel-cp start` is not, and outside systemd this stack's
 *  launcher cannot confirm a death it never had a handle for — a stop asked
 *  for on one of those is answered "Nothing was running to stop." Measured,
 *  not assumed: the pick-up story below was written against `startResident`
 *  first and this is what it did. */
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
  // A chat sent before the shim has dialled back in is refused "not
  // connected", with no queue behind it, so the message waits for running.
  await phone.untilTakesMessages(modelId);
  say(phone, 'still there');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
  return modelId;
}

/** Starts a Codex resident the way the operator has to: the folder picker, a
 *  name, select Codex inline, then Create & launch. Copied from
 *  `stories-codex.test.ts` for the reason every helper in these files is
 *  copied — importing from a test file runs its stories a second time. */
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
  // The control plane acks a launch when the unit starts, before the shim has
  // dialled back in, and a chat arriving in that window is refused outright
  // with no queue behind it — so the message waits for the resident to read
  // running.
  await phone.untilTakesMessages(modelId);
  say(phone, 'still there');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
  return modelId;
}

/* ---------------------------------------------------------------------------
 * Claude: the sheet, the tap, and the model the harness comes back running
 * ------------------------------------------------------------------------- */

// The story the feature exists for. Its assertion is not that a button exists
// — it is that the string on the button reached a harness process and changed
// what that process reports about itself, one turn later, out of the harness's
// own account rather than out of what the phone hoped its tap did.
runIf('a Claude session names its model, and a tap on the banner switches what the harness runs', async () => {
  await story('model-switch-claude', async (stack) => {
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);
    await phone.untilTakesMessages(modelId);
    // The launch mandate is a turn, and a switch asked for inside one is
    // answered `busy` without touching the harness. Settled first, so what
    // this story goes on to assert is about the switch and not about timing.
    await settleTurn(phone, modelId, 'good morning');

    // What the harness said at start-up, carried shim -> daemon slot ->
    // publish -> row -> screen. A default launch passes no `--model`, so this
    // is the harness's own default and not something a test arranged.
    await phone.until('the session names the model it is running',
      () => eyebrow(phone).includes('claude-opus-5'), 20000);

    await openModelSheet(phone, modelId);
    // Printed exactly as the harness said it, with no mapping — the `now` line
    // is the only thing that carries the current model on this harness.
    expect(phone.$('[data-model-now]')?.getAttribute('data-model-now')).toBe('claude-opus-5');
    expect(phone.$('[data-model-none]'), 'a session that has reported is not shown the never-reported sentence')
      .toBeNull();
    // The four aliases the shim offers, in its own order.
    expect(offeredModels(phone)).toEqual(['opus', 'sonnet', 'haiku', 'fable']);
    // And not one of them ticked: the offers are aliases and the report is an
    // id, so the two strings are never equal here. This assertion is only
    // worth something because the Codex story below watches the tick actually
    // render for the harness whose ids do match — on its own it would pass
    // just as well with the tick deleted outright.
    expect(phone.all('[data-model-current]'), 'a Claude row was ticked against an id it cannot equal')
      .toHaveLength(0);

    phone.tap('[data-harness-model="sonnet"]');
    // The tap that picks is the tap that asks — no confirm step, the way the
    // harness chooser launches on the tap that names a harness.
    await phone.until('the sheet closes on the tap that picks',
      () => phone.$('[data-model-sheet-wrap]') === null, 5000);

    // The pending arrow, which is the whole of the pending state. It says what
    // was running and what was asked for, and it is still owed here because
    // the switch takes effect on the *next* turn.
    await phone.until('the eyebrow shows the switch is owed',
      () => pendingArrow(phone) === 'sonnet', 20000);
    expect(eyebrow(phone)).toContain('claude-opus-5 → sonnet');

    // The harness's own account of the line it was handed, in the operator's
    // transcript. This is the first half of "the model reached the harness
    // process": `fake-harness.sh` says this sentence on receiving a `/model`
    // message and on nothing else.
    //
    // Waited on before the next message is sent, and not only for the
    // assertion's sake. Inbound frames are handled by a pool of workers, so
    // two frames this device sent in order do not necessarily reach a shim in
    // order — and a chat that overtakes the switch starts a turn, which is
    // answered `busy` without touching the harness. Reproduced rather than
    // reasoned about: an earlier version of this story typed its next message
    // straight after the tap, and the ack this stack stored for it was
    // `{"result":"busy"}` on both runs that got this far.
    await phone.until('the harness says what it was asked to do',
      // The harness's sentence is a model bubble, drawn from markdown: its
      // backticks are a code span on screen, not characters.
      () => phone.screen().includes('Set model to Sonnet 5 for this session only'), 20000);

    // The next turn. Its `init` is where the harness states the model it is
    // now running, and `fake-harness.sh` moves that only on receiving the
    // `/model sonnet` line this tap sent — so this is the assertion that the
    // model reached the harness process.
    say(phone, 'which model are you');
    await phone.until('the resident answers', () => phone.screen().includes('echo: which model are you'), 20000);
    await phone.until('the harness reports the model it was switched to',
      () => eyebrow(phone).includes('claude-sonnet-5'), 20000);
    // And the arrow clears on that change, never on equality with the alias
    // that was tapped — which on this harness never becomes true at all.
    expect(pendingArrow(phone), 'the arrow is still owed after the harness moved').toBeNull();
    expect(eyebrow(phone)).not.toContain('→');

    // The server kept the choice, which is what makes it survive a relaunch;
    // the story below is what proves it actually does.
    expect(registryRecord(stack, modelId)?.harness_model).toBe('sonnet');
  });
}, 90000);

/* ---------------------------------------------------------------------------
 * The choice survives a stop
 * ------------------------------------------------------------------------- */

// The design's own worst-available-failure, and the reason the chosen model
// lives in the registry record rather than on the `resume` action: a switched
// session that silently reverts on the two relaunch doors that run unwatched.
//
// The arrangement makes the answer unambiguous. The switch is confirmed — the
// server has stored it — but no further turn is run, so the resident is *still
// reporting* `claude-opus-5` when it is stopped. The only way `claude-haiku-5`
// can appear afterwards is a fresh harness process launched with `--model
// haiku`, which is the argv the control plane builds from the record it kept.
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
      // The harness's sentence is a model bubble, drawn from markdown: its
      // backticks are a code span on screen, not characters.
      () => phone.screen().includes('Set model to Haiku 5 for this session only'), 20000);

    // The server's own answer, read from the registry rather than inferred
    // from the screen: waiting on this is what makes the stop below happen
    // after the choice was stored rather than racing it.
    await until('the server records the chosen model',
      () => registryRecord(stack, modelId)?.harness_model === 'haiku', 30000);
    // Deliberately not waited on: no turn is run here, so the resident is
    // still reporting the model it started on.
    expect(eyebrow(phone)).toContain('claude-opus-5');

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop',
      () => phone.$('[data-stop-result="stopped"]'), 30000);
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'), 15000);
    phone.tap('[data-pick-up]');
    await phone.until('the session is a live chat again',
      () => phone.$('[data-session][data-mode="running"]') && phone.$('[data-stop]'), 30000);

    // A brand-new harness process, whose very first `init` states the model it
    // was launched with. Nothing else in this story ever put `haiku` in front
    // of a harness.
    await phone.until('the relaunched resident came back on the chosen model',
      () => eyebrow(phone).includes('claude-haiku-5'), 30000);
    expect(eyebrow(phone), 'the relaunch reverted to the harness default')
      .not.toContain('claude-opus-5');
  });
}, 120000);

/* ---------------------------------------------------------------------------
 * The control plane's two refusals
 * ------------------------------------------------------------------------- */

// A model the resident never offered. Refused before it reaches a harness, in
// the ack the phone is waiting on rather than as a record naming no nonce —
// which would leave the sheet waiting for an answer that never comes.
runIf('a model this session does not offer is refused, in the server\'s own words', async () => {
  await story('model-refused-not-offered', async (stack) => {
    const modelId = await stack.startResident('gamma');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);
    await settleTurn(phone, modelId, 'good morning');

    // A list *was* reported, so the refusal below is provably the "not on the
    // list" one and not the other.
    await phone.until('the session has reported what it offers',
      () => eyebrow(phone).includes('claude-opus-5'), 20000);
    await openModelSheet(phone, modelId);
    expect(offeredModels(phone)).toContain('sonnet');
    expect(offeredModels(phone), 'the sheet offered a model the resident never did')
      .not.toContain('gpt-5-fake');
    phone.tap('[data-model-sheet-no]');
    await phone.until('the sheet closes', () => phone.$('[data-model-sheet-wrap]') === null, 5000);

    // No control on this screen can compose this frame, which is the design
    // working. It is sent over this device's own session because the ack is
    // correlated by a nonce this device minted — an ack for somebody else's
    // switch is not this phone's to render.
    phone.asThisDevice((conn) => conn.sendSetHarnessModel(modelId, 'gpt-5-fake'));

    await openModelSheet(phone, modelId);
    await phone.until('the server refuses the switch',
      () => phone.$('[data-model-result="refused"]'), 30000);
    expect(phone.$('[data-model-status]')?.getAttribute('data-model-status')).toBe('acknowledged');
    // The server's own sentence, printed rather than recomposed: it is the
    // half that knows *which* refusal this is.
    expect(phone.screen()).toContain('That model is not one this session offers.');
    expect(phone.screen(), 'the other refusal\'s sentence was shown for this condition')
      .not.toContain('has not said which models it offers');
    // A refusal moved nothing, so there is no arrow: it is not "stored,
    // applies next turn", and drawing it as one would say the model is about
    // to change when it is not.
    expect(pendingArrow(phone)).toBeNull();
    expect(eyebrow(phone)).toContain('claude-opus-5');
  });
}, 90000);

// The other refusal, and the one with an answer: a resident that has not said
// what it offers. Reached the way it actually happens — an app-server that
// does not know `model/list` at all, which is what one older than this feature
// is — rather than by emptying a list this side.
runIf('a session that named no models offers none, and every switch is refused with the sentence that has an answer', async () => {
  process.env.FAKE_CODEX_MODEL_LIST = 'none';
  try {
    await story('model-refused-no-list', async (stack) => {
      const phone = new Phone(stack);
      await phone.open();
      const modelId = await launchCodex(phone, 'codex-nolist');

      // It knows what it is running — the `thread/start` reply names that —
      // and still offers nothing, which are two different facts and the reason
      // the sheet has two states rather than one.
      await phone.until('the session names the model it is running',
        () => eyebrow(phone).includes('gpt-5-fake'), 20000);
      await openModelSheet(phone, modelId);
      expect(phone.$('[data-model-now]')?.getAttribute('data-model-now')).toBe('gpt-5-fake');
      expect(offeredModels(phone), 'a session that reported no list still offered rows').toHaveLength(0);
      // The way out is still there — a modal with no dismiss is a screen the
      // operator is stuck on, and this resident has nothing else on the sheet.
      expect(phone.$('[data-model-sheet-no]')).not.toBeNull();

      // Even the model it is already running is refused, because the refusal
      // is about the absent list and not about the name.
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

/* ---------------------------------------------------------------------------
 * Codex: the list it answered, the tick, and the model on the next request
 * ------------------------------------------------------------------------- */

// The other harness, asked in a completely different way, and the one place a
// story can read the bytes the client actually sent. `codexJournal()` is the
// strongest form of "the model reached the harness process" available
// anywhere: the chosen id is on the `turn/start` request the harness was
// handed, not merely on a screen that believes it was.
//
// It also carries the positive half of the tick rule. Codex's offers are the
// ids it reports, so exactly one row is ticked — without this, the Claude
// story's "no row is ticked" would pass just as well with the tick never
// rendered at all.
runIf('a Codex session offers the models it listed, ticks the one it runs, and a switch reaches the next turn', async () => {
  await story('model-switch-codex', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await launchCodex(phone, 'codex-model');

    await phone.until('the session names the model it is running',
      () => eyebrow(phone).includes('gpt-5-fake'), 20000);

    await openModelSheet(phone, modelId);
    expect(phone.$('[data-model-now]')?.getAttribute('data-model-now')).toBe('gpt-5-fake');
    // The ids `model/list` answered, with the row it marked `hidden` left out
    // — the harness saying that row is not a choice a person makes. A display
    // name reaching this list would be refused if it came back as a choice.
    expect(offeredModels(phone)).toEqual(['gpt-5-fake', 'gpt-5-fake-mini']);
    expect(phone.screen(), 'a display name reached the operator instead of an id')
      .not.toContain('GPT-5 Fake Mini');
    // The tick, on the row whose offered string equals the reported one.
    expect(phone.all('[data-model-current]')).toHaveLength(1);
    expect(phone.$('[data-model-current]')?.getAttribute('data-harness-model')).toBe('gpt-5-fake');

    phone.tap('[data-harness-model="gpt-5-fake-mini"]');
    await phone.until('the sheet closes on the tap that picks',
      () => phone.$('[data-model-sheet-wrap]') === null, 5000);

    // Accepted at once and applied on the next fresh `turn/start` — nothing is
    // delivered mid-turn here, so the switch is a parameter of a request not
    // yet made and the arrow stands until that request is accepted.
    await phone.until('the eyebrow shows the switch is owed',
      () => pendingArrow(phone) === 'gpt-5-fake-mini', 20000);

    // The message that carries it. Resent rather than sent once: inbound
    // frames are handled by a pool of workers, so a chat can reach the shim
    // ahead of the switch this device sent first — and a turn started before
    // the choice arrived simply carries no model, leaving the choice for the
    // turn after it. That is the feature working, not a failure, so the story
    // asks again rather than asserting on the first attempt.
    const deadline = Date.now() + 25000;
    for (let n = 1; ; n += 1) {
      say(phone, `after the switch ${n}`);
      try {
        // The harness's own account of a turn it accepted under that
        // parameter — the strongest confirmation this harness offers, since
        // nothing here names a model after a switch.
        //
        // The arrow must be *gone*, not merely the new name present: while a
        // switch is owed the line reads `gpt-5-fake → gpt-5-fake-mini`, so a
        // condition that only looked for the new name would be satisfied by
        // the arrow it is waiting to see cleared. It was, the first time this
        // was written.
        await phone.until('the resident reports the model it took a turn under',
          () => pendingArrow(phone) === null && eyebrow(phone).includes('gpt-5-fake-mini'), 6000);
        break;
      } catch (e) {
        if (Date.now() > deadline) throw e;
      }
    }
    expect(eyebrow(phone), 'the arrow is still owed after the harness moved').not.toContain('→');

    // The bytes the client actually sent. A trace says what the harness said;
    // only this says what it was asked for.
    const starts = stack.codexJournal().filter((e) => e.method === 'turn/start');
    const carried = starts.map((e) => (e.params as { model?: string } | null)?.model);
    expect(carried, 'the chosen model never reached the harness on a turn')
      .toContain('gpt-5-fake-mini');
    // The turns before the tap ran without one — the switch is what put it
    // there, not something this fixture is handed on every request.
    expect(carried[0], 'a model reached the harness before anything asked for one').toBeUndefined();
  });
}, 120000);
