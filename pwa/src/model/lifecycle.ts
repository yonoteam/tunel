import type { ConnEvent } from '../conn.js';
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

/** Applies a native cancellation event only while its activation is current.
 *  The activity row is the authority for the generation; trusting the event
 *  alone would let a delayed ack overwrite the next activation's state. */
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

/** Whether an event may change the entry a lifecycle map holds for its model.
 *
 *  Each of these maps keeps one entry per model, so two asks for one model can
 *  be out at once (a second tap, or a second device) while only the newer one
 *  is recorded. A `pending` event is a new ask and always takes the entry. Any
 *  other event is an answer or a timeout, and is refused only when the entry
 *  holds a different ask: otherwise an earlier ask's late answer would
 *  overwrite the newer ask's state, and the screen would report an outcome for
 *  a request that is not the one still waiting.
 *
 *  An answer that finds no entry still applies. A stop and a resume clear each
 *  other's entries, so with both out at once the one cleared first finds
 *  nothing when its answer lands, and that answer is still the latest word on
 *  the model: a `resumed` dropped there would leave "Stopped." on a session
 *  that is running again. */
function ownsEntry(e: { state: string; nonce: string }, stored: { nonce?: string } | undefined): boolean {
  return e.state === 'pending' || stored?.nonce === undefined || stored.nonce === e.nonce;
}

/** What a `compact` event does to this device's per-model bookkeeping.
 *
 *  One entry per model and not per nonce: only one compact can be in flight
 *  for a session at a time — the sheet is the only way to ask for one and it
 *  shows the outcome of the ask it made — so a second entry would be a second
 *  answer for a screen that can only show one.
 *
 *  Deliberately *not* cleared by a stop or a resume, unlike the way those two
 *  clear each other. A compaction changes what the model remembers and says
 *  nothing about whether the session is running, so neither transition makes
 *  its outcome untrue. */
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

/** What a `harness-model` event does to this device's per-model bookkeeping.
 *
 *  One entry per model, on `compactEvent`'s footing: the sheet is the only way
 *  to ask for a switch and there is one banner to show its outcome, so a second
 *  entry would be a second answer for a screen that can only draw one. A second
 *  tap therefore supersedes the first, which is also what the operator means by
 *  it.
 *
 *  `reported` is what the resident was last known to be running, and it is
 *  **only** recorded on the `pending` event — the moment of the tap. That is
 *  the whole mechanism behind the arrow: it clears when the reported string
 *  differs from the one captured here, never when it equals the string that was
 *  asked for. The acknowledgement that follows carries the captured value
 *  forward rather than re-reading it, because by then the harness may already
 *  have moved and re-reading would clear the arrow on the ack instead of on the
 *  change.
 *
 *  Deliberately not cleared by a stop or a resume, for `compactEvent`'s reason:
 *  neither makes the outcome of a switch untrue. What a stop *does* do is lose
 *  the model on the harness's side, which is why the server stores the choice
 *  and re-applies it on relaunch — nothing this side can do about it belongs
 *  here. */
