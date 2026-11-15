import { expect, test } from 'vitest';
import {
  PathMessageCache, noteMessage, nextCandidates, resolvedFor, performPathEffect,
  initialPathLinks, pathRequestAllowed, pathRequested, pathAnswered, pathUnsent,
  MAX_RESOLVE_CANDIDATES, MAX_RESOLVE_CANDIDATE_BYTES, type PathLinksState,
} from '../../src/model/path-links.js';
import { apply, initialState } from '../../src/model/app-model.js';
import type { ResolvePathsAnswer } from '../../src/frame-body.js';
import type { Effect, Transition } from '../../src/model/types.js';

/** The two halves wired the way the shell wires them: the request half is a
 *  value replaced by each transition, the drawn-message cache is written by
 *  the effects those transitions return. */
function paths() {
  const cache = new PathMessageCache();
  let state: PathLinksState = initialPathLinks;
  const perform = (t: Transition<PathLinksState>): void => {
    state = t.state;
    for (const effect of t.effects) performPathEffect(cache, effect as Parameters<typeof performPathEffect>[1]);
  };
  return {
    cache,
    note: (modelId: string, seq: number, candidates: readonly string[]) => noteMessage(cache, modelId, seq, candidates),
    resolved: (modelId: string, seq: number) => resolvedFor(cache, modelId, seq),
    next(modelId: string, nonce: string): { nonce: string; candidates: string[]; seqs: number[] } | null {
      if (!pathRequestAllowed(state, modelId, nonce)) return null;
      const batch = nextCandidates(cache, modelId);
      if (!batch) return null;
      state = pathRequested(state, modelId, nonce, batch.candidates, batch.messages);
      return { nonce, candidates: batch.candidates, seqs: [...batch.messages.keys()] };
    },
    answered: (nonce: string, answer: ResolvePathsAnswer) => perform(pathAnswered(state, nonce, answer)),
    timedOut: (nonce: string) => perform(pathUnsent(state, nonce)),
  };
}

test('one_request_outstanding_per_resident', () => {
  const s = paths();
  s.note('a', 10, ['README']);
  expect(s.next('a', 'first')).toEqual({ nonce: 'first', candidates: ['README'], seqs: [10] });
  s.note('a', 11, ['other.md']);
  expect(s.next('a', 'second')).toBeNull();
  s.note('b', 10, ['README']);
  expect(s.next('b', 'other-resident')).toEqual({
    nonce: 'other-resident', candidates: ['README'], seqs: [10],
  });
  s.answered('first', { nonce: 'first', results: [{ path: 'README' }] });
  expect(s.next('a', 'second')?.seqs).toEqual([11]);
});

test('queued_messages_are_batched_into_the_next_request', () => {
  const s = paths();
  s.note('a', 1, ['initial']);
  s.next('a', 'first');
  s.note('a', 2, ['shared', 'two']);
  s.note('a', 3, ['shared', 'three']);
  s.answered('first', { nonce: 'first', results: [null] });
  expect(s.next('a', 'batch')).toEqual({
    nonce: 'batch', candidates: ['shared', 'two', 'three'], seqs: [2, 3],
  });
  s.answered('batch', { nonce: 'batch', results: [{ path: 'shared' }, null, { path: 'dir/three' }] });
  expect([...s.resolved('a', 2)]).toEqual([['shared', 'shared']]);
  expect([...s.resolved('a', 3)]).toEqual([['shared', 'shared'], ['three', 'dir/three']]);
  s.note('a', 2, ['shared', 'two']);
  expect(s.next('a', 'no-repeat')).toBeNull();
});

test('busy_stores_nothing_and_asks_again', () => {
  const s = paths();
  s.note('a', 5, ['README']);
  s.next('a', 'busy');
  s.answered('busy', { nonce: 'busy', busy: true });
  expect([...s.resolved('a', 5)]).toEqual([]);
  expect(s.next('a', 'no-spin')).toBeNull();
  s.note('a', 5, ['README']);
  expect(s.next('a', 'retry')?.candidates).toEqual(['README']);
  s.answered('retry', { nonce: 'retry', results: [{ path: 'README' }] });
  expect(s.resolved('a', 5).get('README')).toBe('README');
});

