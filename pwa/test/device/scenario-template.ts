// A scratch scenario. Copy this into tmp/scratch/sim/<name>.test.ts, edit the
// body between the markers below, run it, and look at what it leaves behind
// in tmp/device/<name passed to deviceStory>/.
//
// This is deliberately the same code the gated stories use — `deviceStory`,
// `Screen`, `IPHONE`, all from pwa/test/device/screen.ts. A scenario that
// turns out to prove something worth keeping is promoted by moving its body
// into pwa/test/device/stories.test.ts and adding assertions — there is no
// rewrite, and there is exactly one way to stand a stack up.
//
// `tsx` is not installed in this project and must not be added as a
// dependency to run this file. `vitest` already has the TypeScript/ESM
// setup this needs, so the scenario runs *through* vitest rather than a
// standalone script runner:
//
//   cd pwa && npx vitest run --dir ../tmp/scratch/sim <name> --reporter=verbose
//
// Two details in that command are load-bearing, not stylistic:
//
// - It is a `test()` below, not bare top-level code. Vitest still executes
//   top-level module code on import, but a file it collects with zero
//   registered tests fails the run afterwards as "No test suite found in
//   file" — everything above that point already happened, but the run
//   reports failure anyway. Wrapping the body in `test()` is what makes a
//   scenario that behaved correctly also *report* correctly.
// - The copy's filename needs `.test.` in it. Vitest's default `include`
//   only picks up `*.test.*`/`*.spec.*` files; `--dir` changes which
//   directory is scanned, not that pattern, so `tmp/scratch/sim/alpha.ts`
//   collects nothing while `tmp/scratch/sim/alpha.test.ts` does.
// - `--reporter=verbose` is not optional either: vitest's default reporter
//   swallows a passing test's console output, and the printed hand-poke
//   command and screenshot path below are the only reason to run this.
//
//   cd pwa && SIM_HEADED=1 npx vitest run --dir ../tmp/scratch/sim <name> --reporter=verbose   # watch it happen
//
// The import below is written for *both* locations at once: this file's
// own resting place (pwa/test/device/) and the copy's
// (tmp/scratch/sim/<name>.test.ts) sit at the same depth from the repo
// root — three directories down — so the same `../../../pwa/test/device/`
// prefix resolves correctly whichever one is actually running. Nothing
// needs editing after the copy for this line alone.
//
// --- SIM_HOLD ---
//
// SIM_HOLD=1 keeps the stack up after the edited body runs, so the printed
// pairing command stays valid long enough to paste into a second terminal.
// `0` as the timeout below is not "a very long wait"; it disables vitest's
// per-test timeout entirely — confirmed against `@vitest/runner`'s
// `withTimeout`, which special-cases `timeout <= 0` to skip wrapping the
// test body at all, and confirmed by actually running a held stack past
// three minutes rather than trusting that reading. Without this, the test's
// own timeout used to fire regardless of SIM_HOLD, killing the stack out
// from under an operator who had not yet finished pasting the command.
//
// Ctrl-C in the terminal running a held scenario tears the whole stack down
// — `tunneld`, `tunel-cp`, the resident, not just the `vitest` process, and
// this holds even when a run has loaded more than one scenario into the
// same vitest worker (its default pool reuses one). None of this is code in
// *this* file: `deviceStory` (`screen.ts`) owns the Ctrl-C handler and gives
// it the same lifetime as the stack it belongs to, registering it where the
// stack starts and removing it in the same central teardown that already
// reaps the stack — on normal completion, on a thrown error, and on a
// vitest timeout alike, which is what closes it for a scenario whose edited
// body hangs. Read `live` and `deviceStory` in `screen.ts` for the full
// account and what was actually measured, not assumed, to get there — three
// rounds of a scenario editor accidentally reopening this from a different
// angle each time is exactly why it now lives in one place instead of
// being boilerplate every copy of this file has to carry and get right.
//
// `afterEach(teardownLiveDeviceStory)` below is what reaches that same
// central teardown when a vitest timeout abandons the body mid-`await`:
// `stories.test.ts` carries the identical hook for the identical reason — a
// timeout rejects the test's promise while `deviceStory`'s own
// `try`/`finally` is still parked, so that `finally` never runs on its own,
// and this hook is what still tears everything down (stack, screen, *and*
// the Ctrl-C handler) without waiting for it. A scenario copied from here
// without this hook would leak the same way the gated stories once did, until this hook
// was added to them.
import { test, afterEach } from 'vitest';
import { deviceStory, teardownLiveDeviceStory, IPHONE } from '../../../pwa/test/device/screen.js';

afterEach(async () => {
  await teardownLiveDeviceStory();
});

const holding = process.env.SIM_HOLD === '1';

test('scratch', async () => {
  await deviceStory('scratch', async (stack, screen) => {
    await stack.startResident('alpha');
    await screen.open();

    // The line to paste to take over by hand. Printed with a *fresh* token
    // because a pairing token is redeemed once — reusing the one the story
    // paired with would fail as unknown rather than enrolling.
    console.log('\n  poke it yourself:\n');
    console.log(`  npx playwright wk --device=${JSON.stringify(IPHONE)} --ignore-https-errors ${JSON.stringify(stack.pairUrl())}\n`);

    // --- edit below this line ---
    await screen.tap('alpha');
    console.log(await screen.text());
    console.log('screenshot:', await screen.shot('scratch'));
    // --- edit above this line ---

    if (holding) {
      console.log('holding the stack open; Ctrl-C to tear it down');
      await new Promise(() => {});
    }
  });
}, holding ? 0 : 120_000);
