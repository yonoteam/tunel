import type { ResolvePathsAnswer } from '../frame-body.js';
import type { Effect, Transition } from './types.js';

/** Mirrors the request bounds in `proto::payload`. */
export const MAX_RESOLVE_CANDIDATES = 32;
export const MAX_RESOLVE_CANDIDATE_BYTES = 289;
export const MAX_RESOLVE_NONCE_BYTES = 128;

// Path links have two jobs, held in two places.
//
// The requests in flight are model state (`AppState.pathLinks`): recorded by
// `path-request`, retired by their answer, their deadline or a send that never
// left, each through a pure transition below.
//
// The messages drawn so far, and what each has learned, are a cache the views
// write while they draw (`noteMessage`), because a render cannot dispatch into
// the model. It holds no request. The model changes it only through the two
// effects its transitions return, which `performPathEffect` carries out.

interface Message {
  readonly candidates: readonly string[];
  readonly checked: Set<string>;
  readonly resolved: Map<string, string>;
  queued: boolean;
}

export interface PathRequest {
  readonly modelId: string;
  readonly candidates: readonly string[];
  readonly messages: ReadonlyMap<number, readonly string[]>;
}

/** The path-link requests in flight, by nonce. */
export interface PathLinksState {
  readonly pending: ReadonlyMap<string, PathRequest>;
}

export const initialPathLinks: PathLinksState = { pending: new Map() };

/** The drawn messages, by resident and trace sequence. Written by the views
 *  while they draw and by the shell performing a path effect. */
export class PathMessageCache {
  readonly messages = new Map<string, Map<number, Message>>();
}

const bytes = (s: string): number => new TextEncoder().encode(s).length;

export function noteMessage(c: PathMessageCache, modelId: string, seq: number, candidates: readonly string[]): void {
  let messages = c.messages.get(modelId);
  if (!messages) { messages = new Map(); c.messages.set(modelId, messages); }
  let message = messages.get(seq);
  if (!message) {
    message = {
      // An over-bound source spelling cannot be carried on this protocol. It
      // must not invalidate the other candidates or be truncated into another
      // filename. Keep the original spelling as the map key for valid ones.
      candidates: [...new Set(candidates.filter((x) => bytes(x) <= MAX_RESOLVE_CANDIDATE_BYTES))],
      checked: new Set(), resolved: new Map(), queued: false,
    };
    messages.set(seq, message);
  }
  message.queued = true;
}

/** The next batch to ask about for `modelId`: every queued message's
 *  unchecked candidates, up to the wire's bound. Says nothing about whether a
 *  request may be sent now; that is `pathRequestAllowed`. */
export function nextCandidates(c: PathMessageCache, modelId: string): {
  candidates: string[]; messages: Map<number, string[]>;
} | null {
  const candidates = new Set<string>();
  const messages = new Map<number, string[]>();
  for (const [seq, message] of c.messages.get(modelId) ?? []) {
    if (!message.queued) continue;
    const selected: string[] = [];
    for (const candidate of message.candidates) {
      if (message.checked.has(candidate)) continue;
      if (!candidates.has(candidate) && candidates.size === MAX_RESOLVE_CANDIDATES) continue;
      candidates.add(candidate);
      selected.push(candidate);
    }
    if (selected.length) messages.set(seq, selected);
  }
  if (!candidates.size) return null;
  return { candidates: [...candidates], messages };
}

export function resolvedFor(c: PathMessageCache, modelId: string, seq: number): ReadonlyMap<string, string> {
  return c.messages.get(modelId)?.get(seq)?.resolved ?? new Map();
}

/** One request per resident at a time, under a nonce the wire can carry and
 *  that names no other request. */
export function pathRequestAllowed(s: PathLinksState, modelId: string, nonce: string): boolean {
  if (nonce === '' || bytes(nonce) > MAX_RESOLVE_NONCE_BYTES || s.pending.has(nonce)) return false;
  for (const p of s.pending.values()) if (p.modelId === modelId) return false;
  return true;
}

/** Records a request about to be sent. Copies what it is given, so a caller
 *  changing its arrays afterwards cannot change the order the answer is read
 *  in. A request the guard refuses is not recorded. */
export function pathRequested(
  s: PathLinksState, modelId: string, nonce: string,
  candidates: readonly string[], messages: ReadonlyMap<number, readonly string[]>,
): PathLinksState {
  if (!pathRequestAllowed(s, modelId, nonce) || candidates.length === 0) return s;
  const pending = new Map(s.pending);
  pending.set(nonce, {
    modelId, candidates: [...candidates],
    messages: new Map([...messages].map(([seq, list]) => [seq, [...list]])),
  });
  return { pending };
}

/** An answer settles its own request only. A busy answer, or one whose
 *  results do not line up with the candidates asked, decides nothing and
 *  releases the request as a silence would. */
export function pathAnswered(s: PathLinksState, nonce: string, answer: ResolvePathsAnswer): Transition<PathLinksState> {
  const p = s.pending.get(nonce);
  if (!p || answer.nonce !== nonce) return { state: s, effects: [] };
  if ('busy' in answer || answer.results.length !== p.candidates.length) return pathUnsent(s, nonce);
  const pending = new Map(s.pending);
  pending.delete(nonce);
  const results = new Map(p.candidates.map((c, i) => [c, answer.results[i]?.path ?? null]));
  return {
    state: { pending },
    effects: [{ kind: 'apply-path-results', modelId: p.modelId, messages: p.messages, results }],
  };
}

/** A silence, a busy answer or a send that never left retires the request
 *  without deciding any candidate. Its messages are eligible again only when
 *  they are next drawn and noted. */
export function pathUnsent(s: PathLinksState, nonce: string): Transition<PathLinksState> {
  const p = s.pending.get(nonce);
  if (!p) return { state: s, effects: [] };
  const pending = new Map(s.pending);
  pending.delete(nonce);
  return {
    state: { pending },
    effects: [{ kind: 'release-path-messages', modelId: p.modelId, seqs: [...p.messages.keys()] }],
  };
}

/** Carries out a path effect on the cache. */
export function performPathEffect(
  c: PathMessageCache,
  effect: Extract<Effect, { kind: 'apply-path-results' | 'release-path-messages' }>,
): void {
  const drawn = c.messages.get(effect.modelId);
  if (effect.kind === 'release-path-messages') {
    for (const seq of effect.seqs) {
      const message = drawn?.get(seq);
      if (message) message.queued = false;
    }
    return;
  }
  for (const [seq, candidates] of effect.messages) {
    const message = drawn?.get(seq);
    if (!message) continue;
    for (const candidate of candidates) {
      message.checked.add(candidate);
      const path = effect.results.get(candidate);
      if (path !== undefined && path !== null) message.resolved.set(candidate, path);
    }
  }
}
