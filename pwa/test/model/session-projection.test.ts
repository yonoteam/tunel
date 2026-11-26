import { expect, it } from 'vitest';
import { initialState } from '../../src/model/app-model.js';
import { projectSession } from '../../src/model/session-projection.js';
import { rowsUnion } from '../../src/model/finished.js';
import { activityRow, allNativeCapabilities } from '../helpers/activity-row.js';

const input = {
  state: initialState, modelId: 'root', display: { formatMessages: true, thinkingAnimation: true },
  frames: [], removal: { editing: false, confirming: null, notify: new Set<string>() },
};
const withRows = (...rows: ReturnType<typeof activityRow>[]) => ({
  ...input, state: { ...initialState, activity: { ...initialState.activity, models: rows }, link: { connState: 'live' } },
});

it('defaults an absent row and preserves the supplied frames', () => {
  const result = projectSession(input);
  expect([result.mode, result.stateWord, result.canRemove, result.native, result.backTarget]).toEqual(['running', 'running', false, undefined, 'workspaces']);
  expect(result.frames).toBe(input.frames);
});

it.each([
  ['running', 'running'], ['stopped', 'stopped'], ['unreachable', 'unreachable'], ['reconfiguring', 'running'],
] as const)('projects independent %s separately from its mode', (word, mode) => {
  const result = projectSession(withRows(activityRow('root', { state: word })));
  expect([result.mode, result.stateWord, result.canRemove]).toEqual([mode, word, word === 'stopped']);
});

it.each(['discovered', 'running', 'cancelling', 'completed', 'cancelled', 'failed', 'unknown', 'detached', 'future-state'])('preserves native word %s independently of outer mode', (word) => {
  const child = activityRow('root', { execution_kind: 'native', native_state: word, state: 'running', native_capabilities: allNativeCapabilities, native_generation: 3 });
  const result = projectSession(withRows(child));
  expect([result.mode, result.stateWord, result.native?.nativeState]).toEqual(['running', word, word]);
});

it.each(['running', 'completed', 'future-state'])('falls back to outer state %s when native state is absent', (word) => {
  const child = activityRow('root', { execution_kind: 'native', state: word });
  const result = projectSession(withRows(child));
  expect(result.stateWord).toBe(word);
  expect(result.native?.nativeState).toBeUndefined();
});

it('requires independently corroborated owner identity and projects unidentified rows', () => {
  const owner = activityRow('owner', { name: 'Owner', harness: 'codex' });
  const child = activityRow('root', { execution_kind: 'native', execution_owner_id: 'owner', authority_owner_id: 'owner', execution_scope: 'owner-unit' });
  expect(projectSession(withRows(owner, child)).native?.owner).toEqual({ id: 'owner', name: 'Owner', scope: 'owner-unit' });
  expect(projectSession(withRows({ ...owner, authority_owner_id: 'other' }, child)).native?.owner).toBeNull();
  const unidentified = projectSession({ ...withRows(owner), modelId: 'unidentified:owner' });
  expect([unidentified.title, unidentified.stateWord, unidentified.harness, unidentified.native?.owner]).toEqual(['Unidentified sub-agent', 'unknown', 'codex', { id: 'owner', name: 'Owner', scope: 'unknown' }]);
});

it('projects navigation, channel gaps, reported model and pending switch together', () => {
  const state = withRows(activityRow('root', { harness_model: 'old' })).state;
  const result = projectSession({ ...input, state: {
    ...state,
    navigation: { ...state.navigation, conversationPane: 'spawned', spawnedStack: ['owner'] },
    trace: { ...state.trace, gaps: new Map([['trace/root', { channel: 'trace/root', from: 1, to: 4, count: 4 }]]) },
    lifecycle: { ...state.lifecycle, harnessModelSwitches: new Map([['root', { state: 'pending', asked: 'new', wasReported: 'old' }]]) },
  } });
  expect([result.backTarget, result.gap, result.harnessModel, result.switchingTo]).toEqual(['conversation', { count: 4 }, 'old', 'new']);
  const fallback = projectSession({ ...input, state: {
    ...state, link: { connState: 'offline' },
    activity: { ...state.activity, models: [activityRow('root', { state: 'stopped' })] },
    navigation: { ...state.navigation, spawnedStack: ['owner'] },
    trace: { ...state.trace, harnessModels: new Map([['root', 'captured']]) },
    lifecycle: { ...state.lifecycle, harnessModelSwitches: new Map([['root', { state: 'pending', asked: 'new', wasReported: 'old' }]]) },
  } });
  expect([fallback.backTarget, fallback.canRemove, fallback.harnessModel, fallback.switchingTo]).toEqual(['spawned', false, 'captured', undefined]);
});

it('an open child the server answers absent is presented as unknown, never as running', async () => {
  const { retainUncertain, rowsById, startIds } = await import('../../src/model/finished.js');
  const root = activityRow('root', { state: 'stopped' });
  const child = activityRow('child', {
    parent_id: 'root', execution_kind: 'native', state: 'stopped', native_state: 'completed',
    native_capabilities: allNativeCapabilities, native_generation: 3, native_task_label: 'Survey',
  });
  // Another device can remove the open row. Query its retained route copy
  // by id and apply the authoritative absent answer.
  let finished = retainUncertain(initialState.finished, [child], ['child'], 'root');
  finished = startIds(finished, 'root', ['child'], 'ids-1');
  const asked = projectSession({ ...withRows(root), modelId: 'child',
    state: { ...withRows(root).state, finished } });
  finished = rowsById(finished, 'ids-1', { nonce: 'ids-1', finished_generation: 'g2',
    entries: [{ id: 'child', absent: true }] }).state;
  const state = { ...withRows(root).state, finished };
  const result = projectSession({ ...withRows(root), modelId: 'child', state });
  expect([result.mode, result.stateWord, result.native?.nativeState, result.title])
    .toEqual([asked.mode, 'unknown', 'unknown', 'Survey']);
  expect(result.native?.controls).toEqual(asked.native?.controls);
  expect(result.canRemove).toBe(false);
  // Retained route state must not enter removal or eligibility calculations.
  expect(rowsUnion(state.activity.models, state.finished).map((row) => row.id)).toEqual(['root']);
});
