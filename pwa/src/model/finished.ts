import type { FinishedChildrenAnswer } from '../frame-body.js';
import type { ActivityRow } from './types.js';

export type FinishedAsk =
  | { readonly kind: 'list'; readonly parentId: string; readonly topId: string; readonly after?: string }
  | { readonly kind: 'ids'; readonly topId: string; readonly ids: readonly string[] };

export type FinishedRequest =
  | { readonly kind: 'list'; readonly parentId: string; readonly topId: string; readonly after?: string }
  | { readonly kind: 'ids'; readonly topId: string; readonly ids: readonly string[] };

export interface FinishedWalk {
  readonly parentId: string;
  readonly topId: string;
  readonly phase: 'idle' | 'walking' | 'complete';
  readonly generation?: string;
  readonly rows: readonly ActivityRow[];
  readonly total?: number;
  readonly next?: string;
}

/** Authoritatively fetched rows and the correlation needed to replace them.
 * Time, nonces, transport and timers are deliberately absent: callers pass
 * their outcomes into these pure transitions. */
export interface FinishedState {
  readonly rows: ReadonlyMap<string, ActivityRow>;
  readonly topById: ReadonlyMap<string, string>;
  readonly generations: ReadonlyMap<string, string>;
  readonly walks: ReadonlyMap<string, FinishedWalk>;
  readonly requests: ReadonlyMap<string, FinishedRequest>;
  /** Rows retained only to keep an open route honest while an ids read runs. */
  readonly uncertain: ReadonlySet<string>;
  /** Retained route rows the server then answered `absent`, still saying
   * unknown. Kept outside `rows`, so no union, removal or eligibility reads
   * them; only an open conversation's presentation falls back to one, so a
   * child removed elsewhere is never drawn as a newly launched resident. */
  readonly gone: ReadonlyMap<string, ActivityRow>;
}

export const initialFinished: FinishedState = {
  rows: new Map(), topById: new Map(), generations: new Map(),
  walks: new Map(), requests: new Map(), uncertain: new Set(), gone: new Map(),
};

export interface FinishedChange {
  readonly state: FinishedState;
  readonly asks: readonly FinishedAsk[];
}

/** The one row collection every projection consumes. Current map rows keep
 * their order and always replace same-id fetched copies; fetched-only rows
 * follow in their stable insertion order. */
export function rowsUnion(
  mapRows: readonly ActivityRow[], fetched: FinishedState | ReadonlyMap<string, ActivityRow>,
): ActivityRow[] {
  const fetchedRows: ReadonlyMap<string, ActivityRow> = 'rows' in fetched ? fetched.rows : fetched;
  const mapIds = new Set(mapRows.map((row) => row.id));
  return [...mapRows, ...[...fetchedRows.values()].filter((row) => !mapIds.has(row.id))];
}

export function topLevelId(rows: readonly ActivityRow[], id: string): string | undefined {
  const byId = new Map(rows.map((row) => [row.id, row]));
  let current = byId.get(id);
  if (!current) return undefined;
  const seen = new Set<string>();
  while (current.parent_id !== undefined) {
    if (seen.has(current.id)) return undefined;
    seen.add(current.id);
    const parent = byId.get(current.parent_id);
    if (!parent) return undefined;
    current = parent;
  }
  return current.id;
}

function withoutTree(s: FinishedState, topId: string): FinishedState {
  const rows = new Map(s.rows);
  const topById = new Map(s.topById);
  const uncertain = new Set(s.uncertain);
  for (const [id, top] of s.topById) {
    if (top !== topId) continue;
    rows.delete(id);
    topById.delete(id);
    uncertain.delete(id);
  }
  const walks = new Map([...s.walks].filter(([, walk]) => walk.topId !== topId));
  const requests = new Map([...s.requests].filter(([, request]) => request.topId !== topId));
  return { ...s, rows, topById, uncertain, walks, requests };
}

export function startWalk(
  s: FinishedState, parentId: string, nonce: string, after?: string, explicitTopId?: string,
): FinishedState {
  if (nonce === '' || s.requests.has(nonce)) return s;
  const topId = explicitTopId ?? s.topById.get(parentId) ?? parentId;
  const previous = s.walks.get(parentId);
  const continuing = after !== undefined && previous?.next === after
    && previous.phase === 'walking';
  const walk: FinishedWalk = {
    parentId, topId, phase: 'walking',
    ...(continuing && previous.generation !== undefined ? { generation: previous.generation } : {}),
    rows: continuing ? previous.rows : [],
    ...(continuing && previous.total !== undefined ? { total: previous.total } : {}),
    ...(after !== undefined ? { next: after } : {}),
  };
  const walks = new Map(s.walks).set(parentId, walk);
  const requests = new Map([...s.requests].filter(([, request]) =>
    request.kind !== 'list' || request.parentId !== parentId));
  requests.set(nonce, { kind: 'list', parentId, topId, ...(after !== undefined ? { after } : {}) });
  return { ...s, walks, requests };
}

