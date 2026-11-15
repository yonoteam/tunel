import type { ErrorsState, Transition } from './types.js';

export const initialErrors: ErrorsState = { frameError: false };

/** Installed apps may have no accessible console, so a frame failure also
 *  sets visible state; the `report-error` effect is what still gets the
 *  message to developer tools, performed from `app.ts` rather than logged
 *  here. */
export function raise(_s: ErrorsState, message: string): Transition<ErrorsState> {
  return { state: { frameError: true }, effects: [{ kind: 'report-error', message }] };
}

export function clear(_s: ErrorsState): Transition<ErrorsState> {
  return { state: { frameError: false }, effects: [] };
}