test('a_late_answer_after_the_deadline_is_ignored', () => {
  const s = paths();
  s.note('a', 5, ['README']);
  s.next('a', 'expired');
  s.timedOut('expired');
  expect(s.next('a', 'no-spin')).toBeNull();
  s.note('a', 5, ['README']);
  s.next('a', 'current');
  s.answered('expired', { nonce: 'expired', results: [{ path: 'stale/README' }] });
  expect([...s.resolved('a', 5)]).toEqual([]);
  expect(s.next('a', 'still-waiting')).toBeNull();
  s.answered('current', { nonce: 'current', results: [{ path: 'current/README' }] });
  expect(s.resolved('a', 5).get('README')).toBe('current/README');
});

test('answers_are_per_message', () => {
  const s = paths();
  s.note('a', 1, ['README']);
  s.next('a', 'old');
  s.answered('old', { nonce: 'old', results: [{ path: 'old/README' }] });
  s.note('a', 2, ['README']);
  expect([...s.resolved('a', 2)]).toEqual([]);
  expect(s.next('a', 'new')?.candidates).toEqual(['README']);
  s.answered('new', { nonce: 'new', results: [null] });
  expect(s.resolved('a', 1).get('README')).toBe('old/README');
  expect([...s.resolved('a', 2)]).toEqual([]);
  expect([...s.resolved('b', 1)]).toEqual([]);
});

test('wire_bounds_preserve_message_mapping_and_unsent_candidates', () => {
  const s = paths();
  const exact = 'é'.repeat(144) + 'a';
  const tooLong = 'é'.repeat(145);
  expect(new TextEncoder().encode(exact).length).toBe(MAX_RESOLVE_CANDIDATE_BYTES);
  const names = Array.from({ length: MAX_RESOLVE_CANDIDATES + 1 }, (_, i) => `file-${i}`);
  s.note('a', 7, [tooLong, exact, ...names, exact]);
  s.note('a', 8, [names[0]!, 'later']);
  const first = s.next('a', 'first')!;
  expect(first.candidates).toEqual([exact, ...names.slice(0, MAX_RESOLVE_CANDIDATES - 1)]);
  expect(first.seqs).toEqual([7, 8]);
  s.answered('first', { nonce: 'first', results: first.candidates.map((_, i) => ({ path: `dir/${i}` })) });
  expect(s.resolved('a', 7).get(exact)).toBe('dir/0');
  expect(s.resolved('a', 7).has(tooLong)).toBe(false);
  expect([...s.resolved('a', 8)]).toEqual([[names[0], 'dir/1']]);
  expect(s.next('a', 'remaining')).toEqual({
    nonce: 'remaining', candidates: [...names.slice(MAX_RESOLVE_CANDIDATES - 1), 'later'], seqs: [7, 8],
  });
  s.timedOut('remaining');
  expect(s.next('a', 'no-spin')).toBeNull();
  s.note('a', 7, [tooLong, exact, ...names, exact]);
  expect(s.next('a', 'retry')?.candidates).toEqual(names.slice(MAX_RESOLVE_CANDIDATES - 1));
});

test('a_malformed_positional_answer_never_partially_applies', () => {
  const s = paths();
  s.note('a', 1, ['one', 'two']);
  s.next('a', 'first');
  s.answered('first', { nonce: 'other', results: [{ path: 'wrong' }, null] });
  expect(s.next('a', 'blocked')).toBeNull();
  s.answered('first', { nonce: 'first', results: [{ path: 'one' }] });
  expect([...s.resolved('a', 1)]).toEqual([]);
  s.note('a', 1, ['one', 'two']);
  expect(s.next('a', 'retry')?.candidates).toEqual(['one', 'two']);
});