export function startIds(
  s: FinishedState, topId: string, ids: readonly string[], nonce: string,
): FinishedState {
  if (nonce === '' || ids.length === 0 || s.requests.has(nonce)) return s;
  const requests = new Map(s.requests);
  requests.set(nonce, { kind: 'ids', topId, ids: [...ids] });
  return { ...s, requests };
}

function setGeneration(s: FinishedState, topId: string, generation: string): FinishedState {
  const generations = new Map(s.generations).set(topId, generation);
  return { ...s, generations };
}

export function generationChanged(s: FinishedState, topId: string, generation: string): FinishedState {
  const previous = s.generations.get(topId);
  if (previous === generation) return s;
  if (previous === undefined) return setGeneration(s, topId, generation);
  return setGeneration(withoutTree(s, topId), topId, generation);
}

export function pageArrived(
  s: FinishedState, nonce: string, answer: FinishedChildrenAnswer,
): FinishedChange {
  const request = s.requests.get(nonce);
  if (!request || request.kind !== 'list' || !('rows' in answer) || answer.nonce !== nonce) {
    return { state: s, asks: [] };
  }
  const walk = s.walks.get(request.parentId);
  if (!walk) return { state: s, asks: [] };
  const currentGeneration = walk.generation ?? s.generations.get(request.topId);
  if (currentGeneration !== undefined && currentGeneration !== answer.finished_generation) {
    let state = setGeneration(withoutTree(s, request.topId), request.topId, answer.finished_generation);
    state = { ...state, walks: new Map(state.walks).set(request.parentId, {
      parentId: request.parentId, topId: request.topId, phase: 'idle', rows: [],
    }) };
    return { state, asks: [{ kind: 'list', parentId: request.parentId, topId: request.topId }] };
  }

  const accumulated = [...walk.rows, ...answer.rows];
  const requests = new Map(s.requests);
  requests.delete(nonce);
  const generations = new Map(s.generations).set(request.topId, answer.finished_generation);
  if (answer.next !== undefined) {
    const rows = new Map(s.rows);
    const topById = new Map(s.topById);
    const uncertain = new Set(s.uncertain);
    // A received page is immediately useful to the pane. It does not prove
    // any earlier child absent until the last page arrives at this generation.
    for (const row of answer.rows) {
      rows.set(row.id, row);
      topById.set(row.id, request.topId);
      uncertain.delete(row.id);
    }
    const walks = new Map(s.walks).set(request.parentId, {
      parentId: request.parentId, topId: request.topId, phase: 'walking',
      generation: answer.finished_generation, rows: accumulated,
      total: answer.total, next: answer.next,
    });
    return {
      state: { ...s, rows, topById, uncertain, requests, generations, walks },
      asks: [],
    };
  }

  const returned = new Set(accumulated.map((row) => row.id));
  const rows = new Map(s.rows);
  const topById = new Map(s.topById);
  const uncertain = new Set(s.uncertain);
  // Only completion at one generation establishes that a previously fetched
  // direct child is absent. Other descendants belong to their own walk.
  for (const [id, row] of rows) {
    if (topById.get(id) === request.topId && row.parent_id === request.parentId && !returned.has(id)) {
      rows.delete(id);
      topById.delete(id);
      uncertain.delete(id);
    }
  }
  for (const row of accumulated) {
    rows.set(row.id, row);
    topById.set(row.id, request.topId);
    uncertain.delete(row.id);
  }
  const walks = new Map(s.walks).set(request.parentId, {
    parentId: request.parentId, topId: request.topId, phase: 'complete',
    generation: answer.finished_generation, rows: accumulated, total: answer.total,
  });
  return { state: { ...s, rows, topById, uncertain, requests, generations, walks }, asks: [] };
}

