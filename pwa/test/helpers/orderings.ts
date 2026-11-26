// Enumerate event orderings without randomness so a failing sequence can be
// identified and reproduced independently.
import { apply, type AppEvent } from '../../src/model/app-model.js';
import type { AppState, Effect } from '../../src/model/types.js';

/** Every sequence of `length` distinct items drawn from `items`, in every order. */
export function orderings<T>(items: readonly T[], length: number): T[][] {
  if (length === 0) return [[]];
  const out: T[][] = [];
  items.forEach((item, index) => {
    const rest = [...items.slice(0, index), ...items.slice(index + 1)];
    for (const tail of orderings(rest, length - 1)) out.push([item, ...tail]);
  });
  return out;
}

/** Effects are passed to `check` without execution. No response events are
 *  generated from them. */
export function foldChecked(
  start: AppState,
  events: readonly AppEvent[],
  check: (before: AppState, event: AppEvent, after: AppState, effects: readonly Effect[], step: number) => void,
): AppState {
  let state = start;
  events.forEach((event, step) => {
    const next = apply(state, event);
    check(state, event, next.state, next.effects, step);
    state = next.state;
  });
  return state;
}
