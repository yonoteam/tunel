import { describe, expect, it } from 'vitest';
import { canDecide, isLive, offersPickUp, offersStop } from '../../src/state.js';
import { nativeControls, spawnedStatus } from '../../src/model/workspaces.js';
import { canRemoveConversation, canRetireResident } from '../../src/model/removal.js';
import { closureBlocker, isBulkRemovalEligible } from '../../src/model/bulk-removal.js';
import type { NativeControls } from '../../src/model/types.js';
import { activityRow, allNativeCapabilities, noNativeCapabilities } from '../helpers/activity-row.js';

// Literal outcomes characterize the current differences between consumers.
// In particular, reconfiguring is live but its Spawned dot stays neutral.
const independent = [
  // state, live, stop, pick up, decide, spawned, remove root, remove child, retire, blocker
  ['starting', true, true, false, true, 'active', false, false, false, 'child is still active'],
  ['running', true, true, false, true, 'active', false, false, false, 'child is still active'],
  ['handing-off', true, true, false, false, 'active', false, false, false, 'child is still active'],
  ['handed-off', false, false, true, false, 'inactive', true, false, false, 'child is held at a keyboard'],
  ['stopped', false, false, true, false, 'inactive', true, true, true, undefined],
  ['reconfiguring', true, true, false, false, 'unknown', false, false, false, 'child is still active'],
  ['unreachable', true, true, false, false, 'unknown', false, false, false, 'child has an unknown status'],
  ['future-state', false, false, true, false, 'unknown', false, false, false, 'child has an unknown status'],
] as const;

it('keeps a handed-off root individually askable while a stopped child is eligible for either removal flow', () => {
  const handedOff = activityRow('handed-off', { state: 'handed-off' });
  const child = activityRow('child', { state: 'stopped', parent_id: handedOff.id });
  expect(canRemoveConversation(handedOff, [handedOff])).toBe(true);
  expect(canRetireResident(handedOff, false)).toBe(false);
  expect(isBulkRemovalEligible(handedOff, { kind: 'all' }, [handedOff])).toBe(false);
  expect(canRemoveConversation(child, [handedOff, child])).toBe(true);
  expect(canRetireResident(child, false)).toBe(true);
  expect(isBulkRemovalEligible(child, { kind: 'children', parentId: handedOff.id }, [handedOff, child])).toBe(true);
});

describe.each(independent)('independent %s', (
  state, live, stop, pickUp, decide, status, removeRoot, removeChild, retire, blocker,
) => {
  const root = activityRow('root', { state });
  const parent = activityRow('parent', { state: 'stopped' });
  const child = activityRow('child', { state, parent_id: parent.id, origin: 'tunel-spawned' });
  const descendant = activityRow('descendant', { parent_id: root.id, state: 'stopped' });

  it('pins liveness, Stop, Pick up, and decisions', () => {
    expect({ live: isLive(state), stop: offersStop(state), pickUp: offersPickUp(state), decide: canDecide(state) })
      .toEqual({ live, stop, pickUp, decide });
  });
  it('pins the Spawned dot', () => { expect(spawnedStatus(child)).toBe(status); });
  it('pins root and child conversation removal with and without descendants', () => {
    expect([
      canRemoveConversation(root, [root]), canRemoveConversation(child, [parent, child]),
      canRemoveConversation(root, [root, descendant]),
      canRemoveConversation(child, [parent, child, { ...descendant, parent_id: child.id }]),
    ]).toEqual([removeRoot, removeChild, removeRoot, removeChild]);
  });
  it('pins retirement and both bulk scopes', () => {
    expect([
      canRetireResident(root, false), canRetireResident(root, true),
      isBulkRemovalEligible(root, { kind: 'all' }, [root]),
      isBulkRemovalEligible(child, { kind: 'children', parentId: parent.id }, [parent, child]),
      isBulkRemovalEligible(child, { kind: 'all' }, [parent, child]),
      isBulkRemovalEligible(parent, { kind: 'all' }, [parent, child]),
    ]).toEqual([retire, false, retire, retire, retire, retire]);
  });
  it('pins closure blockers through the descendant policy', () => {
    expect(closureBlocker([parent, child], parent)).toBe(blocker);
  });
});

