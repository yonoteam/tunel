import { test, expect } from 'vitest';
import {
  initialRemoval, toggleEdit, confirm, requestForget, forgetEvent, retireIfGone, onLinkLost,
  retireFeedback, forgetOutcomeStillStands, canRetireResident, canRemoveConversation,
} from '../../src/model/removal.js';
import type { ModelRow } from '../../src/views/types.js';
import type { ActivityRow } from '../../src/model/types.js';

test('a forget already in flight shows pending and does not ask again', () => {
  const r = requestForget(initialRemoval, 'm1', { alreadyPending: true });
  expect(r.effects).toEqual([]);
  expect(r.state.forget).toEqual({ modelId: 'm1', state: 'pending' });
});

test('a lost link disarms the mode and closes the confirmation', () => {
  let s = toggleEdit(initialRemoval).state;
  s = confirm(s, 'm1').state;
  const r = onLinkLost(s);
  expect(r.state.editing).toBe(false);
  expect(r.state.confirming).toBeNull();
});

test('a repeated not-found closes the confirmation; a first one does not', () => {
  // Open confirmation first: `requestForget` sends a request but does not
  // open a sheet. Starting from `initialRemoval` would test a different
  // interaction and incorrectly require sending to open confirmation.
  const armed = confirm(toggleEdit(initialRemoval).state, 'm1').state;

  const first = forgetEvent(requestForget(armed, 'm1', { alreadyPending: false }).state,
    { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'not-found' } as never);
  expect(first.confirming).toBe('m1');

  const asked = requestForget(first, 'm1', { alreadyPending: false }).state;
  const second = forgetEvent(asked,
    { kind: 'forget', modelId: 'm1', nonce: 'n2', state: 'acknowledged', result: 'not-found' } as never);
  expect(second.confirming).toBeNull();  // Repetition confirms current absence.
});


test('toggling edit mode on from a clean state arms it with nothing open', () => {
  const r = toggleEdit(initialRemoval);
  expect(r.effects).toEqual([]);
  expect(r.state).toEqual({ ...initialRemoval, editing: true });
});

test('toggling edit mode off drops an open confirmation and its outcome', () => {
  const armed = confirm(toggleEdit(initialRemoval).state, 'm1').state;
  const withOutcome = forgetEvent(armed,
    { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'busy' } as never);
  const r = toggleEdit(withOutcome);
  expect(r.state.editing).toBe(false);
  expect(r.state.confirming).toBeNull();
  expect(r.state.forget).toBeUndefined();
});

test('opening a confirmation drops whatever the last one was told', () => {
  const armed = toggleEdit(initialRemoval).state;
  const first = confirm(armed, 'm1').state;
  const withOutcome = forgetEvent(first,
    { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'failed' } as never);
  const r = confirm(withOutcome, 'm2');
  expect(r.state.confirming).toBe('m2');
  expect(r.state.forget).toBeUndefined();
});

test('closing a confirmation passes null through unchanged', () => {
  const armed = confirm(toggleEdit(initialRemoval).state, 'm1').state;
  const r = confirm(armed, null);
  expect(r.state.confirming).toBeNull();
});

test('a fresh ask emits the send-forget effect and records the attempt', () => {
  const r = requestForget(initialRemoval, 'm1', { alreadyPending: false });
  expect(r.effects).toEqual([{ kind: 'send-forget', modelId: 'm1' }]);
  // Check the internal attempt count through the observable repeat outcome.
  const second = requestForget(r.state, 'm1', { alreadyPending: false });
  const outcome = forgetEvent(second.state,
    { kind: 'forget', modelId: 'm1', nonce: 'n2', state: 'acknowledged', result: 'not-found' } as never);
  expect(outcome.forget?.repeat).toBe(true);
});

test('a first-ask not-found is carried with repeat false', () => {
  const armed = confirm(toggleEdit(initialRemoval).state, 'm1').state;
  const asked = requestForget(armed, 'm1', { alreadyPending: false }).state;
  const outcome = forgetEvent(asked,
    { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'not-found' } as never);
  expect(outcome.forget?.repeat).toBe(false);
  expect(outcome.confirming).toBe('m1');
});

test('a completed removal closes the confirmation and puts the armed mode away', () => {
  const armed = confirm(toggleEdit(initialRemoval).state, 'm1').state;
  const r = forgetEvent(armed,
    { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'acknowledged', result: 'forgotten' } as never);
  expect(r.confirming).toBeNull();
  expect(r.editing).toBe(false);
  expect(r.forget).toEqual({ modelId: 'm1', state: 'acknowledged', result: 'forgotten', repeat: false });
});

test('a pending event carries state through untouched', () => {
  const r = forgetEvent(initialRemoval,
    { kind: 'forget', modelId: 'm1', nonce: 'n1', state: 'pending' } as never);
  expect(r.forget).toEqual({ modelId: 'm1', state: 'pending', result: undefined, repeat: false });
});

const NOW = 1_700_000_000_000;
const row = (id: string, state: string): ModelRow =>
  ({ id, state, last_activity: NOW, harness: 'claude-code' });

