/** Fail on missing prerequisites when `TUNEL_REQUIRE_DEVICE=1` requires device
 * coverage, as the walkthrough does. Silent skips can conceal unmeasured touch
 * targets. An unbounded `check:targets` run with no output was mistaken for an
 * unstarted gate, leaving its controls unmeasured. */
export function deviceCanRun(ready: boolean, required: boolean): boolean {
  if (!ready && required) {
    throw new Error(
      'device stories are required but their prerequisites are missing; run ' +
      '`cargo build --workspace`, `npm --prefix pwa run build`, and ' +
      '`npx playwright install webkit`',
    );
  }
  return ready;
}
