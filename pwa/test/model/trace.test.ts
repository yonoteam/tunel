import { test, expect } from 'vitest';
import {
  initialTrace, gapSeen, gapClosed, clearGap, expandGap, noteHarnessModel, gapFor,
  coordinatorOrigin, foldProjection,
} from '../../src/model/trace.js';

// The defect, in the shape four captured traces showed it: the operator is
// reading a session whose trace is missing 504 records, a heartbeat arrives on
// `control` with a jumped sequence, and the marker offering those 504 records
// disappears. `Conn` still knows they are missing; only this state forgot.
//
// The rule is not new — `gapClosed` below already carries it in its own doc
// comment ("clears only if it is for the channel the event names"). It was
// simply never applied to the other half.
test('a gap on another channel does not displace the one being read', () => {
  const reading = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 504, count: 504 }).state;
  const heartbeatJumped = gapSeen(reading, { channel: 'control', from: 11, to: 13, count: 3 }).state;
  expect(gapFor(heartbeatJumped, 'trace/m1'))
    .toEqual({ channel: 'trace/m1', from: 1, to: 504, count: 504 });
});

test('both channels keep their own gap', () => {
  const reading = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 504, count: 504 }).state;
  const both = gapSeen(reading, { channel: 'control', from: 11, to: 13, count: 3 }).state;
  expect(gapFor(both, 'control')).toEqual({ channel: 'control', from: 11, to: 13, count: 3 });
  expect(gapFor(both, 'trace/other')).toBeNull();
});

test('expanding reserves room before asking, and only for the page asked for', () => {
  const seeded = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 900, count: 900 }).state;
  const r = expandGap(seeded, 'trace/m1', 100);
  expect(r.effects).toEqual([
    { kind: 'reserve-cache', channel: 'trace/m1', count: 100 },
    { kind: 'expand-gap', channel: 'trace/m1', limit: 100 },
  ]);
});

test('a limit larger than the gap reserves only the gap', () => {
  const seeded = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 10, count: 10 }).state;
  expect(expandGap(seeded, 'trace/m1', 500).effects[0])
    .toEqual({ kind: 'reserve-cache', channel: 'trace/m1', count: 10 });
});

test('a channel with no tracked gap asks anyway and reserves nothing', () => {
  const r = expandGap(initialTrace, 'trace/other', 100);
  expect(r.effects).toEqual([{ kind: 'expand-gap', channel: 'trace/other', limit: 100 }]);
});

test('gapClosed clears a matching gap', () => {
  const seeded = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 10, count: 10 }).state;
  const closed = gapClosed(seeded, 'trace/m1');
  expect(gapFor(closed, 'trace/m1')).toBeNull();
});

test('gapClosed leaves a gap for a different channel alone', () => {
  const seeded = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 10, count: 10 }).state;
  const closed = gapClosed(seeded, 'trace/other');
  expect(gapFor(closed, 'trace/m1')).toEqual({ channel: 'trace/m1', from: 1, to: 10, count: 10 });
});

test('clearGap clears unconditionally, regardless of channel', () => {
  const seeded = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 10, count: 10 }).state;
  expect(gapFor(clearGap(seeded), 'trace/m1')).toBeNull();
});

test('noteHarnessModel captures the model from a system/init record on a trace channel', () => {
  const s = noteHarnessModel(initialTrace, 'trace/m1', { type: 'system', subtype: 'init', model: 'claude-sonnet' });
  expect(s.harnessModels.get('m1')).toBe('claude-sonnet');
});

test('noteHarnessModel ignores records off a trace channel', () => {
  const s = noteHarnessModel(initialTrace, 'control', { type: 'system', subtype: 'init', model: 'claude-sonnet' });
  expect(s.harnessModels.size).toBe(0);
});

test('noteHarnessModel ignores non-init records', () => {
  const s = noteHarnessModel(initialTrace, 'trace/m1', { type: 'assistant', subtype: 'init', model: 'claude-sonnet' });
  expect(s.harnessModels.size).toBe(0);
});

test('noteHarnessModel ignores a non-string model field', () => {
  const s = noteHarnessModel(initialTrace, 'trace/m1', { type: 'system', subtype: 'init', model: 42 });
  expect(s.harnessModels.size).toBe(0);
});

test('noteHarnessModel ignores non-object bodies', () => {
  const s = noteHarnessModel(initialTrace, 'trace/m1', null);
  expect(s.harnessModels.size).toBe(0);
});

