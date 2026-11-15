import { test, expect } from 'vitest';
import {
  initialLifecycle, stopEvent, resumeEvent, compactEvent, harnessModelEvent,
  requestStop, requestResume, launchRequested, launchSettled,
} from '../../src/model/lifecycle.js';
import type { ConnEvent } from '../../src/conn.js';

function stop(nonce: string, result: string): Extract<ConnEvent, { kind: 'stop' }> {
  return { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'acknowledged', result };
}

// The connection emits `pending` the moment it sends, and an answer applies
// only to the ask its model's entry holds, so a fixture records the ask first.
function stopped(s: typeof initialLifecycle, nonce: string): typeof initialLifecycle {
  s = stopEvent(s, { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'pending' });
  return stopEvent(s, stop(nonce, 'stopped'));
}
function resumed(s: typeof initialLifecycle, nonce: string, result: string): typeof initialLifecycle {
  s = resumeEvent(s, resume(nonce, 'pending'));
  return resumeEvent(s, resume(nonce, 'acknowledged', result));
}

function resume(nonce: string, state: 'pending' | 'acknowledged' | 'unacknowledged', result?: string): Extract<ConnEvent, { kind: 'resume' }> {
  return { kind: 'resume', modelId: 'm1', nonce, state, result };
}

// The bug a stale resume banner reproduced: a model stopped, picked up
// successfully, then stopped again in a later, unrelated cycle. Without this,
// `resumes` still held the earlier "Resumed" outcome and the stopped view
// rendered it beside the fresh "Stopped" banner — two contradicting claims
// about the same model at once.
test('a stop clears any earlier resume outcome recorded for the same model', () => {
  // What `resumes` holds after an earlier, successful Pick up.
  let s = resumed(initialLifecycle, 'n1', 'resumed');

  s = stopped(s, 'n2');

  // The nonce rides along: it is which stop a dismissed banner belongs to.
  expect(s.stops.get('m1')).toEqual({ state: 'acknowledged', mode: 'stop', result: 'stopped', nonce: 'n2' });
  expect(s.resumes.has('m1')).toBe(false);
});

// A different model's resume result is unrelated and must survive a stop on
// this one — the clearing is per-model, not a blanket reset.
test('a stop does not clear a different model\'s resume outcome', () => {
  let s = initialLifecycle;
  const resumes = new Map(s.resumes);
  resumes.set('m2', { state: 'acknowledged', result: 'failed' });
  s = { ...s, resumes };

  s = stopped(s, 'n1');

  expect(s.resumes.get('m2')).toEqual({ state: 'acknowledged', result: 'failed' });
});

// The bug this wave fixes: a successful resume left the previous stop
// outcome in place, so routing a resumed model to the live view rendered
// "Stopped. The server confirmed the resident is gone." on a session that
// was, by the very same event, running again.
test('a successful resume clears the earlier stop outcome recorded for the same model', () => {
  let s = stopped(initialLifecycle, 'n1');
  expect(s.stops.has('m1')).toBe(true);

  s = resumed(s, 'n2', 'resumed');

  expect(s.stops.has('m1')).toBe(false);
  expect(s.resumes.get('m1')).toEqual({ state: 'acknowledged', result: 'resumed', nonce: 'n2' });
});

// A resume that has not (yet) succeeded must not erase a true stop banner:
// pending and failed outcomes describe the attempt, not a change of the
// model's actual state.
test('a pending or failed resume does not clear the stop outcome', () => {
  let s = stopped(initialLifecycle, 'n1');

  s = resumeEvent(s, resume('n2', 'pending'));
  expect(s.stops.has('m1')).toBe(true);

  s = resumed(s, 'n3', 'failed');
  expect(s.stops.has('m1')).toBe(true);
});

// A different model's stop outcome is unrelated and must survive a resume
// on this one — the clearing is per-model, not a blanket reset.
test('a resume does not clear a different model\'s stop outcome', () => {
  let s = initialLifecycle;
  const stops = new Map(s.stops);
  stops.set('m2', { state: 'acknowledged', mode: 'stop', result: 'stopped' });
  s = { ...s, stops };

  s = resumed(s, 'n1', 'resumed');

  expect(s.stops.get('m2')).toEqual({ state: 'acknowledged', mode: 'stop', result: 'stopped' });
});

// The four functions below were left with no unit test when this owner was
// carved out of `app.ts` — covered only indirectly, through the walkthrough's
// `stop-and-pick-up` story. Added at the phase-1 checkpoint: this repo's own
// rule is that a test which has never failed has not been shown to check
// anything, and these are wired, load-bearing functions (`app.ts` calls
// `requestStop`/`requestResume` directly; `app-model.ts` calls
// `launchRequested`/`launchSettled`), not dead code.