export function rowsById(
  s: FinishedState, nonce: string, answer: FinishedChildrenAnswer,
): FinishedChange {
  const request = s.requests.get(nonce);
  if (!request || request.kind !== 'ids' || !('entries' in answer) || answer.nonce !== nonce
    || answer.entries.length !== request.ids.length
    || answer.entries.some((entry, index) => entry.id !== request.ids[index])) {
    return { state: s, asks: [] };
  }

  const retryTopById = s.topById;
  let base = s;
  const knownGeneration = s.generations.get(request.topId);
  if (knownGeneration !== undefined && knownGeneration !== answer.finished_generation) {
    base = withoutTree(s, request.topId);
  }
  const rows = new Map(base.rows);
  const topById = new Map(base.topById);
  const uncertain = new Set(base.uncertain);
  const retry = new Map<string, string[]>();
  const gone = new Map(base.gone);
  for (const entry of answer.entries) {
    if ('row' in entry) {
      rows.set(entry.id, entry.row);
      topById.set(entry.id, request.topId);
      uncertain.delete(entry.id);
      gone.delete(entry.id);
    } else if ('absent' in entry) {
      // Read from before any generation discard: that is the copy the open
      // route was showing.
      const last = s.rows.get(entry.id);
      if (last) gone.set(entry.id, asUnknown(last));
      rows.delete(entry.id);
      topById.delete(entry.id);
      uncertain.delete(entry.id);
    } else {
      const retryTop = retryTopById.get(entry.id) ?? request.topId;
      retry.set(retryTop, [...(retry.get(retryTop) ?? []), entry.id]);
    }
  }
  const requests = new Map(base.requests);
  requests.delete(nonce);
  const generations = new Map(base.generations).set(request.topId, answer.finished_generation);
  const state = { ...base, rows, topById, uncertain, requests, generations, gone };
  return {
    state,
    asks: [...retry].map(([topId, ids]) => ({ kind: 'ids' as const, topId, ids })),
  };
}

export function timedOut(s: FinishedState, nonce: string): FinishedState {
  const request = s.requests.get(nonce);
  if (!request) return s;
  const requests = new Map(s.requests);
  requests.delete(nonce);
  if (request.kind === 'ids') return { ...s, requests };
  const previous = s.walks.get(request.parentId);
  const walks = new Map(s.walks).set(request.parentId, {
    parentId: request.parentId, topId: request.topId, phase: 'idle', rows: previous?.rows ?? [],
    ...(previous?.generation !== undefined ? { generation: previous.generation } : {}),
    ...(previous?.total !== undefined ? { total: previous.total } : {}),
  });
  return { ...s, requests, walks };
}

export function linkLost(s: FinishedState): FinishedState {
  if (s.rows.size === 0 && s.requests.size === 0 && s.walks.size === 0) return s;
  return { ...s, rows: new Map(), topById: new Map(), uncertain: new Set(),
    requests: new Map(), walks: new Map() };
}

export function removed(
  s: FinishedState, ids: readonly string[], knownTopIds: readonly string[] = [],
): FinishedState {
  const tops = new Set([...knownTopIds,
    ...ids.map((id) => s.topById.get(id) ?? (s.generations.has(id) ? id : undefined))]
    .filter((id): id is string => id !== undefined));
  const rows = new Map(s.rows);
  const topById = new Map(s.topById);
  const uncertain = new Set(s.uncertain);
  for (const id of ids) {
    rows.delete(id);
    topById.delete(id);
    uncertain.delete(id);
  }
  const requests = new Map([...s.requests].filter(([, request]) => !tops.has(request.topId)));
  const walks = new Map([...s.walks].filter(([, walk]) => !tops.has(walk.topId)));
  return { ...s, rows, topById, uncertain, requests, walks };
}

export function topLevelGone(s: FinishedState, topId: string): FinishedState {
  const generations = new Map(s.generations);
  generations.delete(topId);
  return { ...withoutTree(s, topId), generations };
}

function asUnknown(row: ActivityRow): ActivityRow {
  return {
    ...row, state: 'unknown',
    ...(row.execution_kind === 'native' ? { native_state: 'unknown' } : {}),
  };
}

/** Keeps the last known route rows while their authoritative ids answer is in
 * flight. Their lifecycle is deliberately unknown; retained data is enough to
 * navigate and label the row, never enough to claim it is still running. */
export function retainUncertain(
  s: FinishedState, source: readonly ActivityRow[], ids: readonly string[], topId: string,
): FinishedState {
  const wanted = new Set(ids);
  const rows = new Map(s.rows);
  const topById = new Map(s.topById);
  const uncertain = new Set(s.uncertain);
  for (const row of source) {
    if (!wanted.has(row.id)) continue;
    rows.set(row.id, asUnknown(row));
    topById.set(row.id, topId);
    uncertain.add(row.id);
  }
  return { ...s, rows, topById, uncertain };
}
