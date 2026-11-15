// @vitest-environment jsdom
//
// The context gauge and compaction, driven end to end.
//
// Every layer up to this one is green with the chain broken. The Rust units
// hand a hand-made `ContextUsage` straight to `Cp::note_context_usage`; the
// shim units feed a hand-made control response to a poller with no daemon
// behind it; the view units call `contextGauge`/`renderCompactSheet` with a
// hand-made `ModelRow`. None of them says whether a real shim's poll answer
// survives the adapter, folds into the registry's activity map, rides a real
// heartbeat, and lands on a `<button>` in a real session header — or whether a
// signed `compact` frame a real device sends actually reaches a real harness
// and comes back as a sentence on the sheet that asked for it. The gauge's own
// slot is `display:contents` inside a shell no story had rendered before this
// file: a control can sit there wired and inert and every unit test stays
// green, which is the exact failure this whole layer exists to catch.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
//
// ## The fixture's context and compaction traffic is opt-in per environment
// variable, and this file is the only caller
//
// `fixtures/fake-harness.sh`'s own header lays out the knobs:
// `FAKE_CLAUDE_CONTEXT_POLLS=1` makes it answer the shim's `get_context_usage`
// poll (unanswered by default, so every other story keeps seeing nothing in
// reply to a poll it never asked to see), and `FAKE_CLAUDE_COMPACT_RESULT=failed`
// swaps in the measured failure shape for a `/compact` message. Neither has a
// dedicated `StackOptions` field — `server.ts`'s `residentEnv` is `{
// ...process.env, ... }`, captured once, synchronously, near the top of
// `startStack()` — so a story opts in by setting `process.env` before calling
// `story()` and clearing it once that call has settled. That is process-wide
// state for the life of this worker, exactly as `stories.test.ts`'s own
// `NODE_TLS_REJECT_UNAUTHORIZED` comment already accepts for the same
// structural reason: vitest can share a worker across test files. The window
// here is narrower — set immediately before `story()`, cleared in the
// `finally` right after it settles — and the exposure if it were ever read by
// another file's stack in that window is small on both sides: an unsolicited
// `ContextUsage` reading is folded into an activity-map field no other
// story's assertions read and is never written into a trace, and no story
// outside this file ever sends `/compact`, so `FAKE_CLAUDE_COMPACT_RESULT`
// changes nothing for anyone else even if it were seen.
import { test, expect } from 'vitest';
import { startStack, binariesBuilt } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

// Two of the four stories below are currently red against a real stack, and
// are left that way rather than adjusted to pass: each reproduces a real
// defect in a fixture this task was told not to touch, not in the story
// itself.
//
// **A compact sent through a real resident is answered `busy` and stays that
// way.** `deliver_compact` (`crates/tunel-cp/src/bin/harness/claude.rs`)
// answers `busy` without touching the harness whenever
// `TurnState::is_running()` is true, and clears that flag only on a `result`
// record (`turn.saw`/`classify`) — matching what an early probe measured
// of the real harness: "A `result` follows every turn". `fake-harness.sh`'s
// ordinary echo path — the one every resident's own launch mandate goes
// through — never emits one; only its `/compact`-specific sequence does (grep
// the file for `"type":"result"`; it appears exactly once, inside
// `emit_compact`). So `TurnState` latches "running" at the very first message
// any resident ever receives and never clears, and every compact this
// walkthrough can send to a resident started this way is answered `busy` —
// the `compacted` and `failed` outcomes stories 2 and 3 ask for are not
// reachable through the ordinary flow at all, only through a fixture fix.
// Compounding it: the `busy` answer itself is queued (`Sink::outbound`) and is
// only drained the next time the harness's stdout loop advances, which on an
// otherwise-idle session may be never — reproduced by sending a signed
// `compact` to a freshly launched resident and receiving nothing at all until
// an unrelated chat was sent afterward, at which point the *already-sent*
// `busy` answer arrived bundled with that chat's own echo.
//
// The Rust-side fixture (`crates/tunel-cp/tests/fixtures/fake-claude.sh`) has
// the identical gap in its ordinary echo path — its own `while read -t 2`
// loop only reaches its trailing `result` line once the read times out and
// the whole process is on its way out, which is what let a first look at it
// read as "ends every message with a `result`". A throwaway Rust
// reproduction (a real `tunel-resident`, this fixture, a compact sent right
// after launch) showed exactly that shape: heartbeats only, until the
// fixture's 2-second silence timeout finally produced the one delayed
// `result`, at which point the queued `busy` answer arrived — the same
// symptom as `fake-harness.sh`, just resolved by this fixture giving up and
// exiting rather than by anything emitting a `result` per turn. So this is
// not `fake-harness.sh` alone: neither fixture emits a `result` after an
// ordinary echoed message the way the real harness does, and a `/compact`
// against a genuinely idle, still-running resident cannot reach `compacted`
// or `failed` in either. Appended to `crates/tunel-cp/tests/daemon.rs` and
// reverted before this file was committed, so nothing durable cites it; this
// comment is the record. Not fixed here: this task owns walkthrough stories
// only, and a story that needs a fixture change is the valuable finding, not
// something to quietly work around.
//
// (A first pass here also suspected a context-reading defect, from the same
// Rust-side reproduction never showing a `context_pct`. That was this
// fixture's 2-second exit racing the poll, not a real fault — and separately,
// while this file was being written, `fake-harness.sh`'s own pattern for
// recognising the poll turned out to have a real bug of exactly this kind,
// fixed elsewhere: it matched the poll as an ordered glob requiring `"type"`
// before `"subtype"`, but the shim's JSON serializes its keys alphabetically
// and the ordered match never fired. Story 1 below is what confirmed the fix
// — it passes reliably against the real `fake-harness.sh` this walkthrough
// uses.)

