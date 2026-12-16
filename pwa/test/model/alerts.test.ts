import { test, expect } from 'vitest';
import { initialAlerts, applyNotifyState, setNotify, pushResult, canReceiveAlerts } from '../../src/model/alerts.js';

test('the notify set is replaced wholesale, not merged', () => {
  const seeded = applyNotifyState(initialAlerts, { models: ['a', 'b'] }).state;
  const r = applyNotifyState(seeded, { models: ['b'] });
  expect([...r.state.notify]).toEqual(['b']);
});

test('enabling a bell with no push subscription asks for one', () => {
  const r = setNotify(initialAlerts, 'm1', true);
  expect(r.effects).toEqual([
    { kind: 'send-notify', modelId: 'm1', on: true },
    { kind: 'subscribe-push' },
  ]);
});

test('enabling a bell when push is already established does not ask again', () => {
  const s = pushResult(initialAlerts, true);
  expect(setNotify(s, 'm1', true).effects).toEqual([{ kind: 'send-notify', modelId: 'm1', on: true }]);
});

test('a fresh app is opted into nothing and has no push subscription', () => {
  expect([...initialAlerts.notify]).toEqual([]);
  expect(initialAlerts.push).toBe('unknown');
});

// Before setup has answered, nothing is known to be wrong. Saying alerts are off then
// is the message an operator saw on reopening with notifications allowed.
test('push not yet set up is a phone that can receive alerts', () => {
  expect(canReceiveAlerts(initialAlerts)).toBe(true);
  expect(canReceiveAlerts(pushResult(initialAlerts, true))).toBe(true);
  expect(canReceiveAlerts(pushResult(initialAlerts, false))).toBe(false);
});

test('enabling a bell after a failed setup asks again', () => {
  const failed = pushResult(initialAlerts, false);
  expect(setNotify(failed, 'm1', true).effects).toEqual([
    { kind: 'send-notify', modelId: 'm1', on: true },
    { kind: 'subscribe-push' },
  ]);
});

test('applying a first valid snapshot succeeds and reports no effect', () => {
  const r = applyNotifyState(initialAlerts, { models: ['m1'] });
  expect(r.ok).toBe(true);
  expect(r.effects).toEqual([]);
  expect([...r.state.notify]).toEqual(['m1']);
});

test('an invalid snapshot preserves the previous set by reference and reports why', () => {
  const seeded = applyNotifyState(initialAlerts, { models: ['m1'] }).state;
  const r = applyNotifyState(seeded, { models: [1, 2] });
  expect(r.ok).toBe(false);
  expect(r.state).toBe(seeded);
  expect(r.effects).toEqual([
    { kind: 'report-error', message: "this device’s alerts could not be read: models must be a list of session ids" },
  ]);
});

test('turning a bell off never asks for a subscription, even without one established', () => {
  const r = setNotify(initialAlerts, 'm1', false);
  expect(r.effects).toEqual([{ kind: 'send-notify', modelId: 'm1', on: false }]);
});

test('setNotify never moves the notify set itself; only applyNotifyState does', () => {
  const r = setNotify(initialAlerts, 'm1', true);
  expect(r.state).toBe(initialAlerts);
});

test('pushResult records a failed attempt as well as a successful one', () => {
  const established = pushResult(initialAlerts, true);
  expect(established.push).toBe('on');
  const failed = pushResult(established, false);
  expect(failed.push).toBe('failed');
});

test('pushResult leaves the notify set untouched', () => {
  const seeded = applyNotifyState(initialAlerts, { models: ['m1'] }).state;
  const r = pushResult(seeded, true);
  expect([...r.notify]).toEqual(['m1']);
});
