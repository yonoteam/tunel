// `story()` and the teardown net every walkthrough stories file shares.
//
// A plain module rather than a test file on purpose: importing from a test
// file loads it and runs its stories a second time. Importing `story` from here
// also registers the `afterEach` below on the importing file — vitest isolates
// each test file's module graph, so this module is evaluated once per file,
// during that file's collection, which is when a top-level hook attaches to it.
import { afterEach } from 'vitest';
import { startStack, type Stack, type StackOptions } from './server.js';
import { openPhones } from './phone.js';

/** Disposes and forgets every phone still registered — closing its `Conn`, and
 *  the socket that goes with it, before the stack it was dialling disappears
 *  out from under it. */
function disposeOpenPhones(): void {
  while (openPhones.length) openPhones.pop()!.dispose();
}

/** The stack the running story booted, if it is still up.
 *
 *  A `finally` is not enough on its own. When a test exceeds its timeout vitest
 *  rejects the test's promise and moves on, but the story's own async function
 *  is still parked on whatever it was awaiting — so the `finally` never runs
 *  and the stack, residents included, outlives the run. Four of them were left
 *  running for four and a half hours exactly this way. `afterEach` fires on a
 *  timed-out test too, which is the point of it being here. */
let live: Stack | null = null;

afterEach(() => {
  disposeOpenPhones();
  live?.stop();
  live = null;
});

/** Boots a stack, runs the story against it, and takes the stack down however
 *  the story ends — a resident left running belongs to nobody once the test
 *  process is gone. */
export async function story(
  name: string,
  f: (stack: Stack) => Promise<void>,
  options: StackOptions = {},
): Promise<void> {
  const stack = await startStack(name, options);
  live = stack;
  try {
    await f(stack);
  } finally {
    disposeOpenPhones();
    live = null;
    stack.stop();
  }
}