test('a transition does not mutate its argument', () => {
  const before = gapSeen(initialTrace, { channel: 'trace/m1', from: 1, to: 10, count: 10 }).state;
  expandGap(before, 'trace/m1', 5);
  expect(gapFor(before, 'trace/m1')).toEqual({ channel: 'trace/m1', from: 1, to: 10, count: 10 });
});

const coordinatorProjection = (
  stage: string, projectionId: string, participantId = 'resident-1',
) => ({
  type: 'tunel', subtype: 'coordinator_message',
  message_id: 'message-1', projection_id: projectionId, participant_id: participantId,
  exchange_id: 'exchange-1', sender_id: 'coordinator-1', sender_name: 'Coordinator',
  recipient_id: 'resident-1', recipient_name: 'Resident',
  direction: 'coordinator-to-resident', timestamp_ms: 50, text: 'Review this change.', stage,
  coordinator_origin: { version: 1, coordinator_id: 'coordinator-1', coordinator_name: 'Coordinator' },
});

const coordinatorEvent = (
  stage: string, projectionId: string, channel: string, revision: number,
  participantId = 'resident-1',
) => ({
  channel, revision, type: 'trace',
  body: coordinatorProjection(stage, projectionId, participantId),
});

test('coordinator origin is trusted only from a typed current projection marker', () => {
  expect(coordinatorOrigin(coordinatorProjection('pending', 'p1'))).toEqual({
    coordinatorId: 'coordinator-1', coordinatorName: 'Coordinator',
  });
  expect(coordinatorOrigin({ coordinator_origin: {
    version: 2, coordinator_id: 'coordinator-1', coordinator_name: 'Coordinator',
  } })).toBeUndefined();
  expect(coordinatorOrigin({ coordinator_origin: {
    version: 1, coordinator_id: 'coordinator-1', coordinator_name: 4,
  } })).toBeUndefined();
});

test('coordinator projection folds by message identity and never regresses to a stale stage', () => {
  const pending = foldProjection(initialTrace, {
    channel: 'trace/resident-1', revision: 4, type: 'trace', body: coordinatorProjection('pending', 'p1'),
  });
  const accepted = foldProjection(pending, {
    channel: 'trace/resident-1', revision: 5, type: 'trace',
    body: coordinatorProjection('harness-accepted', 'p2'),
  });
  const stale = foldProjection(accepted, {
    channel: 'trace/resident-1', revision: 6, type: 'trace',
    body: coordinatorProjection('pending', 'p3'),
  });
  expect(accepted.coordinatorMessages.get('message-1')?.stage).toBe('harness-accepted');
  expect(stale.coordinatorMessages.get('message-1')?.stage).toBe('harness-accepted');
  expect(stale.coordinatorMessages.get('message-1')?.coordinatorOrigin).toEqual({
    coordinatorId: 'coordinator-1', coordinatorName: 'Coordinator',
  });
});

test('transport acceptance may settle refused, but a later pending projection cannot replace refusal', () => {
  let state = foldProjection(initialTrace,
    coordinatorEvent('transport-accepted', 'p1', 'trace/resident-1', 1));
  state = foldProjection(state,
    coordinatorEvent('refused', 'p2', 'trace/resident-1', 2));
  state = foldProjection(state,
    coordinatorEvent('pending', 'p3', 'trace/resident-1', 3));

  expect(state.coordinatorMessages.get('message-1')?.stage).toBe('refused');
  expect(state.projectionRevisions.get('trace/resident-1')).toBe(3);
});

test('refused remains terminal when a later unknown outcome is projected', () => {
  let state = foldProjection(initialTrace,
    coordinatorEvent('refused', 'p1', 'trace/resident-1', 1));
  state = foldProjection(state,
    coordinatorEvent('unknown', 'p2', 'trace/resident-1', 2));

  expect(state.coordinatorMessages.get('message-1')?.stage).toBe('refused');
});

test('unknown stays terminal across participants while the second channel revision advances', () => {
  let state = foldProjection(initialTrace,
    coordinatorEvent('unknown', 'p1', 'trace/resident-1', 4, 'resident-1'));
  state = foldProjection(state,
    coordinatorEvent('harness-accepted', 'p2', 'trace/resident-2', 11, 'resident-2'));

  expect(state.coordinatorMessages.get('message-1')?.stage).toBe('unknown');
  expect(state.projectionRevisions.get('trace/resident-2')).toBe(11);
  state = foldProjection(state,
    coordinatorEvent('pending', 'p3', 'trace/resident-2', 10, 'resident-2'));
  expect(state.coordinatorMessages.get('message-1')?.stage).toBe('unknown');
  expect(state.projectionRevisions.get('trace/resident-2')).toBe(11);
});

