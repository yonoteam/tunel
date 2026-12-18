import type { ConnEvent } from '../connection/conn.js';
import type { ResumeStatus } from '../views/types.js';
import type { LifecycleState, Transition } from './types.js';

export const initialLifecycle: LifecycleState = {
  stops: new Map(),
  resumes: new Map(),
  compacts: new Map(),
  harnessModelSwitches: new Map(),
  nativeCancellations: new Map(),
  pendingLaunchNonce: null,
  pendingLaunchName: null,
};

/** The transition matches cancellation to the activity row’s current generation.
 * Trusting the event alone could apply a delayed acknowledgement to
 * the next activation. */
export function nativeCancellationEvent(
  s: LifecycleState,
  e: Extract<ConnEvent, { kind: 'native-cancel' }>,
  currentGeneration: number | undefined,
): LifecycleState {
  if (currentGeneration === undefined || currentGeneration !== e.nativeGeneration) return s;
  const nativeCancellations = new Map(s.nativeCancellations);
  nativeCancellations.set(e.modelId, {
    state: e.state,
    nativeGeneration: e.nativeGeneration,
    nonce: e.nonce,
    ...(e.result !== undefined ? { result: e.result } : {}),
  });
  return { ...s, nativeCancellations };
}

/** Each lifecycle map stores one request per resident. A `pending` or
 * `not-sent` event replaces its entry: a request that never left the phone
 * is the newest word. Reject answers and timeouts only if a different
 * nonce is stored, preventing late outcomes from overwriting newer requests.
 *
 * Accept an answer with no stored entry: stop and resume clear each other’s
 * entries, but their eventual answers still apply. Dropping `resumed` after
 * a stop cleared its entry could leave "Stopped." on a running session. */
function ownsEntry(e: { state: string; nonce: string }, stored: { nonce?: string } | undefined): boolean {
  return e.state === 'pending' || e.state === 'not-sent' || stored?.nonce === undefined || stored.nonce === e.nonce;
}

/** The transition keeps one compaction outcome per resident because the sheet can
 * show only one request. Stop and resume do not clear it: compaction
 * changes context without establishing whether the resident is running. */
export function compactEvent(
  s: LifecycleState,
  e: Extract<ConnEvent, { kind: 'compact' }>,
): LifecycleState {
  if (!ownsEntry(e, s.compacts.get(e.modelId))) return s;
  const compacts = new Map(s.compacts);
  compacts.set(e.modelId, {
    state: e.state,
    nonce: e.nonce,
    ...(e.result !== undefined ? { result: e.result } : {}),
    ...(e.detail !== undefined ? { detail: e.detail } : {}),
  });
  return { ...s, compacts };
}

/** The transition keeps one model-switch entry per resident. A second tap supersedes
 * the first for the single banner and sheet. Capture `reported` only on
 * `pending` and preserve it through acknowledgement so the arrow clears
 * when the reported model changes from the send-time value, rather than
 * when an alias equals a reported id. Rereading at acknowledgement could
 * capture the already-changed model and keep the arrow pending.
 *
 * Stop and resume do not invalidate a switch outcome. The server persists
 * and reapplies model choice on relaunch because stopping loses the
 * harness’s in-memory selection. */
export function harnessModelEvent(
  s: LifecycleState,
  e: Extract<ConnEvent, { kind: 'harness-model' }>,
  reported: string | undefined,
): LifecycleState {
  const previous = s.harnessModelSwitches.get(e.modelId);
  if (!ownsEntry(e, previous)) return s;
  // Capture on each new `pending` event. Preserve that request’s
  // baseline through later events without reusing a previous tap’s baseline.
  const wasReported = e.state === 'pending' ? reported : previous?.wasReported;
  const switches = new Map(s.harnessModelSwitches);
  switches.set(e.modelId, {
    state: e.state,
    nonce: e.nonce,
    asked: e.harnessModel,
    ...(wasReported !== undefined ? { wasReported } : {}),
    ...(e.result !== undefined ? { result: e.result } : {}),
    ...(e.detail !== undefined ? { detail: e.detail } : {}),
  });
  return { ...s, harnessModelSwitches: switches };
}

