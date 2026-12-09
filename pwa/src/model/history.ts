export const HISTORY_BATCH_ROWS = 100;
export const HISTORY_WINDOW_ROWS = 300;
export const HISTORY_RANGE_RECORDS = 100;

export type HistoryDirection = 'older' | 'newer';
export type HistoryAsk<C> = { direction: HistoryDirection; at: C };
export type HistoryReply<C, R> =
  | { kind: 'page'; records: readonly R[]; next: C }
  | { kind: 'edge'; records: readonly R[]; edge: 'floor' | 'newest' }
  | { kind: 'failed'; reason: 'unanswered' | 'refused' | 'nonadvancing' };

export interface HistorySource<C, R> {
  read(ask: HistoryAsk<C>, signal: AbortSignal): Promise<HistoryReply<C, R>>;
}

export interface HistoryRow {
  key: string;
  sources: readonly string[];
  logicalId?: string;
  record: string;
}

export function matchHistoryRows<R extends HistoryRow>(previous: readonly R[], next: readonly R[]): R[] {
  const identities = new Map<string, R>();
  const sources = new Map<string, R>();
  for (const row of previous) {
    identities.set(row.key, row);
    if (row.logicalId !== undefined) identities.set(row.logicalId, row);
    for (const source of row.sources) sources.set(source, row);
  }
  const claimed = new Set<string>();
  const nextKeys = new Set(next.map((row) => row.key));
  return next.map((row) => {
    const exact = identities.get(row.key);
    const logical = row.logicalId === undefined ? undefined : identities.get(row.logicalId);
    const existing = exact ?? [logical, ...row.sources.map((ref) => sources.get(ref))]
      .find((match) => match !== undefined && !claimed.has(match.key) && !nextKeys.has(match.key));
    if (existing === undefined || claimed.has(existing.key)) return row;
    claimed.add(existing.key);
    return existing.key === row.key ? row : { ...row, key: existing.key };
  });
}

export function historyBatch<R extends HistoryRow>(
  previous: readonly R[], projected: readonly R[], direction: HistoryDirection,
): { rows: R[]; surplus: R[]; added: number } {
  const held = new Set(previous.map((row) => row.key));
  const rows = matchHistoryRows(previous, projected);
  const added = rows.filter((row) => !held.has(row.key));
  const boundary = direction === 'older' ? added.at(-HISTORY_BATCH_ROWS) : added[HISTORY_BATCH_ROWS - 1];
  if (!boundary) return { rows, surplus: [], added: added.length };
  const at = rows.indexOf(boundary);
  let edge = direction === 'older' ? at : at + 1;
  if (direction === 'older') {
    while (edge > 0 && rows[edge - 1]?.record === boundary.record) edge--;
  } else {
    while (rows[edge]?.record === boundary.record) edge++;
  }
  const surplus = (direction === 'older' ? rows.slice(0, edge) : rows.slice(edge))
    .filter((row) => !held.has(row.key));
  const omitted = new Set(surplus.map((row) => row.key));
  return { rows: rows.filter((row) => !omitted.has(row.key)), surplus, added: added.length - surplus.length };
}

export function trimHistoryWindow<R extends HistoryRow>(
  rows: readonly R[], direction: HistoryDirection, protectedKeys: ReadonlySet<string>,
  limit = HISTORY_WINDOW_ROWS,
): R[] {
  if (rows.length <= limit) return [...rows];
  const protectedRecords = new Set(rows.filter((row) => protectedKeys.has(row.key)).map((row) => row.record));
  const entering = direction === 'older' ? rows[0] : rows.at(-1);
  if (entering) protectedRecords.add(entering.record);
  const groups = new Map<string, number>();
  for (const row of rows) groups.set(row.record, (groups.get(row.record) ?? 0) + 1);
  const eviction = [...groups.keys()];
  if (direction === 'older') eviction.reverse();
  let total = rows.length;
  const removed = new Set<string>();
  for (const record of eviction) {
    if (total <= limit) break;
    if (protectedRecords.has(record)) continue;
    removed.add(record);
    total -= groups.get(record)!;
  }
  return rows.filter((row) => !removed.has(row.record));
}

export interface HistoryGeometry {
  allowInitialFill?: boolean;
  viewport: number;
  height: number;
  drawnRows: number;
  first: number;
  last: number;
}

export function historyEdge(
  geometry: HistoryGeometry, intent: HistoryDirection | null, initialFill: boolean,
): HistoryDirection | null {
  const { viewport, height, drawnRows, first, last } = geometry;
  if (viewport <= 0) return null;
  if (initialFill && geometry.allowInitialFill !== false && height <= viewport) return 'older';
  if (!drawnRows || first < 0) return null;
  const third = Math.max(1, Math.floor(drawnRows / 3));
  if (intent === 'older' && first < third) return 'older';
  if (intent === 'newer' && last >= drawnRows - third) return 'newer';
  return null;
}

type HistoryDemand = { direction: HistoryDirection; failures: number; phase: 'read' | 'retry' | 'parked' };
export interface HistoryControl {
  demand: HistoryDemand | null;
  floor: boolean;
  newest: boolean;
}

export type HistoryControlEvent =
  | { kind: 'approach'; direction: HistoryDirection; rearm: boolean }
  | { kind: 'failed' }
  | { kind: 'retry-due' }
  | { kind: 'reject-window' }
  | { kind: 'cancel' };

export type HistoryControlEffect =
  | { kind: 'read'; direction: HistoryDirection }
  | { kind: 'schedule'; delay: number }
  | { kind: 'cancel' };

export function advanceHistory(
  state: HistoryControl, event: HistoryControlEvent,
): { state: HistoryControl; effects: HistoryControlEffect[] } {
  const demand = state.demand;
  switch (event.kind) {
    case 'approach': {
      if ((event.direction === 'older' ? state.floor : state.newest)
        || (demand !== null && (demand.phase !== 'parked' || !event.rearm))) break;
      return { state: { ...state, demand: { direction: event.direction, failures: 0, phase: 'read' } },
        effects: [{ kind: 'read', direction: event.direction }] };
    }
    case 'failed': {
      if (demand?.phase !== 'read') break;
      const delay = [5_000, 30_000][demand.failures];
      return { state: { ...state, demand: { ...demand, failures: demand.failures + 1,
        phase: delay === undefined ? 'parked' : 'retry' } },
      effects: delay === undefined ? [] : [{ kind: 'schedule', delay }] };
    }
    case 'retry-due':
      if (demand?.phase !== 'retry') break;
      return { state: { ...state, demand: { ...demand, phase: 'read' } },
        effects: [{ kind: 'read', direction: demand.direction }] };
    case 'reject-window':
      if (demand?.phase === 'read') return {
        state: { ...state, demand: { ...demand, phase: 'parked' } }, effects: [{ kind: 'cancel' }],
      };
      break;
    case 'cancel':
      if (demand) return { state: { ...state, demand: null }, effects: [{ kind: 'cancel' }] };
      break;
  }
  return { state, effects: [] };
}

export function historyStatus(state: HistoryControl): string | null {
  if (state.demand?.direction === 'older' && state.demand.phase !== 'parked') {
    return state.demand.phase === 'read' ? 'Loading earlier messages.'
      : 'Earlier messages could not be loaded. Trying again shortly.';
  }
  return state.floor ? 'Start of available history.' : null;
}
