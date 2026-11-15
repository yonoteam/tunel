/** Whether the device stories can run, and whether a skip is allowed.
 *
 *  Mirrors the walkthrough's rule deliberately. `check:targets` once hung
 *  with no output and was read for a whole stage as "not run yet", leaving
 *  the 44px rule unmeasured across every control added in it. A gate that
 *  can quietly not run is worse than one that fails, so CI sets
 *  TUNEL_REQUIRE_DEVICE=1 and a missing prerequisite becomes an error. */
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
