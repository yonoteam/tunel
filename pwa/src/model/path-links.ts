import type { ResolvePathsAnswer } from '../frame-body.js';
import type { Effect, Transition } from './types.js';

/** Mirrors the request bounds in `proto::payload`. */
export const MAX_RESOLVE_CANDIDATES = 32;
export const MAX_RESOLVE_CANDIDATE_BYTES = 289;
export const MAX_RESOLVE_NONCE_BYTES = 128;

// Request state belongs to `AppState.pathLinks`. Pure transitions remove
// requests on an answer, deadline, or send failure.
//
// Views update the message cache through `noteMessage` during rendering, when
// dispatching model events is forbidden. The cache holds no requests. Model
// transitions change it through effects executed by `performPathEffect`.

interface Message {
  readonly candidates: readonly string[];
  readonly checked: Set<string>;
  readonly resolved: Map<string, string>;
  queued: boolean;
}

export interface PathRequest {
  readonly kind?: 'chat';
  readonly modelId: string;
  readonly candidates: readonly string[];
  readonly messages: ReadonlyMap<number, readonly string[]>;
}

/** A batch asked for the file open in the editor, rather than for drawn
 * chat messages. It shares the resident's one outstanding request. */
export interface FilePathRequest {
  readonly kind: 'file';
  readonly modelId: string;
  readonly path: string;
  readonly candidates: readonly string[];
}

/** Pending requests keyed by nonce. `fileQueue` holds the open file's
 * batches waiting for the resident's request slot, oldest first.
 * `fileAsked` holds, per file, every candidate queued, pending or answered,
 * so a screen drawn again does not ask twice. */
export interface PathLinksState {
  readonly pending: ReadonlyMap<string, PathRequest | FilePathRequest>;
  readonly fileQueue?: readonly FilePathRequest[];
  readonly fileAsked?: ReadonlyMap<string, ReadonlySet<string>>;
}

export const initialPathLinks: PathLinksState = { pending: new Map() };

/** Messages keyed by resident and trace sequence. Views write during rendering,
 * and the shell applies path effects. */
export class PathMessageCache {
  readonly messages = new Map<string, Map<number, Message>>();

  retain(modelId: string, sequences: Iterable<number>): void {
    const messages = this.messages.get(modelId);
    if (!messages) return;
    const retained = new Set(sequences);
    for (const seq of messages.keys()) {
      if (!retained.has(seq)) messages.delete(seq);
    }
    if (!messages.size) this.messages.delete(modelId);
  }
}

const bytes = (s: string): number => new TextEncoder().encode(s).length;

export function noteMessage(c: PathMessageCache, modelId: string, seq: number, candidates: readonly string[]): void {
  let messages = c.messages.get(modelId);
  if (!messages) { messages = new Map(); c.messages.set(modelId, messages); }
  let message = messages.get(seq);
  if (!message) {
    message = {
      // Drop oversized candidates independently. Truncation could name another
      // file, so valid candidates retain their original spelling as map keys.
      candidates: [...new Set(candidates.filter((x) => bytes(x) <= MAX_RESOLVE_CANDIDATE_BYTES))],
      checked: new Set(), resolved: new Map(), queued: false,
    };
    messages.set(seq, message);
  }
  message.queued = true;
}

/** Call
 * `pathRequestAllowed` separately to check whether sending is allowed. */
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

export function pathRequestAllowed(s: PathLinksState, modelId: string, nonce: string): boolean {
  if (nonce === '' || bytes(nonce) > MAX_RESOLVE_NONCE_BYTES || s.pending.has(nonce)) return false;
  for (const p of s.pending.values()) if (p.modelId === modelId) return false;
  return true;
}

/** Copy request arrays so caller mutations cannot change the candidate order
 * used to interpret the answer. */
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
  return { ...s, pending };
}

/* The open file's candidates go through the same scheduler as the chat's:
 * one request outstanding per resident, at most `MAX_RESOLVE_CANDIDATES`
 * in it. The shell asks `nextFileBatch` before the chat's cache, so the
 * file on screen is answered first. */

const fileKey = (modelId: string, path: string): string => `${modelId}\u0000${path}`;

/** Whether a pending request was asked for a file, so its answer goes to
 * `fileResolved` rather than to the chat's messages. */
export function isFileRequest(s: PathLinksState, nonce: string): boolean {
  return s.pending.get(nonce)?.kind === 'file';
}

/** Queue the open file's candidates not asked before, in batches the wire
 * takes. Oversized candidates are dropped, as the chat drops them. */
