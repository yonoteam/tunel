import { afterEach } from 'vitest';

/** Startup reads of the stored deploy key and display preferences can
 *  settle after `run()` returns. Without stopping the app, a read that
 *  settles after jsdom teardown redraws without `document`, causing an
 *  unhandled rejection even when all assertions pass.
 *
 *  Call once at file scope and pass every app returned by `run()` through
 *  the returned function so teardown stops pending redraws. */
export function stopsAppsAfterEach(): <T extends { stop(): void }>(app: T) => T {
  const open: { stop(): void }[] = [];
  afterEach(() => { for (const app of open.splice(0)) app.stop(); });
  return (app) => { open.push(app); return app; };
}
