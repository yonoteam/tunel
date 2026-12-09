// Enumerate event orderings without randomness so a failing sequence can be
// identified and reproduced independently.
import { expect } from 'vitest';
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

/** Fold every sequence from each start and hand `check` every step `which`
 *  selects, with `where` naming the sequence so far. The helper counts checked
 *  steps so an unmet guard cannot pass without assertions. A start given with a
 *  name is named in `where`. */
export function everyOrdering<S>(
  starts: AppState | readonly (readonly [string, AppState])[],
  sequences: readonly (readonly S[])[],
  eventOf: (step: S) => AppEvent,
  labelOf: (step: S) => string,
  which: readonly S[] | ((step: S) => boolean),
  check: (before: AppState, after: AppState, effects: readonly Effect[], where: string, event: AppEvent, step: S) => void,
): void {
  const named = Array.isArray(starts) ? starts as readonly (readonly [string, AppState])[] : null;
  let checked = 0;
  for (const [name, start] of named ?? [['', starts as AppState] as const]) {
    for (const sequence of sequences) {
      foldChecked(start, sequence.map(eventOf), (before, event, after, effects, i) => {
        const step = sequence[i]!;
        if (typeof which === 'function' ? !which(step) : !which.includes(step)) return;
        checked += 1;
        const path = `after [${sequence.slice(0, i + 1).map(labelOf).join(', ')}]`;
        check(before, after, effects, named ? `from "${name}" ${path}` : path, event, step);
      });
    }
  }
  expect(checked).toBeGreaterThan(0);
}
