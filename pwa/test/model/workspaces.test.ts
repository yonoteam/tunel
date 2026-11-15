import { describe, expect, it } from 'vitest';
import {
  directChildren, descendants, descendantTree, groupWorkspaces, nativeControls, spawnedChildrenByRecency,
  spawnedStatus, workspaceRoute,
} from '../../src/model/workspaces.js';
import { initialNavigation, openSettings } from '../../src/model/navigation.js';
import type { ActivityRow, NativeCapabilities } from '../../src/model/types.js';

const noNative: NativeCapabilities = {
  direct_input: false, cooperative_cancel: false, context_usage: false,
  model_selection: false, compaction: false, file_root: false,
};
const allNative: NativeCapabilities = {
  direct_input: true, cooperative_cancel: true, context_usage: true,
  model_selection: true, compaction: true, file_root: true,
};

function row(id: string, fields: Partial<ActivityRow> = {}): ActivityRow {
  return {
    id, state: 'running', last_activity: 1, harness: 'claude-code', name: id,
    workspace_id: 'ws-a', workspace_label: 'repo', origin: 'operator',
    capabilities: { coordinator: false }, execution_kind: 'independent',
    execution_owner_id: id, authority_owner_id: id, execution_scope: 'unknown',
    native_capabilities: noNative,
    ...fields,
  };
}

describe('workspace projection', () => {
  it('groups only top-level residents by opaque workspace id, never by dir or label', () => {
    const models = [
      row('a', { dir: '/one/repo', workspace_id: 'opaque-1', workspace_label: 'repo' }),
      row('b', { dir: '/two/repo', workspace_id: 'opaque-1', workspace_label: 'repo' }),
      row('c', { dir: '/one/repo', workspace_id: 'opaque-2', workspace_label: 'repo' }),
      row('child', { parent_id: 'a', dir: '/different/native/cwd', workspace_id: 'opaque-1', origin: 'native', execution_kind: 'native' }),
    ];
    const groups = groupWorkspaces(models);
    expect(groups.map((group) => group.id)).toEqual(['opaque-1', 'opaque-2']);
    expect(groups[0]!.residents.map((resident) => resident.id)).toEqual(['a', 'b']);
    expect(groups[1]!.residents.map((resident) => resident.id)).toEqual(['c']);
    expect(groups[0]!.label).toBe('repo');
  });

  it('counts non-stopped top-level rows green, spawned descendants yellow, and stopped top-level rows red', () => {
    const models = [
      row('running', { state: 'running' }),
      row('unreachable', { state: 'unreachable' }),
      row('stopped', { state: 'stopped' }),
      row('child-stopped', { id: 'child-stopped', state: 'stopped', parent_id: 'running', dir: '/elsewhere' }),
      row('grandchild-running', { id: 'grandchild-running', state: 'running', parent_id: 'child-stopped', dir: '/third/place', execution_kind: 'native', origin: 'native' }),
    ];
    const workspace = groupWorkspaces(models)[0]!;
    expect(workspace.counts).toEqual({ residents: 2, spawned: 1, stopped: 1 });
    expect(workspace.totalTopLevel).toBe(3);
  });

  it('counts only explicitly spawned or native descendants once while preserving ancestry access', () => {
    const models = [
      row('root'),
      row('spawned-direct', {
        parent_id: 'root', origin: 'tunel-spawned', execution_kind: 'independent',
      }),
      row('native-direct', {
        parent_id: 'root', origin: 'native', execution_kind: 'native',
      }),
      row('spawned-grandchild', {
        parent_id: 'native-direct', origin: 'tunel-spawned', execution_kind: 'independent',
      }),
      row('operator-child', { parent_id: 'root', origin: 'operator' }),
      row('unknown-child', { parent_id: 'root', origin: 'future-origin' }),
      // Legacy parser fallback is `operator`; parent_id alone does not make it spawned.
      row('fallback-child', { parent_id: 'root', origin: 'operator' }),
    ];

    expect(descendants(models, 'root').map((entry) => entry.id)).toEqual([
      'spawned-direct', 'native-direct', 'operator-child', 'unknown-child',
      'fallback-child', 'spawned-grandchild',
    ]);
    expect(groupWorkspaces(models)[0]!.counts).toEqual({ residents: 1, spawned: 3, stopped: 0 });
  });

  // Operator, after finished sub-agents left the map: "Was the intention to
  // remove the 'Spawned' count in the landing page? I think that should be
  // fixed". Finished children are hidden from the map but still counted by
  // the server on their parent row, so the landing still counts them.
  it('counts finished sub-agents hidden from the map on the resident and on a visible child', () => {
    const models = [
      row('root', { finished_children: 5, failed_children: 1 }),
      row('live', {
        parent_id: 'root', origin: 'native', execution_kind: 'native', finished_children: 2,
      }),
      row('quiet', { finished_children: 4 }),
    ];
    expect(groupWorkspaces(models)[0]!.counts).toEqual({ residents: 2, spawned: 12, stopped: 0 });
  });

  it('returns immediate children separately from all descendants despite differing directories', () => {
    const models = [
      row('owner'), row('child-a', { id: 'child-a', parent_id: 'owner', dir: '/child/a' }),
      row('child-b', { id: 'child-b', parent_id: 'owner', dir: '/child/b' }),
      row('grandchild', { id: 'grandchild', parent_id: 'child-a', dir: '/elsewhere' }),
    ];
    expect(directChildren(models, 'owner').map((entry) => entry.id)).toEqual(['child-a', 'child-b']);
    expect(descendants(models, 'owner').map((entry) => entry.id)).toEqual(['child-a', 'child-b', 'grandchild']);
    expect(descendants(models, 'child-b')).toEqual([]);
  });

  it('routes one extant top-level resident directly and any more inline, never to a chooser', () => {
    const one = groupWorkspaces([row('only', { state: 'stopped' })])[0]!;
    expect(workspaceRoute(one)).toEqual({ kind: 'direct', modelId: 'only' });

    const two = groupWorkspaces([
      row('first'), row('second', { id: 'second', state: 'stopped' }),
    ])[0]!;
    expect(workspaceRoute(two)).toEqual({ kind: 'inline', modelIds: ['first', 'second'] });

    const three = groupWorkspaces([
      row('first'), row('second', { id: 'second' }), row('third', { id: 'third', state: 'stopped' }),
    ])[0]!;
    expect(workspaceRoute(three)).toEqual({ kind: 'inline', modelIds: ['first', 'second', 'third'] });
  });

  it('does not synthesize Settings as a workspace or disturb the Settings route', () => {
    const settings = openSettings(initialNavigation).state;
    const groups = groupWorkspaces([row('resident')]);
    expect(groups.map((group) => group.id)).toEqual(['ws-a']);
    expect(settings.settings).toBe(true);
    expect(settings.openModel).toBeNull();
  });
});

