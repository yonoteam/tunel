import { test, expect } from 'vitest';
import {
  initialLifecycle, stopEvent, resumeEvent, compactEvent, harnessModelEvent,
  requestStop, requestResume, launchRequested, launchSettled,
} from '../../src/model/lifecycle.js';
import type { ConnEvent } from '../../src/connection/conn.js';

function stop(nonce: string, result: string): Extract<ConnEvent, { kind: 'stop' }> {
  return { kind: 'stop', modelId: 'm1', nonce, mode: 'stop', state: 'acknowledged', result };
}

// Record the request before its answer, matching the connection's `pending`
// event on send. An existing entry with a different nonce rejects the answer.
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

// Stop after a successful pick-up must clear the earlier resume outcome.
// Otherwise the stopped view displays contradictory Stopped and Resumed
// status messages for the same model.
test('a stop clears any earlier resume outcome recorded for the same model', () => {
  let s = resumed(initialLifecycle, 'n1', 'resumed');

  s = stopped(s, 'n2');

  // The nonce identifies which stop outcome a dismissal applies to.
  expect(s.stops.get('m1')).toEqual({ state: 'acknowledged', mode: 'stop', result: 'stopped', nonce: 'n2' });
  expect(s.resumes.has('m1')).toBe(false);
});

// Stop/resume clearing is per model, so unrelated outcomes remain valid.
test('a stop does not clear a different model\'s resume outcome', () => {
  let s = initialLifecycle;
  const resumes = new Map(s.resumes);
  resumes.set('m2', { state: 'acknowledged', result: 'failed' });
  s = { ...s, resumes };

  s = stopped(s, 'n1');

  expect(s.resumes.get('m2')).toEqual({ state: 'acknowledged', result: 'failed' });
});

// A successful resume must clear the preceding stop outcome or the live
// session would claim the resident is gone while it is running again.
test('a successful resume clears the earlier stop outcome recorded for the same model', () => {
  let s = stopped(initialLifecycle, 'n1');
  expect(s.stops.has('m1')).toBe(true);

  s = resumed(s, 'n2', 'resumed');

  expect(s.stops.has('m1')).toBe(false);
  expect(s.resumes.get('m1')).toEqual({ state: 'acknowledged', result: 'resumed', nonce: 'n2' });
});

// Pending and failed resume outcomes describe the attempt, not a change to
// the resident's state, so they must preserve the stop status.
test('a pending or failed resume does not clear the stop outcome', () => {
  let s = stopped(initialLifecycle, 'n1');

  s = resumeEvent(s, resume('n2', 'pending'));
  expect(s.stops.has('m1')).toBe(true);

  s = resumed(s, 'n3', 'failed');
  expect(s.stops.has('m1')).toBe(true);
});

// Stop/resume clearing is per model, so unrelated outcomes remain valid.
test('a resume does not clear a different model\'s stop outcome', () => {
  let s = initialLifecycle;
  const stops = new Map(s.stops);
  stops.set('m2', { state: 'acknowledged', mode: 'stop', result: 'stopped' });
  s = { ...s, stops };

  s = resumed(s, 'n1', 'resumed');

  expect(s.stops.get('m2')).toEqual({ state: 'acknowledged', mode: 'stop', result: 'stopped' });
});


test('a stop request leaves the state untouched and asks the connection to send it', () => {
  const s = initialLifecycle;
  const t = requestStop(s, 'm1');

  expect(t.state).toBe(s);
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
  expect(next.stops).toBe(s.stops);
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
  const older = launchRequested(initialLifecycle, 'nonce-1', 'reporter');
  expect(launchRequested(older, 'nonce-2', null).pendingLaunchName).toBeNull();
});

// Dismissal uses this nonce so dismissing one failed compaction cannot hide
// a later failure.
test('a compact outcome keeps the nonce it was signed under', () => {
  let s = compactEvent(initialLifecycle, { kind: 'compact', modelId: 'm1', nonce: 'c1', state: 'pending' });
  s = compactEvent(s, {
    kind: 'compact', modelId: 'm1', nonce: 'c1', state: 'unacknowledged',
  });
  expect(s.compacts.get('m1')).toEqual({ state: 'unacknowledged', nonce: 'c1' });
});

// Each family stores one entry per model. A second request can supersede a
// pending request before its answer arrives. Compare nonces to prevent that
// stale answer from overwriting the newer request.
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