test('retireIfGone clears an outcome the activity map no longer supports', () => {
  const s = { ...initialRemoval, forget: { modelId: 'm1', state: 'acknowledged' as const, result: 'forgotten' } };
  const r = retireIfGone(s, [row('m2', 'running')]);
  expect(r.forget).toBeUndefined();
});

test('retireIfGone leaves a still-true outcome alone', () => {
  const s = { ...initialRemoval, forget: { modelId: 'm1', state: 'acknowledged' as const, result: 'forgotten' } };
  const r = retireIfGone(s, [row('m1', 'stopped')]);
  expect(r.forget).toEqual({ modelId: 'm1', state: 'acknowledged', result: 'forgotten' });
});

test('retireIfGone is a no-op when nothing is shown', () => {
  const r = retireIfGone(initialRemoval, [row('m1', 'stopped')]);
  expect(r).toBe(initialRemoval);
});

test('a lost link leaves a shown outcome alone', () => {
  const s = { ...initialRemoval, forget: { modelId: 'm1', state: 'acknowledged' as const, result: 'busy' } };
  const r = onLinkLost(s);
  expect(r.state.forget).toEqual({ modelId: 'm1', state: 'acknowledged', result: 'busy' });
});

test('retireFeedback clears whatever the list was showing', () => {
  const s = { ...initialRemoval, forget: { modelId: 'm1', state: 'acknowledged' as const, result: 'forgotten' } };
  expect(retireFeedback(s).forget).toBeUndefined();
});

test('retireFeedback is a no-op when there is nothing to clear', () => {
  expect(retireFeedback(initialRemoval).forget).toBeUndefined();
});


test('an outcome stands while the session it is about is still listed', () => {
  const models = [row('m1', 'stopped')];
  expect(forgetOutcomeStillStands(
    { modelId: 'm1', state: 'acknowledged', result: 'forgotten' }, models,
  )).toBe(true);
});

test('the list catching up is what retires a removal that succeeded', () => {
  // Keep feedback between the removal answer and the activity-map refresh.
  // Once the refreshed map confirms absence, the feedback is redundant.
  expect(forgetOutcomeStillStands(
    { modelId: 'm1', state: 'acknowledged', result: 'forgotten' }, [row('m2', 'running')],
  )).toBe(false);
});

test('a silence that turns out to have worked stops insisting it is unknown', () => {
  expect(forgetOutcomeStillStands(
    { modelId: 'm1', state: 'unacknowledged' }, [],
  )).toBe(false);
});

test('a stop-it-first refusal is retired once the session has stopped', () => {
  // These results require a stop first. `isLive` also classifies
  // `unreachable` as live, so retain that instruction until the row stops.
  for (const result of ['running', 'starting', 'handing-off', 'unreachable']) {
    const refusal = { modelId: 'm1', state: 'acknowledged' as const, result };
    expect(forgetOutcomeStillStands(refusal, [row('m1', 'running')]), result).toBe(true);
    expect(forgetOutcomeStillStands(refusal, [row('m1', 'starting')]), result).toBe(true);
    // Do not keep instructing the operator to stop a resident already stopped.
    expect(forgetOutcomeStillStands(refusal, [row('m1', 'stopped')]), result).toBe(false);
  }
});

test('a refusal naming a terminal persists, since that row is never live', () => {
  // Terminal occupancy differs from resident liveness. Both `in-use` and
  // `maybe-in-use` apply to stopped or handed-off rows. Retiring on liveness
  // would erase these messages immediately. The uncertainty in `maybe-in-use`
  // concerns which transcript a terminal holds, not whether the resident runs.
  for (const result of ['in-use', 'maybe-in-use']) {
    const refusal = { modelId: 'm1', state: 'acknowledged' as const, result };
    expect(forgetOutcomeStillStands(refusal, [row('m1', 'handed-off')]), result).toBe(true);
    expect(forgetOutcomeStillStands(refusal, [row('m1', 'stopped')]), result).toBe(true);
    expect(forgetOutcomeStillStands(refusal, [row('m1', 'unreachable')]), result).toBe(true);
  }
});

test('a refusal with something still to act on is not retired by an unrelated update', () => {
  // Activity state cannot resolve server failure, busy or not-found outcomes.
  // Keep their feedback until the operator leaves it.
  for (const result of ['failed', 'busy', 'not-found']) {
    expect(forgetOutcomeStillStands(
      { modelId: 'm1', state: 'acknowledged', result }, [row('m1', 'stopped')],
    ), result).toBe(true);
  }
});

test('an outcome still in flight is never retired out from under itself', () => {
  expect(forgetOutcomeStillStands(
    { modelId: 'm1', state: 'pending' }, [row('m1', 'stopped')],
  )).toBe(true);
});

const resident = (id: string, fields: Partial<ActivityRow> = {}): ActivityRow => ({
  ...row(id, 'stopped'), name: id, workspace_id: 'ws-a', workspace_label: 'repo',
  origin: 'operator', capabilities: { coordinator: false }, execution_kind: 'independent',
  execution_owner_id: id, authority_owner_id: id, execution_scope: 'unknown',
  native_capabilities: {
    direct_input: false, cooperative_cancel: false, context_usage: false,
    model_selection: false, compaction: false, file_root: false,
  },
  ...fields,
});