describe('native control policy', () => {
  const terminal = ['completed', 'cancelled', 'failed'] as const;

  it.each(['discovered', ...terminal] as const)(
    'does not offer native direct input while the harness state is %s',
    (state) => {
      const resident = row('native', {
        state, execution_kind: 'native', origin: 'native', native_state: state,
        native_generation: 4, native_capabilities: allNative,
      });

      expect(nativeControls(resident).directInput).toBe(false);
    },
  );

  it.each([
    ['discovered', false, 'enabled', false],
    ['running', true, 'enabled', false],
    ['cancelling', false, 'pending', false],
    ['completed', false, 'disabled', true],
    ['cancelled', false, 'disabled', true],
    ['failed', false, 'disabled', true],
    ['unknown', false, 'disabled', false],
    ['detached', false, 'disabled', true],
  ] as const)('maps %s with measured capabilities to the specified controls', (state, input, cancel, retire) => {
    const resident = row('native', {
      state, execution_kind: 'native', origin: 'native', native_state: state,
      native_generation: 4, execution_scope: 'owner-unit', native_capabilities: allNative,
    });
    expect(nativeControls(resident, false)).toMatchObject({
      directInput: input, cancellation: cancel, retire,
      contextUsage: ['discovered', 'running'].includes(state),
      modelSelection: state === 'running', compaction: state === 'running', fileRoot: true,
    });
  });

  it.each(['discovered', 'running', ...terminal, 'unknown', 'detached'] as const)(
    'keeps %s non-cancellable when cancellation was not measured',
    (state) => {
      const resident = row('native', {
        state, execution_kind: 'native', origin: 'native', native_state: state,
        native_generation: 4, native_capabilities: noNative,
      });
      expect(nativeControls(resident).cancellation).toBe('disabled');
    },
  );

  it('requires the current native generation before direct input or cancellation can be sent', () => {
    const resident = row('native', {
      state: 'running', execution_kind: 'native', origin: 'native', native_state: 'running',
      native_capabilities: allNative,
    });
    expect(nativeControls(resident)).toMatchObject({ directInput: false, cancellation: 'disabled' });
  });

  it('withholds terminal native retirement when any child remains', () => {
    const resident = row('native', {
      state: 'completed', execution_kind: 'native', origin: 'native', native_state: 'completed',
      native_generation: 4, native_capabilities: allNative,
    });
    expect(nativeControls(resident, true).retire).toBe(false);
  });

  it('requires explicit evidence that a terminal native resident has no descendants before retirement', () => {
    const resident = row('native', {
      state: 'completed', execution_kind: 'native', origin: 'native', native_state: 'completed',
      native_generation: 4, execution_scope: 'owner-unit', native_capabilities: allNative,
    });
    expect(nativeControls(resident).retire).toBe(false);
    expect(nativeControls(resident, false).retire).toBe(true);
    expect(nativeControls(resident, true).retire).toBe(false);
  });

  it('does not infer owner-unit file-root truth from remote ancestry', () => {
    const resident = row('remote', {
      state: 'running', execution_kind: 'native', origin: 'native', native_state: 'running',
      native_generation: 4, execution_scope: 'remote', native_capabilities: { ...allNative, file_root: false },
    });
    expect(nativeControls(resident).fileRoot).toBe(false);
  });
});

