import type { ErrorsState, Transition } from './types.js';

export const initialErrors: ErrorsState = { frameError: false };

/** Installed apps may lack an accessible console. Set a visible error
 * flag as well as requesting a developer-tools message. The shell in
 * `app.ts` executes `report-error` so this transition remains pure. */
export function raise(_s: ErrorsState, message: string): Transition<ErrorsState> {
  return { state: { frameError: true }, effects: [{ kind: 'report-error', message }] };
}

export function clear(_s: ErrorsState): Transition<ErrorsState> {
  return { state: { frameError: false }, effects: [] };
}
