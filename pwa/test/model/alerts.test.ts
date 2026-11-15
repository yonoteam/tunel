import { test, expect } from 'vitest';
import { initialAlerts, applyNotifyState, setNotify, pushResult } from '../../src/model/alerts.js';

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

// Every exported function gets at least one test of its own, beyond the
// three above — including ones that look like pass-throughs.

test('a fresh app is opted into nothing and has no push subscription', () => {
  expect([...initialAlerts.notify]).toEqual([]);
  expect(initialAlerts.pushed).toBe(false);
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
  expect(r.state).toBe(seeded); // same reference, not a copy
  expect(r.effects).toEqual([
    { kind: 'report-error', message: "this device's alerts could not be read: models must be a list of session ids" },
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
  expect(established.pushed).toBe(true);
  const failed = pushResult(established, false);
  expect(failed.pushed).toBe(false);
});

test('pushResult leaves the notify set untouched', () => {
  const seeded = applyNotifyState(initialAlerts, { models: ['m1'] }).state;
  const r = pushResult(seeded, true);
  expect([...r.notify]).toEqual(['m1']);
});
