// Copy this scenario to `tmp/scratch/sim/<name>.test.ts`, edit the marked body
// and inspect its output under `tmp/device/<deviceStory name>/`. It uses the
// same `deviceStory`, `Screen` and `IPHONE` helpers as the gated stories.
// Promote useful scenarios into an appropriate
// `pwa/test/device/stories-*.test.ts` file with assertions.
//
// Use Vitest’s existing TypeScript/ESM setup rather than adding `tsx`: run
// `scripts/run.sh -- bash -c 'cd pwa && npx vitest run --dir ../tmp/scratch/sim <name> --reporter=verbose'`.
// Set `SIM_HEADED=1` for a visible browser.
//
// Register a `test()` even for scratch work: Vitest executes top-level code
// but fails a file with no registered tests as “No test suite found in file”.
// Keep `.test.` or `.spec.` in the filename because `--dir` changes the scan
// directory, not the default include pattern. Keep `--reporter=verbose` so
// passing-test output includes the manual browser command and screenshot path.
//
// Both this file and its scratch copy sit three directories below the
// repository root, so the `../../../pwa/test/device/` import resolves from
// either location without editing.
//
// Set `SIM_HOLD=1` to keep the stack available for the printed pairing
// command. A zero Vitest timeout disables the per-test bound:
// `@vitest/runner`’s `withTimeout` skips wrapping when `timeout <= 0`, and a
// held stack was measured running past three minutes. A finite timeout could
// stop the stack before the operator finishes opening it.
//
// The `deviceStory` SIGINT handler in `screen.ts` stops `tunneld`, `tunel-cp`
// and residents on Ctrl-C, including with multiple scenarios in one reused
// worker. The `teardownLiveDeviceStory` function removes the SIGINT listener
// on completion, error or timeout.
//
// Keep `afterEach(teardownLiveDeviceStory)`: a Vitest timeout rejects the test
// while `deviceStory` can still be awaiting, so its `finally` alone cannot
// close the stack, browser and SIGINT listener. Without the hook those
// resources can remain after the timed-out scenario.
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

    // Generate a fresh pairing token for the manual browser command. The token
    // consumed by the story is single-use and cannot enrol another browser.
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