test('mutating_a_returned_batch_cannot_change_the_pending_wire_order', () => {
  const s = paths();
  s.note('a', 1, ['one', 'two']);
  s.note('a', 2, ['two']);
  const request = s.next('a', 'batch')!;
  // The connection copies this order when sending, before the caller changes
  // its returned array. Positional answers still describe the sent order.
  const wireOrder = [...request.candidates];
  request.candidates.reverse();
  s.answered('batch', {
    nonce: 'batch', results: wireOrder.map((candidate) => ({ path: `files/${candidate}` })),
  });
  expect([...s.resolved('a', 1)]).toEqual([['one', 'files/one'], ['two', 'files/two']]);
  expect([...s.resolved('a', 2)]).toEqual([['two', 'files/two']]);
});

test('the guard refuses an empty, oversized or reused nonce', () => {
  expect(pathRequestAllowed(initialPathLinks, 'a', '')).toBe(false);
  expect(pathRequestAllowed(initialPathLinks, 'a', 'x'.repeat(129))).toBe(false);
  expect(pathRequestAllowed(initialPathLinks, 'a', 'x'.repeat(128))).toBe(true);
  const s = pathRequested(initialPathLinks, 'a', 'n', ['README'], new Map([[1, ['README']]]));
  expect(pathRequestAllowed(s, 'b', 'n')).toBe(false);
  expect(pathRequestAllowed(s, 'b', 'm')).toBe(true);
  // A request the guard refuses is not recorded.
  expect(pathRequested(s, 'a', 'm', ['other'], new Map([[2, ['other']]]))).toBe(s);
});

// The model's own arms: a request recorded, its answer turned into the cache
// write, and a silence or an unsent request into the release of its messages.
test('apply records a path request and answers it with effects for the cache', () => {
  const messages = new Map([[3, ['README', 'x']]]);
  const asked = apply(initialState, { kind: 'path-request', modelId: 'm', nonce: 'n', candidates: ['README', 'x'], messages });
  expect(asked.effects).toEqual([]);
  expect(asked.state.pathLinks.pending.get('n')).toEqual({ modelId: 'm', candidates: ['README', 'x'], messages });
  const answered = apply(asked.state, {
    kind: 'resolve-paths', modelId: 'm', nonce: 'n', answer: { nonce: 'n', results: [{ path: 'docs/README' }, null] },
  });
  expect(answered.state.pathLinks.pending.size).toBe(0);
  expect(answered.effects).toEqual<Effect[]>([{
    kind: 'apply-path-results', modelId: 'm', messages,
    results: new Map([['README', 'docs/README'], ['x', null]]),
  }]);
  const stale = apply(answered.state, {
    kind: 'resolve-paths', modelId: 'm', nonce: 'n', answer: { nonce: 'n', results: [null, null] },
  });
  expect(stale.state).toBe(answered.state);
  expect(stale.effects).toEqual([]);
});

test('apply releases the messages of a request that went unanswered, came back busy or was never sent', () => {
  const messages = new Map([[3, ['README']], [4, ['README']]]);
  const asked = apply(initialState, { kind: 'path-request', modelId: 'm', nonce: 'n', candidates: ['README'], messages }).state;
  const release: Effect[] = [{ kind: 'release-path-messages', modelId: 'm', seqs: [3, 4] }];
  for (const event of [
    { kind: 'resolve-paths-unanswered', modelId: 'm', nonce: 'n' },
    { kind: 'resolve-paths', modelId: 'm', nonce: 'n', answer: { nonce: 'n', busy: true } },
    { kind: 'path-request-unsent', nonce: 'n' },
  ] as const) {
    const t = apply(asked, event);
    expect(t.state.pathLinks.pending.size, event.kind).toBe(0);
    expect(t.effects, event.kind).toEqual(release);
  }
});