// Operator, verbatim: "I couldn't figure out which of the spawned sub-agents
// was the one you launched. The spawned agents should be ordered by recency
// because to identify them quickly." The quantity is the row's own measured
// `last_activity`, never display text or the order the map happened to arrive in.
describe('spawned children by recency', () => {
  it('orders immediate children newest first by last_activity with a deterministic tie-break', () => {
    const rows = [
      row('owner'),
      row('older', { parent_id: 'owner', origin: 'tunel-spawned', last_activity: 100, name: 'Zed' }),
      row('newest', { parent_id: 'owner', origin: 'tunel-spawned', last_activity: 300, name: 'Alpha' }),
      row('tie-b', { parent_id: 'owner', origin: 'native', execution_kind: 'native', last_activity: 200, name: 'Same' }),
      row('tie-a', { parent_id: 'owner', origin: 'native', execution_kind: 'native', last_activity: 200, name: 'Same' }),
      row('grandchild', { parent_id: 'newest', origin: 'tunel-spawned', last_activity: 900 }),
    ];
    expect(spawnedChildrenByRecency(rows, 'owner').map((child) => child.id))
      .toEqual(['newest', 'tie-a', 'tie-b', 'older']);
    // The input order is not consulted: the same rows reversed sort the same.
    expect(spawnedChildrenByRecency([...rows].reverse(), 'owner').map((child) => child.id))
      .toEqual(['newest', 'tie-a', 'tie-b', 'older']);
  });
});

// Operator, verbatim: "Can we add an indicator to the spawned sub-agents?
// (Small green or red circle to the left) to indicate which spawned agents
// are active?" Three answers, because the third is a different fact from the
// other two: green is measured active, red is measured over, and grey is
// "Tunel does not know" — never drawn red to look decided.
describe('spawned status', () => {
  const native = (state: string) => row('n', { origin: 'native', execution_kind: 'native', native_state: state, state: 'running' });
  it('reads a native child from its native state', () => {
    for (const state of ['discovered', 'running', 'cancelling']) expect(spawnedStatus(native(state))).toBe('active');
    for (const state of ['completed', 'cancelled', 'failed', 'detached']) expect(spawnedStatus(native(state))).toBe('inactive');
    for (const state of ['unknown', 'never-heard-of']) expect(spawnedStatus(native(state))).toBe('unknown');
    // The outer row state is `running` for a native row's whole life and
    // says nothing on its own.
    expect(spawnedStatus(row('n', { origin: 'native', execution_kind: 'native', state: 'running' }))).toBe('unknown');
  });
  it('reads an independent child from its lifecycle state', () => {
    for (const state of ['starting', 'running', 'handing-off']) expect(spawnedStatus(row('i', { state }))).toBe('active');
    for (const state of ['stopped', 'handed-off']) expect(spawnedStatus(row('i', { state }))).toBe('inactive');
    for (const state of ['unreachable', 'unknown', 'reconfiguring']) expect(spawnedStatus(row('i', { state }))).toBe('unknown');
  });
});

describe('descendant tree', () => {
  it('lists every descendant depth-first with its depth, so a nested list reads as a tree', () => {
    const rows = [
      row('root'),
      row('a', { parent_id: 'root' }),
      row('b', { parent_id: 'root' }),
      row('a-1', { parent_id: 'a' }),
      row('a-1-x', { parent_id: 'a-1' }),
      row('b-1', { parent_id: 'b' }),
      row('loop', { parent_id: 'loop' }),
    ];
    expect(descendantTree(rows, 'root').map(({ row: r, depth }) => `${r.id}@${depth}`))
      .toEqual(['a@1', 'a-1@2', 'a-1-x@3', 'b@1', 'b-1@2']);
    expect(descendantTree(rows, 'loop')).toEqual([]);
  });
});