/** Opens a session from the list, the way a thumb does, and waits for the
 *  composer — the same small ritual every story below needs before it can
 *  reach the gauge, which lives only in a session's own header. */
async function openSession(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 10000);
  phone.openResident(modelId);
  await phone.until('the session screen is open', () => phone.$('[data-chat]'));
}

/* ---------------------------------------------------------------------------
 * The gauge reads a real reading.
 * ------------------------------------------------------------------------- */

// The one story that proves the whole chain: shim -> adapter -> registry fold
// -> activity map -> row -> view. Every one of those seams has a unit test
// that is green with the others deleted; nothing before this file asked
// whether a real poll answer survives all of them at once.
//
// The assertion is the drawn *value*, not the element's presence — a gauge
// showing a dash also satisfies "the gauge exists", and a story that stopped
// there would pass on exactly the failure this exists to catch.
runIf('a session reports its context and the gauge shows the number it reported', async () => {
  process.env.FAKE_CLAUDE_CONTEXT_POLLS = '1';
  process.env.FAKE_CLAUDE_CONTEXT_PCT = '62';
  process.env.FAKE_CLAUDE_CONTEXT_USED = '124000';
  process.env.FAKE_CLAUDE_CONTEXT_WINDOW = '200000';
  process.env.FAKE_CLAUDE_CONTEXT_THRESHOLD = '194000';
  try {
    await story('context-gauge', async (stack) => {
      const modelId = await stack.startResident('alpha');
      const phone = new Phone(stack);
      await phone.open();
      await openSession(phone, modelId);

      // The shim polls after `init` and after every `result`; the first
      // answer arrives without any chat at all, and the next heartbeat
      // (200ms on this stack) folds it into the activity map the header reads.
      await phone.until(
        'the gauge shows the percentage the fake harness reported',
        () => phone.$(`[data-context-gauge="${modelId}"]`)?.getAttribute('data-context-pct') === '62',
        15000,
      );
      const gauge = phone.$(`[data-context-gauge="${modelId}"]`)!;
      expect(gauge.getAttribute('data-context-pct')).toBe('62');
      // The numeral itself, not only the attribute a test could fake by hand.
      expect(gauge.textContent).toContain('62');
      // And not the "nothing to report" branch, which draws its own attribute
      // and a dash rather than a figure.
      expect(gauge.getAttribute('data-context-unknown')).toBeNull();
      expect(gauge.getAttribute('aria-label')).toContain('62%');
    });
  } finally {
    delete process.env.FAKE_CLAUDE_CONTEXT_POLLS;
    delete process.env.FAKE_CLAUDE_CONTEXT_PCT;
    delete process.env.FAKE_CLAUDE_CONTEXT_USED;
    delete process.env.FAKE_CLAUDE_CONTEXT_WINDOW;
    delete process.env.FAKE_CLAUDE_CONTEXT_THRESHOLD;
  }
}, 60000);

/* ---------------------------------------------------------------------------
 * The sheet, and a compaction that succeeds.
 * ------------------------------------------------------------------------- */

