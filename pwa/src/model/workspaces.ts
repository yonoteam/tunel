import type {
  ActivityRow, NativeControls, WorkspaceGroup, WorkspaceRoute,
} from './types.js';
import { nativeMeasuredActive, nativeTerminal, spawnedPresentation } from './lifecycle-facts.js';

/** Immediate children, in activity-map order. `dir` is deliberately not
 *  consulted: a native child's reported cwd is metadata, not ancestry. */
export function directChildren(rows: readonly ActivityRow[], parentId: string): ActivityRow[] {
  return rows.filter((row) => row.parent_id === parentId);
}

/** Immediate children for the Spawned list: newest activity first, so the
 *  child the operator just caused to exist is the one at the top. The quantity
 *  is the row's own `last_activity` — never display text and never the order
 *  the activity map happened to arrive in. Ties fall back to name and then id,
 *  so two children that last spoke in the same instant draw in one stable
 *  order rather than swapping places between publishes. */
export function spawnedChildrenByRecency(rows: readonly ActivityRow[], parentId: string): ActivityRow[] {
  return byRecency(directChildren(rows, parentId));
}

/** The same order applied to rows a caller has already selected — the pane
 *  draws whatever children it is handed, so it sorts them itself rather than
 *  trusting the order of its argument. Returns a copy. */
export function byRecency(rows: readonly ActivityRow[]): ActivityRow[] {
  return [...rows].sort((a, b) =>
    (b.last_activity - a.last_activity)
    || a.name.localeCompare(b.name)
    || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
}

/** All extant descendants in breadth-first order, robust to malformed cycles
 *  and duplicate ids in a newer server's activity map. */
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

/** Every descendant depth-first, each with its depth below `parentId`, in the
 *  order a nested list reads: a child, then everything under it, then the
 *  next child. Same cycle and duplicate tolerance as `descendants`. */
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

/** What the dot beside a spawned child means. Three answers, not two: green
 *  is measured active, red is measured over, and `unknown` is the honest
 *  third — a state this build does not know, or a native row whose harness
 *  has not said — drawn neutral rather than red, because red would be a
 *  claim nobody measured. A native row's outer `state` is never read here. */
export type SpawnedStatus = 'active' | 'inactive' | 'unknown';

export function spawnedStatus(row: ActivityRow): SpawnedStatus {
  return spawnedPresentation(row.execution_kind, row.state, row.native_state);
}

/** Groups only top-level residents by the server's opaque workspace key.
 *  Labels and directory paths are presentation data and never participate in
 *  identity. Descendants follow their parent chain even if their own workspace
 *  metadata differs. */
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
    // Finished sub-agents leave the map; the server still counts them on the
    // parent row (`finished_children`), and the landing counts them with the
    // live ones. A finished child's own finished children ride with it when
    // it is listed, so they are not in any map row and are not counted here.
    let finished = 0;
    for (const resident of residents) {
      finished += resident.finished_children ?? 0;
      for (const child of descendants(rows, resident.id)) {
        finished += child.finished_children ?? 0;
        // A found Claude Code is listed in its owner's Spawned pane, so it is
        // counted with what that pane lists.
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

/** Route density uses all extant top-level rows, including stopped ones:
 *  their workspace still exists and needs a route back into its resident.
 *  One resident is the card itself; any more are listed on the card, however
 *  many there are. A third resident used to fold the card into counts behind
 *  a separate chooser page, and the operator, verbatim: "it is not clear when
 *  that new page shows up (why wasn't it there when there were 2 residents?)
 *  ... It would have been better to add the third resident to the landing
 *  page." */
export function workspaceRoute(workspace: WorkspaceGroup): WorkspaceRoute {
  if (workspace.totalTopLevel === 1 && workspace.residents[0]) {
    return { kind: 'direct', modelId: workspace.residents[0].id };
  }
  return { kind: 'inline', modelIds: workspace.residents.map((resident) => resident.id) };
}

/** Pure client-side projection of measured native controls. This decides only
 *  whether a control may be offered; the control plane still fences every
 *  signed request against its current row, generation, and measured adapter. */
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

/** The Spawned pane's row for an owner's unidentified channel: records from
 *  its harness that no sub-agent could be keyed for. It opens like any child,
 *  read-only, on `native-unattributed/<owner>` rather than a trace of its own.
 *  The prefix cannot collide with a real id, which never contains a colon. */
const UNIDENTIFIED_PREFIX = 'unidentified:';

export function unidentifiedChildId(ownerId: string): string {
  return `${UNIDENTIFIED_PREFIX}${ownerId}`;
}

/** The owner an unidentified row belongs to, or nothing for any other id. */
export function unidentifiedOwnerOf(id: string): string | undefined {
  return id.startsWith(UNIDENTIFIED_PREFIX) ? id.slice(UNIDENTIFIED_PREFIX.length) : undefined;
}

/** The channel a conversation id is read from. */
export function conversationChannel(id: string): string {
  const owner = unidentifiedOwnerOf(id);
  return owner !== undefined ? `native-unattributed/${owner}` : `trace/${id}`;
}
