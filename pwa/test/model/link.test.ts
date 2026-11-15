import { test, expect } from 'vitest';
import { initialLink, status, heartbeatLost, heartbeatOk } from '../../src/model/link.js';

test('a lost heartbeat says the kill switch may be down, not that the link is fine', () => {
  const r = heartbeatLost(initialLink);
  expect(r.state.connState).toBe('kill switch may be down');
  expect(r.effects).toEqual([]);
});

test('a heartbeat returning restores the live word', () => {
  const r = heartbeatOk(heartbeatLost(initialLink).state);
  expect(r.state.connState).toBe('live');
});

test('a status event carries its own word through', () => {
  expect(status(initialLink, 'reconnecting').state.connState).toBe('reconnecting');
});

test('a transition does not mutate its argument', () => {
  const before = initialLink;
  heartbeatLost(before);
  expect(before.connState).toBe('connecting');
});