test('direct conversation removal allows stopped or handed-off independent top-level terminal trees', () => {
  const stopped = resident('stopped');
  const handedOff = resident('handed-off', { state: 'handed-off' });
  expect(canRemoveConversation(stopped, [stopped])).toBe(true);
  expect(canRemoveConversation(handedOff, [handedOff])).toBe(true);

  for (const state of ['running', 'starting', 'handing-off', 'reconfiguring', 'unreachable']) {
    const row = resident(state, { state });
    expect(canRemoveConversation(row, [row]), state).toBe(false);
  }
  const native = resident('native', { state: 'stopped', execution_kind: 'native', origin: 'native' });
  const child = resident('child', { parent_id: 'stopped' });
  const grandchild = resident('grandchild', { parent_id: 'child' });
  expect(canRemoveConversation(native, [native])).toBe(false);
  expect(canRemoveConversation(child, [child])).toBe(true);
  expect(canRemoveConversation(stopped, [stopped, child, grandchild])).toBe(true);
});

test('direct child conversations retain individual removal when their whole tree is terminal', () => {
  const owner = resident('owner', { state: 'running' });
  const independent = resident('independent-child', {
    parent_id: owner.id, state: 'stopped', origin: 'tunel-spawned',
  });
  expect(canRemoveConversation(independent, [owner, independent])).toBe(true);
  expect(canRemoveConversation({ ...independent, state: 'handed-off' }, [owner, independent])).toBe(false);
  expect(canRemoveConversation({ ...independent, state: 'running' }, [owner, independent])).toBe(false);

  for (const state of ['completed', 'cancelled', 'failed', 'detached']) {
    const native = resident(`native-${state}`, {
      parent_id: owner.id, state, native_state: state,
      execution_kind: 'native', origin: 'native', execution_owner_id: owner.id,
    });
    expect(canRemoveConversation(native, [owner, native]), state).toBe(true);
    const grandchild = resident(`grandchild-${state}`, { parent_id: native.id });
    expect(canRemoveConversation(native, [owner, native, grandchild]), `${state} with descendant`).toBe(true);
  }

  const nativeRunning = resident('native-running', {
    parent_id: owner.id, state: 'running', native_state: 'running',
    execution_kind: 'native', origin: 'native', execution_owner_id: owner.id,
  });
  const independentWithChild = resident('independent-with-child', { parent_id: owner.id });
  const grandchild = resident('nested', { parent_id: independentWithChild.id });
  expect(canRemoveConversation(nativeRunning, [owner, nativeRunning])).toBe(false);
  expect(canRemoveConversation(independentWithChild, [owner, independentWithChild, grandchild])).toBe(true);
});

test('independent retirement requires positively stopped state and no extant descendants', () => {
  expect(canRetireResident(resident('stopped'), false)).toBe(true);
  expect(canRetireResident(resident('stopped'), true)).toBe(false);
  expect(canRetireResident(resident('running', { state: 'running' }), false)).toBe(false);
  expect(canRetireResident(resident('reconfiguring', { state: 'reconfiguring' }), false)).toBe(false);
  expect(canRetireResident(resident('unreachable', { state: 'unreachable' }), false)).toBe(false);
});

test('native retirement allows only terminal or detached state and never depends on owner liveness', () => {
  for (const state of ['completed', 'cancelled', 'failed', 'detached']) {
    expect(canRetireResident(resident('native', {
      state, native_state: state, origin: 'native', execution_kind: 'native',
      execution_owner_id: 'owner',
    }), false), state).toBe(true);
    expect(canRetireResident(resident('native', {
      state, native_state: state, origin: 'native', execution_kind: 'native',
    }), true), state).toBe(false);
  }
  for (const state of ['discovered', 'running', 'cancelling', 'unknown']) {
    expect(canRetireResident(resident('native', {
      state, native_state: state, origin: 'native', execution_kind: 'native',
    }), false), state).toBe(false);
  }
});

test('an unknown native word cannot inherit a terminal outer state for direct removal or retirement', () => {
  const native = resident('native', {
    parent_id: 'owner', state: 'completed', native_state: 'future-state',
    execution_kind: 'native', origin: 'native',
  });
  expect(canRemoveConversation(native, [native])).toBe(false);
  expect(canRetireResident(native, false)).toBe(false);
});

test('a terminal native conversation is removable when every descendant has stopped', () => {
  const native = resident('native', {
    parent_id: 'owner', state: 'running', native_state: 'completed',
    execution_kind: 'native', origin: 'native',
  });
  const child = resident('child', { parent_id: native.id });
  expect(canRemoveConversation(native, [native])).toBe(true);
  expect(canRemoveConversation(native, [native, child])).toBe(true);
  expect(canRetireResident(native, true)).toBe(false);
});

test('a_row_with_finished_children_can_start_the_complete_removal_walk', () => {
  const row = resident('finished-parent', { finished_children: 1 });
  expect(canRemoveConversation(row, [row])).toBe(true);
});
