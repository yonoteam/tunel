import { parseActivity } from '../frame-body.js';
import type { ActivityRow, DiskWarning, Transition } from './types.js';

/** A launch notice and the identity its dismissal is remembered by: the
 *  launch's nonce, so dismissing one refusal never hides the next. */
export interface LaunchNotice {
  readonly text: string;
  readonly key: string;
}

/** The session list and the launch notice shown above it. `notice` is launch
 *  feedback and survives navigation until a new attempt supersedes it, so it
 *  is carried on this slice rather than reset with every snapshot. */
export interface ActivityState {
  readonly models: ReadonlyArray<ActivityRow>;
  readonly warnings?: readonly DiskWarning[];
  readonly notice?: LaunchNotice;
}

export const initialActivity: ActivityState = { models: [] };

/** Validates the complete activity snapshot before replacing the session
 *  list. An invalid frame preserves the previous rows *by reference* — the
 *  same array, not a copy — so the caller can tell "nothing changed" from "it
 *  changed back to the same thing" without a deep comparison. `ok` reports
 *  which happened so the composition point can fan out to `errors.clear` or
 *  `errors.raise` without re-parsing the body itself — and since this is the
 *  one place that has already parsed the body and knows *why* it was
 *  rejected, a failure's `effects` carries the ready-made `report-error`
 *  message rather than making the composition point reconstruct it. */
export function applySnapshot(s: ActivityState, body: unknown): Transition<ActivityState> & { ok: boolean } {
  const parsed = parseActivity(body);
  if (!parsed.ok) {
    return {
      state: s,
      effects: [{ kind: 'report-error', message: `the session list could not be read: ${parsed.reason}` }],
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
