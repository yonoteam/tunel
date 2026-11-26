import type {
  ActivityRow, NativeControls, WorkspaceGroup, WorkspaceRoute,
} from './types.js';
import { nativeMeasuredActive, nativeTerminal, spawnedPresentation } from './lifecycle-facts.js';

/** The function preserves activity-map order. Derive ancestry from parent ids, never
 * a native child's cwd, which is metadata only. */
export function directChildren(rows: readonly ActivityRow[], parentId: string): ActivityRow[] {
  return rows.filter((row) => row.parent_id === parentId);
}

/** The function orders newest child activity first using `last_activity`, not display
 * text or activity-map arrival order. Break ties by name and id so rows
 * cannot exchange positions between publishes. */
export function spawnedChildrenByRecency(rows: readonly ActivityRow[], parentId: string): ActivityRow[] {
  return byRecency(directChildren(rows, parentId));
}

/** Sort a copy because Spawned callers may supply selected rows in any order. */
export function byRecency(rows: readonly ActivityRow[]): ActivityRow[] {
  return [...rows].sort((a, b) =>
    (b.last_activity - a.last_activity)
    || a.name.localeCompare(b.name)
    || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
}

/** Traverse breadth-first, tolerating cycles and duplicate ids in activity maps. */
export function descendants(rows: readonly ActivityRow[], parentId: string): ActivityRow[] {
  const byParent = new Map<string, ActivityRow[]>();
  for (const row of rows) {
    if (row.parent_id === undefined) continue;
    const children = byParent.get(row.parent_id) ?? [];
    children.push(row);
    byParent.set(row.parent_id, children);
  }

  const seen = new Set([parentId]);
  const found: ActivityRow[] = [];
  const queue = [parentId];
  for (let cursor = 0; cursor < queue.length; cursor += 1) {
    for (const child of byParent.get(queue[cursor]!) ?? []) {
      if (seen.has(child.id)) continue;
      seen.add(child.id);
      found.push(child);
      queue.push(child.id);
    }
  }
  return found;
}

/** Traverse depth-first with depth relative to `parentId`, visiting each child
 * before its descendants and next sibling. Tolerate cycles and duplicate ids
 * as in `descendants`. */
export function descendantTree(
  rows: readonly ActivityRow[], parentId: string,
): { row: ActivityRow; depth: number }[] {
  const byParent = new Map<string, ActivityRow[]>();
  for (const row of rows) {
    if (row.parent_id === undefined) continue;
    const children = byParent.get(row.parent_id) ?? [];
    children.push(row);
    byParent.set(row.parent_id, children);
  }
  const seen = new Set([parentId]);
  const out: { row: ActivityRow; depth: number }[] = [];
  const walk = (id: string, depth: number) => {
    for (const child of byParent.get(id) ?? []) {
      if (seen.has(child.id)) continue;
      seen.add(child.id);
      out.push({ row: child, depth });
      walk(child.id, depth + 1);
    }
  };
  walk(parentId, 1);
  return out;
}

/** Green means measured active and red means measured terminal. Unknown
 * states or missing native lifecycle evidence stay neutral rather than
 * asserting termination. Native status never uses the outer `state`. */
export type SpawnedStatus = 'active' | 'inactive' | 'unknown';

export function spawnedStatus(row: ActivityRow): SpawnedStatus {
  return spawnedPresentation(row.execution_kind, row.state, row.native_state);
}

/** Group top-level residents by opaque server workspace ids. Labels and paths
 * are presentation data, never identity. Descendants follow parent links even
 * when their own workspace metadata differs. */
export function groupWorkspaces(rows: readonly ActivityRow[]): WorkspaceGroup[] {
  const roots = rows.filter((row) => row.parent_id === undefined);
  const grouped = new Map<string, ActivityRow[]>();
  for (const row of roots) {
    const residents = grouped.get(row.workspace_id) ?? [];
    residents.push(row);
    grouped.set(row.workspace_id, residents);
  }

  return [...grouped.entries()].map(([id, residents]) => {
    const childIds = new Set<string>();
    // Finished children are absent from the map but counted by their parent's
    // `finished_children`. Include them with visible children. Descendants of
    // those finished children appear only in later listings and are not counted here.
    let finished = 0;
    for (const resident of residents) {
      finished += resident.finished_children ?? 0;
      for (const child of descendants(rows, resident.id)) {
        finished += child.finished_children ?? 0;
        // Include found Claude Code processes because the Spawned pane lists them.
        if (child.origin === 'tunel-spawned' || child.origin === 'native' || child.origin === 'found') {
          childIds.add(child.id);
        }
      }
    }
    return {
      id,
      label: residents[0]?.workspace_label ?? id,
      residents,
      counts: {
        residents: residents.filter((resident) => resident.state !== 'stopped').length,
        spawned: childIds.size + finished,
        stopped: residents.filter((resident) => resident.state === 'stopped').length,
      },
      totalTopLevel: residents.length,
    };
  });
}

/** The route includes stopped top-level rows because they still require navigation.
 * A sole resident opens directly. Adding a third resident opened a separate
 * chooser even though two residents were inline, making the navigation
 * change unexpected. Keep multiple residents inline on the landing card at
 * any count, including the third. */
export function workspaceRoute(workspace: WorkspaceGroup): WorkspaceRoute {
  if (workspace.totalTopLevel === 1 && workspace.residents[0]) {
    return { kind: 'direct', modelId: workspace.residents[0].id };
  }
  return { kind: 'inline', modelIds: workspace.residents.map((resident) => resident.id) };
}

/** Project measured capabilities into offered controls. The control plane
 * still validates each signed request against current row, generation, and
 * adapter measurements. */
export function nativeControls(row: ActivityRow, hasDescendants?: boolean): NativeControls {
  const native = row.execution_kind === 'native';
  const state = row.native_state ?? row.state;
  const capabilities = row.native_capabilities;
  const hasGeneration = row.native_generation !== undefined;
  const routeMeasured = capabilities?.direct_input === true && hasGeneration;
  const cancellationMeasured = capabilities?.cooperative_cancel === true && hasGeneration;
  const directInput = native && routeMeasured && state === 'running';
  let cancellation: NativeControls['cancellation'] = 'disabled';
  if (native && cancellationMeasured) {
    if (state === 'cancelling') cancellation = 'pending';
    else if (nativeMeasuredActive(state)) cancellation = 'enabled';
  }
  const retire = native && nativeTerminal(state) && hasDescendants === false;
  const nativeActive = native && nativeMeasuredActive(state);
  return {
    directInput,
    cancellation,
    retire,
    contextUsage: nativeActive && capabilities.context_usage,
    modelSelection: native && state === 'running' && capabilities.model_selection,
    compaction: native && state === 'running' && capabilities.compaction,
    fileRoot: native && row.execution_scope === 'owner-unit' && capabilities.file_root,
  };
}

/** Open unidentified harness records read-only on
 * `native-unattributed/<owner>`. Prefix the synthetic conversation id with
 * a colon-containing string because real resident ids cannot contain colons. */
const UNIDENTIFIED_PREFIX = 'unidentified:';

export function unidentifiedChildId(ownerId: string): string {
  return `${UNIDENTIFIED_PREFIX}${ownerId}`;
}

export function unidentifiedOwnerOf(id: string): string | undefined {
  return id.startsWith(UNIDENTIFIED_PREFIX) ? id.slice(UNIDENTIFIED_PREFIX.length) : undefined;
}

export function conversationChannel(id: string): string {
  const owner = unidentifiedOwnerOf(id);
  return owner !== undefined ? `native-unattributed/${owner}` : `trace/${id}`;
}