/** The stop transition clears the resident’s resume result when a stop event applies.
 * Otherwise a stale "Resumed" notice could contradict the new stop feedback.
 * Keep feedback across Back and session changes so failed pick-up reasons
 * remain available on return. Navigation alone does not invalidate them. */
export function stopEvent(s: LifecycleState, e: Extract<ConnEvent, { kind: 'stop' }>): LifecycleState {
  if (!ownsEntry(e, s.stops.get(e.modelId))) return s;
  const stops = new Map(s.stops);
  stops.set(e.modelId, { state: e.state, mode: e.mode, result: e.result, nonce: e.nonce });
  const resumes = new Map(s.resumes);
  resumes.delete(e.modelId);
  return { ...s, stops, resumes };
}

/** Remove the stop line carrying this nonce, whichever id it is stored under:
 * a native child's line is stored under its owner. A newer stop has another
 * nonce, so an older timer never removes it. */
export function expireStop(s: LifecycleState, nonce: string): LifecycleState {
  const stops = new Map(s.stops);
  for (const [id, stop] of s.stops) if (stop.nonce === nonce) stops.delete(id);
  return stops.size === s.stops.size ? s : { ...s, stops };
}

/** The resume transition clears the stop result only on `resumed`. A pending or failed
 * resume has not invalidated it. Retaining "Stopped." after a successful
 * resume would falsely report a running session as stopped. */
export function resumeEvent(s: LifecycleState, e: Extract<ConnEvent, { kind: 'resume' }>): LifecycleState {
  if (!ownsEntry(e, s.resumes.get(e.modelId))) return s;
  const resumes = new Map(s.resumes);
  resumes.set(e.modelId, { state: e.state, result: e.result, nonce: e.nonce });
  if (e.result !== 'resumed') return { ...s, resumes };
  const stops = new Map(s.stops);
  stops.delete(e.modelId);
  return { ...s, stops, resumes };
}

/** Retire successful resume feedback only on a subsequent valid
 * activity snapshot. A map can report running before the independent
 * acknowledgement arrives, so current row state cannot retire a receipt
 * that has not been applied. Render the acknowledgement on its own event
 * and retire it on the next snapshot. Invalid maps, pending requests
 * and refusals preserve feedback. */
export function retireSuccessfulResumes(s: LifecycleState): LifecycleState {
  let resumes: Map<string, ResumeStatus> | undefined;
  for (const [modelId, status] of s.resumes) {
    if (status.state !== 'acknowledged' || status.result !== 'resumed') continue;
    resumes ??= new Map(s.resumes);
    resumes.delete(modelId);
  }
  return resumes ? { ...s, resumes } : s;
}

/** The connection synchronously emits stop progress and later
 * completion through `stopEvent`. Request the effect without changing
 * state here. */
export function requestStop(s: LifecycleState, modelId: string): Transition<LifecycleState> {
  return { state: s, effects: [{ kind: 'send-stop', modelId }] };
}

/** The connection synchronously emits resume progress and later
 * completion through `resumeEvent`, as in `requestStop`. */
export function requestResume(s: LifecycleState, modelId: string, prompt?: string): Transition<LifecycleState> {
  return { state: s, effects: [{ kind: 'send-resume', modelId, prompt }] };
}

/** Own only the launch nonce and typed or predicted name here.
 * The router’s `applyLaunch` composes activity, navigation and trace
 * changes for launch outcomes. */
export function launchRequested(s: LifecycleState, nonce: string, name: string | null): LifecycleState {
  return { ...s, pendingLaunchNonce: nonce, pendingLaunchName: name };
}

/** The caller decides when a launch
 * has settled through `LaunchAction.terminal`. */
export function launchSettled(s: LifecycleState): LifecycleState {
  return { ...s, pendingLaunchNonce: null, pendingLaunchName: null };
}