export function harnessModelEvent(
  s: LifecycleState,
  e: Extract<ConnEvent, { kind: 'harness-model' }>,
  reported: string | undefined,
): LifecycleState {
  const previous = s.harnessModelSwitches.get(e.modelId);
  if (!ownsEntry(e, previous)) return s;
  // The value captured at the tap, carried across every later event for this
  // model. `previous` is only trusted while it belongs to the same ask — a
  // second tap is a fresh capture, which is what `pending` means here.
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

/** What a `stop` event does to this device's per-model bookkeeping: records
 *  the outcome, and clears any earlier resume result held for the same
 *  model. A stop supersedes it — once a model is stopped again, whatever the
 *  last Pick up said was true of the *previous* cycle, and left in place it
 *  would render next to the fresh stop banner as a second one contradicting
 *  it ("Stopped" beside a stale "Resumed"). Deliberately not cleared on
 *  `onBack` or by opening a different model: returning to a stopped session
 *  and still being told why the last Pick up failed is useful, and a stop is
 *  the one transition that actually invalidates a resume result — the model
 *  it described is not in that state any more. */
export function stopEvent(s: LifecycleState, e: Extract<ConnEvent, { kind: 'stop' }>): LifecycleState {
  if (!ownsEntry(e, s.stops.get(e.modelId))) return s;
  const stops = new Map(s.stops);
  stops.set(e.modelId, { state: e.state, mode: e.mode, result: e.result, nonce: e.nonce });
  const resumes = new Map(s.resumes);
  resumes.delete(e.modelId);
  return { ...s, stops, resumes };
}

/** The symmetric half of `stopEvent`: a successful resume supersedes
 *  whatever the last stop said, the same way a fresh stop supersedes the
 *  last resume. Without this, a model stopped and then picked up routes to
 *  the live detail view still carrying the previous cycle's stop outcome —
 *  the stop banner's "Stopped." rendered on a session that is, by the
 *  same event, now running. That sentence is the
 *  kill switch's most load-bearing claim; showing it on a live session
 *  reads as a lie about the model's actual state.
 *
 *  Only a *successful* resume clears it — `result === 'resumed'` — not a
 *  pending or failed one: a resume still in flight, or one that was
 *  refused, has not changed what the last stop said, so the stop banner
 *  (if the row is still shown stopped) is still true and must stay. */
export function resumeEvent(s: LifecycleState, e: Extract<ConnEvent, { kind: 'resume' }>): LifecycleState {
  if (!ownsEntry(e, s.resumes.get(e.modelId))) return s;
  const resumes = new Map(s.resumes);
  resumes.set(e.modelId, { state: e.state, result: e.result, nonce: e.nonce });
  if (e.result !== 'resumed') return { ...s, resumes };
  const stops = new Map(s.stops);
  stops.delete(e.modelId);
  return { ...s, stops, resumes };
}

/** Retires only a successful resume answer, and only when the composition
 *  point applies a later valid activity snapshot. The ack and the activity
 *  map are independent publications: a map can say running before the ack
 *  reaches this device, so the row's current state cannot explain an answer
 *  that has not arrived yet. Applying this after a validated models frame
 *  gives the receipt a causal boundary: an ack is first rendered on its own
 *  event, and the next authoritative snapshot can retire it. Invalid maps,
 *  pending requests, and every refusal leave their status intact. */
export function retireSuccessfulResumes(s: LifecycleState): LifecycleState {
  let resumes: Map<string, ResumeStatus> | undefined;
  for (const [modelId, status] of s.resumes) {
    if (status.state !== 'acknowledged' || status.result !== 'resumed') continue;
    resumes ??= new Map(s.resumes);
    resumes.delete(modelId);
  }
  return resumes ? { ...s, resumes } : s;
}

/** Starts a stop. Progress and completion arrive back through `stopEvent`,
 *  via the `stop` `ConnEvent` `conn.sendStop` emits synchronously — so this
 *  asks for the effect and leaves the state itself untouched. */
export function requestStop(s: LifecycleState, modelId: string): Transition<LifecycleState> {
  return { state: s, effects: [{ kind: 'send-stop', modelId }] };
}

/** Starts a resume, optionally carrying a first message. Symmetric with
 *  `requestStop`: progress and completion arrive back through `resumeEvent`,
 *  via the `resume` `ConnEvent` `conn.sendResume` emits synchronously. */
export function requestResume(s: LifecycleState, modelId: string, prompt?: string): Transition<LifecycleState> {
  return { state: s, effects: [{ kind: 'send-resume', modelId, prompt }] };
}

/** Records the nonce of a launch this device just asked for, and the name it
 *  goes by (`null` where none could be predicted). Only records —
 *  it does not act, so it hands back state alone rather than a `Transition`.
 *  `applyLaunch`'s fan-out across navigation/trace/activity for what the
 *  launch's own outcome means stays where it is; this owns only the nonce
 *  that decides which future `launch` event is this device's current one. */
export function launchRequested(s: LifecycleState, nonce: string, name: string | null): LifecycleState {
  return { ...s, pendingLaunchNonce: nonce, pendingLaunchName: name };
}

/** Clears the pending nonce once its launch has settled — a terminal event
 *  (an acknowledged success, a refusal, or an unacknowledged timeout). Also
 *  record-only: the caller decides *when* a launch has settled (see
 *  `LaunchAction.terminal` in `app-model.ts`), this only clears what it
 *  is told to. */
export function launchSettled(s: LifecycleState): LifecycleState {
  return { ...s, pendingLaunchNonce: null, pendingLaunchName: null };
}
