import { afterEach } from 'vitest';

/** Stops, after each test, every app the test opened with `run()`.
 *
 *  `run()` returns before two startup reads settle (the stored deploy key and
 *  the display preferences), and each redraws when it does unless the app has
 *  been stopped. An app left running can have one of them settle after its
 *  file's jsdom environment is torn down; the redraw then fails on a missing
 *  `document`, and vitest reports an unhandled rejection against the file,
 *  failing the run with every test green. Stopping the app is what makes that
 *  late read draw nothing.
 *
 *  Call once at the top level of a test file, and pass every app `run()`
 *  returns through the function it gives back. */
export function stopsAppsAfterEach(): <T extends { stop(): void }>(app: T) => T {
  const open: { stop(): void }[] = [];
  afterEach(() => { for (const app of open.splice(0)) app.stop(); });
  return (app) => { open.push(app); return app; };
}