test('harness acceptance remains terminal when a later refusal is projected', () => {
  let state = foldProjection(initialTrace,
    coordinatorEvent('harness-accepted', 'p1', 'trace/resident-1', 1));
  state = foldProjection(state,
    coordinatorEvent('refused', 'p2', 'trace/resident-1', 2));

  expect(state.coordinatorMessages.get('message-1')?.stage).toBe('harness-accepted');
});

test('delivered settles a sent message and stays terminal when a later stage is projected', () => {
  let state = foldProjection(initialTrace,
    coordinatorEvent('transport-accepted', 'p1', 'trace/resident-1', 1));
  state = foldProjection(state,
    coordinatorEvent('delivered', 'p2', 'trace/resident-1', 2));
  expect(state.coordinatorMessages.get('message-1')?.stage).toBe('delivered');
  for (const [later, revision] of [['pending', 3], ['transport-accepted', 4], ['unknown', 5]] as const) {
    state = foldProjection(state, coordinatorEvent(later, `p${revision}`, 'trace/resident-1', revision));
    expect(state.coordinatorMessages.get('message-1')?.stage).toBe('delivered');
  }
});

test('an unrecognized later stage cannot replace a known coordinator outcome', () => {
  let state = foldProjection(initialTrace,
    coordinatorEvent('pending', 'p1', 'trace/resident-1', 1));
  state = foldProjection(state,
    coordinatorEvent('future-outcome', 'p2', 'trace/resident-1', 2));

  expect(state.coordinatorMessages.get('message-1')?.stage).toBe('pending');
});

test('a stale revision is ignored and the channel watermark keeps the newest', () => {
  const ordinary = foldProjection(initialTrace, {
    channel: 'trace/owner-1', revision: 8, type: 'trace',
    body: { type: 'assistant', subtype: 'message', text: 'ordinary trace record' },
  });
  const stale = foldProjection(ordinary, {
    channel: 'trace/owner-1', revision: 6, type: 'trace', body: { type: 'assistant' },
  });
  expect(stale).toBe(ordinary);
  expect(stale.projectionRevisions.get('trace/owner-1')).toBe(8);
});

test('anything on an owner\'s unidentified channel marks that owner, and only that owner', () => {
  let state = foldProjection(initialTrace, {
    channel: 'trace/owner-1', revision: 1, type: 'trace', body: { type: 'assistant' },
  });
  expect(state.unidentifiedOwners.size).toBe(0);
  state = foldProjection(state, {
    channel: 'native-unattributed/owner-2', revision: 1, type: 'trace',
    body: { type: 'assistant', agent_id: 'ghost' },
  });
  // A record an older server wrote there counts too, whatever its shape.
  state = foldProjection(state, {
    channel: 'native-unattributed/owner-3', revision: 4, type: 'native_unattributed', body: 'not an object',
  });
  expect([...state.unidentifiedOwners].sort()).toEqual(['owner-2', 'owner-3']);
  expect(foldProjection(state, {
    channel: 'native-unattributed/owner/2', revision: 1, type: 'trace', body: {},
  }).unidentifiedOwners.has('owner/2')).toBe(false);
});

// Petunio, 2026-11-01: its unidentified channel held only two heartbeats for
// its own Bash calls, stored before heartbeats went to their caller, and the
// row opened empty. Operator: "It should be an item of the trace, not in
// Spawned" — and on the trace, a heartbeat draws nothing (2026-10-27). So a
// heartbeat is the owner's record and puts up no row; anything else still does.
test('a heartbeat on an unidentified channel is the owner\'s, and puts up no row', () => {
  const heartbeat = { type: 'tool_progress', heartbeat: true, tool_name: 'Bash', elapsed_time_seconds: 30,
    parent_tool_use_id: 'toolu_x', tool_use_id: 'toolu_x-heartbeat-0' };
  let state = foldProjection(initialTrace, {
    channel: 'native-unattributed/owner-1', revision: 1, type: 'trace', body: heartbeat,
  });
  state = foldProjection(state, {
    channel: 'native-unattributed/owner-1', revision: 2, type: 'trace', body: heartbeat,
  });
  expect(state.unidentifiedOwners.size).toBe(0);
  state = foldProjection(state, {
    channel: 'native-unattributed/owner-1', revision: 3, type: 'trace', body: { type: 'assistant', agent_id: 'ghost' },
  });
  expect([...state.unidentifiedOwners]).toEqual(['owner-1']);
});