// Controls use native_state ?? state, while dot/closure use native_state alone.
// Columns: direct input, cancel, retire, context, model, compact.
const controlsByWord = {
  discovered: [false, 'enabled', false, true, false, false],
  running: [true, 'enabled', false, true, true, true],
  cancelling: [false, 'pending', false, false, false, false],
  completed: [false, 'disabled', true, false, false, false],
  cancelled: [false, 'disabled', true, false, false, false],
  failed: [false, 'disabled', true, false, false, false],
  unknown: [false, 'disabled', false, false, false, false],
  detached: [false, 'disabled', true, false, false, false],
  'future-state': [false, 'disabled', false, false, false, false],
} as const;

const native = [
  // native state, spawned status, closure blocker (outer state never settles a descendant)
  ['discovered', 'active', 'child is still active'],
  ['running', 'active', 'child is still active'],
  ['cancelling', 'active', 'child is still active'],
  ['completed', 'inactive', undefined],
  ['cancelled', 'inactive', undefined],
  ['failed', 'inactive', undefined],
  ['unknown', 'unknown', 'child has an unknown status'],
  ['detached', 'inactive', undefined],
  [undefined, 'unknown', 'child has an unknown status'],
  ['future-state', 'unknown', 'child has an unknown status'],
] as const;

for (const outerState of Object.keys(controlsByWord) as (keyof typeof controlsByWord)[]) {
  describe.each(native)(`native outer=${outerState}, native=%s`, (nativeState, status, blocker) => {
    const parent = activityRow('parent', { state: 'stopped' });
    const child = activityRow('child', {
      state: outerState, native_state: nativeState, execution_kind: 'native', origin: 'native',
      parent_id: parent.id, execution_owner_id: parent.id, authority_owner_id: parent.id,
    });
    const expected = controlsByWord[nativeState ?? outerState];
    const terminal = expected[2];

    it('pins the native-only Spawned dot', () => { expect(spawnedStatus(child)).toBe(status); });
    it('pins the native-only closure blocker', () => {
      expect(closureBlocker([parent, child], parent)).toBe(blocker);
    });
    it('pins every native control with generation, descendant, capability, and scope evidence', () => {
      for (const generation of [undefined, 0] as const) {
        for (const hasDescendants of [undefined, false, true] as const) {
          for (const measured of [false, true]) {
            for (const scope of ['owner-unit', 'remote']) {
              const actual = nativeControls({
                ...child, native_generation: generation, execution_scope: scope,
                native_capabilities: measured ? allNativeCapabilities : noNativeCapabilities,
              }, hasDescendants);
              const want: NativeControls = {
                directInput: measured && generation !== undefined && expected[0],
                cancellation: measured && generation !== undefined ? expected[1] : 'disabled',
                retire: terminal && hasDescendants === false,
                contextUsage: measured && expected[3], modelSelection: measured && expected[4],
                compaction: measured && expected[5], fileRoot: measured && scope === 'owner-unit',
              };
              expect(actual, JSON.stringify({ generation, hasDescendants, measured, scope })).toEqual(want);
            }
          }
        }
      }
    });
    it('pins retirement, conversation removal, and bulk removal fallbacks', () => {
      const descendant = activityRow('descendant', { parent_id: child.id, state: 'stopped' });
      const rows = [parent, child];
      expect([
        canRetireResident(child, false), canRetireResident(child, true),
        canRemoveConversation(child, rows), canRemoveConversation({ ...child, parent_id: undefined }, [child]),
        canRemoveConversation(child, [...rows, descendant]),
        isBulkRemovalEligible(child, { kind: 'children', parentId: parent.id }, rows),
        isBulkRemovalEligible(child, { kind: 'children', parentId: parent.id }, [...rows, descendant]),
        isBulkRemovalEligible(child, { kind: 'all' }, rows),
        isBulkRemovalEligible(parent, { kind: 'all' }, rows),
        isBulkRemovalEligible({ ...child, parent_id: undefined }, { kind: 'all' }, [child]),
      ]).toEqual([terminal, false, terminal, false, terminal, terminal, false, blocker === undefined, blocker === undefined, false]);
    });
  });
}