export function fileResolveWanted(
  s: PathLinksState, modelId: string, path: string, candidates: readonly string[],
): PathLinksState {
  const key = fileKey(modelId, path);
  const asked = s.fileAsked?.get(key) ?? new Set<string>();
  const fresh = [...new Set(candidates)].filter((c) => !asked.has(c) && bytes(c) <= MAX_RESOLVE_CANDIDATE_BYTES);
  if (fresh.length === 0) return s;
  const batches: FilePathRequest[] = [];
  for (let i = 0; i < fresh.length; i += MAX_RESOLVE_CANDIDATES) {
    batches.push({ kind: 'file', modelId, path, candidates: fresh.slice(i, i + MAX_RESOLVE_CANDIDATES) });
  }
  const fileAsked = new Map(s.fileAsked);
  fileAsked.set(key, new Set([...asked, ...fresh]));
  return { ...s, fileQueue: [...(s.fileQueue ?? []), ...batches], fileAsked };
}

export function nextFileBatch(s: PathLinksState, modelId: string): FilePathRequest | null {
  return s.fileQueue?.find((b) => b.modelId === modelId) ?? null;
}

/** The shell is sending the resident's oldest file batch under `nonce`. */
export function fileResolveAsked(s: PathLinksState, modelId: string, nonce: string): PathLinksState {
  const batch = nextFileBatch(s, modelId);
  if (!batch || !pathRequestAllowed(s, modelId, nonce)) return s;
  const pending = new Map(s.pending);
  pending.set(nonce, batch);
  return { ...s, pending, fileQueue: (s.fileQueue ?? []).filter((b) => b !== batch) };
}

/** A busy answer, or one of the wrong length,
 * puts the batch back at the head of the queue to be asked again. */
export function fileResolved(s: PathLinksState, nonce: string, answer: ResolvePathsAnswer): {
  state: PathLinksState;
  answered: { modelId: string; path: string; results: ReadonlyMap<string, string | null> } | null;
} {
  const p = s.pending.get(nonce);
  if (!p || p.kind !== 'file' || answer.nonce !== nonce) return { state: s, answered: null };
  if ('busy' in answer || answer.results.length !== p.candidates.length) {
    return { state: fileUnsent(s, nonce), answered: null };
  }
  const pending = new Map(s.pending);
  pending.delete(nonce);
  const results = new Map(p.candidates.map((c, i) => [c, answer.results[i]?.path ?? null]));
  return { state: { ...s, pending }, answered: { modelId: p.modelId, path: p.path, results } };
}

/** A file batch that got no answer, or could not be sent, is asked again. */
export function fileUnsent(s: PathLinksState, nonce: string): PathLinksState {
  const p = s.pending.get(nonce);
  if (!p || p.kind !== 'file') return s;
  const pending = new Map(s.pending);
  pending.delete(nonce);
  return { ...s, pending, fileQueue: [p, ...(s.fileQueue ?? [])] };
}

/** Busy or mismatched-length answers release the
 * request without marking candidates checked, as a deadline would. */
export function pathAnswered(s: PathLinksState, nonce: string, answer: ResolvePathsAnswer): Transition<PathLinksState> {
  const p = s.pending.get(nonce);
  if (!p || p.kind === 'file' || answer.nonce !== nonce) return { state: s, effects: [] };
  if ('busy' in answer || answer.results.length !== p.candidates.length) return pathUnsent(s, nonce);
  const pending = new Map(s.pending);
  pending.delete(nonce);
  const results = new Map(p.candidates.map((c, i) => [c, answer.results[i]?.path ?? null]));
  return {
    state: { ...s, pending },
    effects: [{ kind: 'apply-path-results', modelId: p.modelId, messages: p.messages, results }],
  };
}

/** Release unanswered, busy, or unsent requests without marking candidates
 * checked. Messages become eligible when the views next render and note them. */
export function pathUnsent(s: PathLinksState, nonce: string): Transition<PathLinksState> {
  const p = s.pending.get(nonce);
  if (!p || p.kind === 'file') return { state: s, effects: [] };
  const pending = new Map(s.pending);
  pending.delete(nonce);
  return {
    state: { ...s, pending },
    effects: [{ kind: 'release-path-messages', modelId: p.modelId, seqs: [...p.messages.keys()] }],
  };
}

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

/** A file is being opened afresh: ask its candidates again, since files
 * may have appeared, and drop the resident's queued batches for any other
 * file, whose answers would have nowhere to go. */
export function fileResolveForget(s: PathLinksState, modelId: string, path: string): PathLinksState {
  const key = fileKey(modelId, path);
  const queue = s.fileQueue ?? [];
  const fileQueue = queue.filter((b) => b.modelId !== modelId || b.path === path);
  if (!s.fileAsked?.has(key) && fileQueue.length === queue.length) return s;
  const fileAsked = new Map(s.fileAsked);
  fileAsked.delete(key);
  return { ...s, fileQueue, fileAsked };
}

/** The open file closed: its queued batches have nowhere to answer to, and
 * reopening it asks again. A batch already sent is answered and ignored. */
export function fileResolveClosed(s: PathLinksState, modelId: string, path: string): PathLinksState {
  return fileResolveForget({ ...s, fileQueue: (s.fileQueue ?? []).filter((b) => b.modelId !== modelId || b.path !== path) },
    modelId, path);
}
