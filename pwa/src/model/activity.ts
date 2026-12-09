import { parseActivity } from '../frame-body.js';
import type { ActivityRow, DiskWarning, Transition } from './types.js';

/** Key dismissal by launch nonce so dismissing one refusal cannot hide
 * a later attempt’s refusal. */
export interface LaunchNotice {
  readonly text: string;
  readonly key: string;
  /** The server's words behind the notice's disclosure, when its line could
   * not carry them. */
  readonly detail?: string;
}

/** The state retains launch feedback across navigation until another attempt
 * supersedes it. Do not clear the notice with each activity snapshot. */
export interface ActivityState {
  readonly models: ReadonlyArray<ActivityRow>;
  readonly warnings?: readonly DiskWarning[];
  readonly notice?: LaunchNotice;
}

export const initialActivity: ActivityState = { models: [] };

/** Validate the entire snapshot before replacing rows. On failure,
 * preserve the state and array by reference so callers detect no change
 * without a deep comparison. Return `ok` for error-flag routing and include
 * the parse reason in `report-error` so callers need not parse again. */
export function applySnapshot(s: ActivityState, body: unknown): Transition<ActivityState> & { ok: boolean } {
  const parsed = parseActivity(body);
  if (!parsed.ok) {
    return {
      state: s,
      effects: [{ kind: 'report-error', message: `the resident list could not be read: ${parsed.reason}` }],
      ok: false,
    };
  }
  return { state: { ...s, models: parsed.value.models, warnings: parsed.value.warnings ?? [] }, effects: [], ok: true };
}

export function setNotice(s: ActivityState, notice?: LaunchNotice): Transition<ActivityState> {
  return { state: { ...s, notice }, effects: [] };
}

export function clearNotice(s: ActivityState): Transition<ActivityState> {
  return { state: { ...s, notice: undefined }, effects: [] };
}
