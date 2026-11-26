// Keep `story()` in a plain module: importing a test file runs its stories twice.
// Importing this helper also registers `afterEach` in each importing file. Vitest
// isolates module graphs per test file, so evaluation and hook registration happen during
// that file's collection.
import { afterEach, expect } from 'vitest';
import { startStack, type Stack, type StackOptions } from './server.js';
import { openPhones } from './phone.js';

/** Close phone connections and sockets before stopping the stack they use. */
function disposeOpenPhones(): void {
  while (openPhones.length) openPhones.pop()!.dispose();
}

/** The variable holds the stack for timeout cleanup. Vitest rejects a timed-out test's
 * promise while its async function may remain suspended, so `finally` alone cannot stop
 * that stack.
 * Four stacks and their residents were left running for four and a half hours this way.
 * The `afterEach` hook also runs after timeouts. */
let live: Stack | null = null;

afterEach(() => {
  disposeOpenPhones();
  live?.stop();
  live = null;
  expect(document.querySelectorAll('#phone').length, 'a phone root survived its story').toBe(0);
});

/** Stop residents with their stack when the story ends, preventing processes from
 * outliving the test. */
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