// The tap the whole feature exists for. No context reading is arranged here —
// the gauge is tappable whether it shows a number or a dash (the button's
// click listener is unconditional), and this story is about what tapping
// Compact does, not about what the ring looks like first.
runIf('tapping the gauge opens the sheet, and Compact reaches the harness and comes back acknowledged', async () => {
  await story('compact-success', async (stack) => {
    const modelId = await stack.startResident('beta');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);

    expect(phone.$('[data-compact-sheet]')).toBeNull();
    phone.tap(`[data-context-gauge="${modelId}"]`);
    await phone.until('the sheet opens', () => phone.$(`[data-compact-sheet="${modelId}"]`), 5000);

    phone.tap('[data-compact-yes]');
    // Signed, sent as `compact`, admitted by `tunneld`, carried to `tunel-cp`,
    // handed to the shim as `CpToShim::Compact`, written to the fake harness's
    // stdin as a `/compact` message, and answered with the measured success
    // sequence — this is the one round trip through every one of those hops.
    await phone.until(
      'the server acknowledges the compaction',
      () => phone.$('[data-compact-result="compacted"]'),
      20000,
    );
    expect(phone.$('[data-compact-status]')?.getAttribute('data-compact-status')).toBe('acknowledged');
    expect(phone.screen()).toContain('Compacted. The conversation continues from a summary.');
    // The sheet stays open on the outcome rather than being dismissed out from
    // under the operator the instant an answer lands — closing is still their
    // own "Not now" or backdrop tap.
    expect(phone.$(`[data-compact-sheet="${modelId}"]`)).not.toBeNull();
  });
}, 60000);

/* ---------------------------------------------------------------------------
 * A compaction the harness refuses.
 * ------------------------------------------------------------------------- */

// The harness's own words, not a word this app substituted. `compact-sheet.ts`
// has a generic fallback ("Compacting failed, and the server did not say
// why.") for the case with no detail; a story that only checked *some*
// sentence appeared would pass with the real one silently swapped for that
// fallback.
runIf('a compaction the harness refuses shows the harness\'s own sentence', async () => {
  process.env.FAKE_CLAUDE_COMPACT_RESULT = 'failed';
  try {
    await story('compact-refused', async (stack) => {
      const modelId = await stack.startResident('gamma');
      const phone = new Phone(stack);
      await phone.open();
      await openSession(phone, modelId);

      phone.tap(`[data-context-gauge="${modelId}"]`);
      await phone.until('the sheet opens', () => phone.$(`[data-compact-sheet="${modelId}"]`), 5000);
      phone.tap('[data-compact-yes]');

      await phone.until(
        'the server reports the compaction failed',
        () => phone.$('[data-compact-result="failed"]'),
        20000,
      );
      // The measured sentence (`fake-harness.sh`'s own default
      // `FAKE_CLAUDE_COMPACT_ERROR`), carried whole from the harness's stdout
      // through the shim, the daemon and the wire to this screen.
      expect(phone.screen()).toContain('Not enough messages to compact.');
      expect(phone.screen()).not.toContain('Compacting failed, and the server did not say why.');
    });
  } finally {
    delete process.env.FAKE_CLAUDE_COMPACT_RESULT;
  }
}, 60000);

/* ---------------------------------------------------------------------------
 * A session that has never reported.
 * ------------------------------------------------------------------------- */

// The other dash state, and the sentence that goes with it. `noNumberReason`
// draws two different explanations for two different facts, and this is the
// one a session started before this feature existed actually produces: it has
// spoken — a real chat, answered — and simply never reported a context
// reading, because nothing here sets `FAKE_CLAUDE_CONTEXT_POLLS`.
runIf('a session that has reported nothing draws a dash, and the sheet gives the stale-shim explanation', async () => {
  await story('context-unreported', async (stack) => {
    const modelId = await stack.startResident('delta');
    const phone = new Phone(stack);
    await phone.open();
    await openSession(phone, modelId);

    await phone.untilTakesMessages(modelId);
    // A real exchange, so the dash below is provably the answer of a session
    // that has spoken and not reported — not one the activity map has simply
    // not caught up with yet.
    phone.typeInto('[data-chat]', 'are you there');
    phone.slide('[data-send]');
    await phone.until('the resident answers', () => phone.screen().includes('echo: are you there'), 15000);

    const gauge = phone.$(`[data-context-gauge="${modelId}"]`)!;
    expect(gauge.getAttribute('data-context-pct')).toBe('none');
    expect(gauge.getAttribute('data-context-unknown')).toBe('not-reported');
    expect(gauge.textContent).toContain('–');

    phone.tap(`[data-context-gauge="${modelId}"]`);
    await phone.until('the sheet opens', () => phone.$(`[data-compact-sheet="${modelId}"]`), 5000);
    expect(phone.$('[data-context-unknown-why]')?.getAttribute('data-context-unknown-why')).toBe('not-reported');
    expect(phone.screen()).toContain('Unknown. Restart the session to see it.');
  });
}, 60000);
