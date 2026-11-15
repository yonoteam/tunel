/**
 * Which model a resident is running, and whether a switch is still owed.
 *
 * Two rules live here because both have been got wrong in the design review
 * before they were ever written, and both are read from more than one place —
 * the banner's title, the eyebrow's arrow, and the composition point that
 * records what was on screen at the moment of a tap.
 */
import type { HarnessModelSwitch } from './types.js';
import type { ModelRow } from '../views/types.js';

/** The one source for what a resident reported it is running.
 *
 *  The row first, and the trace capture only as a fallback. They are not two
 *  equal answers: the row's value travels shim → daemon slot → the next map
 *  publish, while a Claude `init` record reaches `noteHarnessModel` as the
 *  frame passes, so the two have different latencies and can disagree with
 *  both present. Reading the title from one and the arrow from the other puts
 *  an arrow-cleared-but-old-model frame on the operator's screen.
 *
 *  The fallback exists for exactly one case — a resident whose shim predates
 *  the field, which is precisely what an absent row value looks like — and
 *  for the other harness it is no answer at all, since only Claude states its
 *  model in a record this app reads. */
export function reportedHarnessModel(
  row: ModelRow | undefined,
  captured: ReadonlyMap<string, string>,
  modelId: string,
): string | undefined {
  return row?.harness_model ?? captured.get(modelId);
}

/** The model a pending switch is waiting for, or `null` when nothing is owed.
 *
 *  **Change detection, never equality.** The string that was asked for is an
 *  alias on one harness (`sonnet`) while the string that comes back is a full
 *  id (`claude-sonnet-5`), so `reported === asked` never becomes true there and
 *  an arrow written that way would sit on screen until the session was closed.
 *  What is compared instead is the reported value against the one captured at
 *  the moment of the tap: the harness naming *anything else* is the harness
 *  having moved.
 *
 *  Absent on both sides counts as unchanged, which is the honest reading: a
 *  resident that reported nothing before the tap and reports nothing now has
 *  said nothing either way, and the arrow is what says a switch is outstanding.
 *
 *  Only a switch the server has taken is drawn — `pending`, or an
 *  `accepted` — because the other outcomes are facts about a switch that is no
 *  longer coming: a refusal moved nothing, `busy` attempted nothing, and a
 *  silence has an answer of its own that the sheet gives in words. Those are
 *  different facts from "stored, applies next turn", and drawing them with the
 *  same arrow would say the model is about to change when it is not. */
export function pendingHarnessModel(
  sw: HarnessModelSwitch | undefined,
  reported: string | undefined,
): string | null {
  if (!sw) return null;
  const taken = sw.state === 'pending' || (sw.state === 'acknowledged' && sw.result === 'accepted');
  if (!taken) return null;
  if (reported !== sw.wasReported) return null;
  return sw.asked;
}