test('a stop request leaves the state untouched and asks the connection to send it', () => {
  const s = initialLifecycle;
  const t = requestStop(s, 'm1');

  expect(t.state).toBe(s); // same reference: this function only asks, never writes
  expect(t.effects).toEqual([{ kind: 'send-stop', modelId: 'm1' }]);
});

test('a resume request leaves the state untouched and asks the connection to send it, prompt included', () => {
  const s = initialLifecycle;

  const bare = requestResume(s, 'm1');
  expect(bare.state).toBe(s);
  expect(bare.effects).toEqual([{ kind: 'send-resume', modelId: 'm1', prompt: undefined }]);

  const withPrompt = requestResume(s, 'm1', 'go on');
  expect(withPrompt.effects).toEqual([{ kind: 'send-resume', modelId: 'm1', prompt: 'go on' }]);
});

test('a requested launch records its nonce and leaves stops and resumes untouched', () => {
  const s = stopped(initialLifecycle, 'n0');

  const next = launchRequested(s, 'nonce-1', 'reporter');

  expect(next.pendingLaunchNonce).toBe('nonce-1');
  expect(next.pendingLaunchName).toBe('reporter');
  expect(next.stops).toBe(s.stops); // untouched reference, not just an equal copy
  expect(next.resumes).toBe(s.resumes);
});

test('a settled launch clears the pending nonce and leaves stops and resumes untouched', () => {
  const s = { ...launchRequested(initialLifecycle, 'nonce-1', 'reporter'), stops: stopped(initialLifecycle, 'n0').stops };

  const next = launchSettled(s);

  expect(next.pendingLaunchNonce).toBeNull();
  expect(next.pendingLaunchName).toBeNull();
  expect(next.stops).toBe(s.stops);
  expect(next.resumes).toBe(s.resumes);
});

test('a launch whose name could not be predicted records none', () => {
  expect(launchRequested(initialLifecycle, 'nonce-1', null).pendingLaunchName).toBeNull();
  // A newer ask replaces the older name along with its nonce.
  const older = launchRequested(initialLifecycle, 'nonce-1', 'reporter');
  expect(launchRequested(older, 'nonce-2', null).pendingLaunchName).toBeNull();
});

// The compact sheet keys its red line's × by this nonce, so a second failed
// compact is a new line rather than one the operator already put away.
test('a compact outcome keeps the nonce it was signed under', () => {
  let s = compactEvent(initialLifecycle, { kind: 'compact', modelId: 'm1', nonce: 'c1', state: 'pending' });
  s = compactEvent(s, {
    kind: 'compact', modelId: 'm1', nonce: 'c1', state: 'unacknowledged',
  });
  expect(s.compacts.get('m1')).toEqual({ state: 'unacknowledged', nonce: 'c1' });
});

// Each of these four asks keeps one entry per model, keyed by nothing but the
// model. Two asks for one model can be out at once (a second tap while the
// first is still pending), and the earlier one's answer or timeout then
// arrives after the newer one was recorded. The entry describes the newer ask
// until its own answer comes, which the event functions decide by comparing
// the event's nonce with the one the entry holds.
type Family = {
  name: string;
  read: (s: typeof initialLifecycle) => { state: string; nonce?: string } | undefined;
  apply: (s: typeof initialLifecycle, nonce: string, state: 'pending' | 'acknowledged') => typeof initialLifecycle;
};
const families: Family[] = [
  {
    name: 'stop',
    read: (s) => s.stops.get('m1'),
    apply: (s, nonce, state) => stopEvent(s, {
      kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state,
      ...(state === 'acknowledged' ? { result: 'stopped' } : {}),
    }),
  },
  {
    name: 'resume',
    read: (s) => s.resumes.get('m1'),
    apply: (s, nonce, state) => resumeEvent(s, resume(nonce, state, state === 'acknowledged' ? 'failed' : undefined)),
  },
  {
    name: 'compact',
    read: (s) => s.compacts.get('m1'),
    apply: (s, nonce, state) => compactEvent(s, {
      kind: 'compact', modelId: 'm1', nonce, state,
      ...(state === 'acknowledged' ? { result: 'compacted' } : {}),
    }),
  },
  {
    name: 'harness model',
    read: (s) => s.harnessModelSwitches.get('m1'),
    apply: (s, nonce, state) => harnessModelEvent(s, {
      kind: 'harness-model', modelId: 'm1', nonce, state,
      harnessModel: nonce === 'a' ? 'opus' : 'sonnet',
      ...(state === 'acknowledged' ? { result: 'switched' } : {}),
    }, 'haiku'),
  },
];

test.each(families)("an older ask's answer does not overwrite a newer ask's state ($name)", ({ read, apply }) => {
  let s = apply(initialLifecycle, 'a', 'pending');
  s = apply(s, 'b', 'pending');
  s = apply(s, 'a', 'acknowledged');

  expect(read(s)?.nonce).toBe('b');
  expect(read(s)?.state).toBe('pending');
});
