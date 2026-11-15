import { test, expect } from 'vitest';
import { initialApprovals, decided, send } from '../../src/model/approvals.js';

test('two cards on one session each keep their own outcome', () => {
  let s = decided(initialApprovals, { kind: 'approval', modelId: 'm1', requestId: 'r1',
    nonce: 'n1', state: 'acknowledged', result: 'resolved' } as never);
  s = decided(s, { kind: 'approval', modelId: 'm1', requestId: 'r2',
    nonce: 'n2', state: 'acknowledged', result: 'stale' } as never);
  expect(s.byModel.get('m1')?.get('r1')?.result).toBe('resolved');
  expect(s.byModel.get('m1')?.get('r2')?.result).toBe('stale');
});

test('sending records nothing optimistically', () => {
  const r = send(initialApprovals, 'm1', 'r1', { decision: 'allow' });
  expect(r.state.byModel.size).toBe(0);
  expect(r.effects).toEqual([{ kind: 'send-approval', modelId: 'm1', requestId: 'r1',
    decision: { decision: 'allow' } }]);
});
