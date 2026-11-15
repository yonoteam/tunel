/**
 * What the app remembers about a model switch.
 *
 * The rule under test is the one the design review said an implementer writes
 * wrong first: what makes the pending arrow clear is the *reported* model
 * changing, and the value it changes against is the one captured at the moment
 * of the tap. Nothing here can be got right by comparing what was asked for
 * against what comes back — on one harness those two strings are never equal.
 */
import { test, expect, describe } from 'vitest';
import { initialState, apply } from '../../src/model/app-model.js';
import { harnessModelEvent, initialLifecycle } from '../../src/model/lifecycle.js';
import { pendingHarnessModel } from '../../src/model/harness-model.js';
import type { ConnEvent } from '../../src/conn.js';
import type { AppState } from '../../src/model/types.js';

function ev(
  state: 'pending' | 'acknowledged' | 'unacknowledged',
  over: { result?: string; detail?: string } = {},
): Extract<ConnEvent, { kind: 'harness-model' }> {
  return { kind: 'harness-model', modelId: 'm1', nonce: 'n1', harnessModel: 'sonnet', state, ...over };
}

/** An activity map holding one Claude resident, reported as running `model`. */
function withRow(s: AppState, model?: string): AppState {
  return apply(s, {
    kind: 'frame',
    frame: {
      v: 2, channel: 'control', seq: 1, ts: 0, type: 'models', content_type: 'application/json',
      body: {
        models: [{
          id: 'm1', state: 'running', last_activity: 0,
          harness_models: ['opus', 'sonnet'],
          ...(model !== undefined ? { harness_model: model } : {}),
        }],
      },
    },
  }).state;
}

describe('remembering a switch', () => {
  test('the tap captures what the resident was reported to be running', () => {
    const s = apply(withRow(initialState, 'claude-opus-5'), ev('pending')).state;
    expect(s.lifecycle.harnessModelSwitches.get('m1')).toEqual({
      state: 'pending', nonce: 'n1', asked: 'sonnet', wasReported: 'claude-opus-5',
    });
  });

  test('the captured value survives the acknowledgement rather than being read again', () => {
    // By the time the ack lands the harness may already have moved. Re-reading
    // here would clear the arrow on the ack instead of on the change, which is
    // the same claim the phone is forbidden from making: that its tap worked.
    let s = apply(withRow(initialState, 'claude-opus-5'), ev('pending')).state;
    s = withRow(s, 'claude-sonnet-5');
    s = apply(s, ev('acknowledged', { result: 'accepted' })).state;
    expect(s.lifecycle.harnessModelSwitches.get('m1')?.wasReported).toBe('claude-opus-5');
  });

  test('the row answers first, and the Claude init capture is only a fallback', () => {
    // A resident whose shim predates the row field is the one case the capture
    // exists for — and it is what an absent row value looks like.
    let s = apply(withRow(initialState), {
      kind: 'frame',
      frame: {
        v: 2, channel: 'trace/m1', seq: 1, ts: 0, type: 'trace', content_type: 'application/json',
        body: { type: 'system', subtype: 'init', model: 'claude-haiku-5' },
      },
    }).state;
    s = apply(s, ev('pending')).state;
    expect(s.lifecycle.harnessModelSwitches.get('m1')?.wasReported).toBe('claude-haiku-5');
  });

  test('a second tap captures afresh rather than inheriting the first ask’s reading', () => {
    let s = apply(withRow(initialState, 'claude-opus-5'), ev('pending')).state;
    s = apply(withRow(s, 'claude-sonnet-5'), ev('pending')).state;
    expect(s.lifecycle.harnessModelSwitches.get('m1')?.wasReported).toBe('claude-sonnet-5');
  });

  test('the outcome and its sentence are kept as the server said them', () => {
    const s = harnessModelEvent(
      harnessModelEvent(initialLifecycle, ev('pending'), 'claude-opus-5'),
      ev('acknowledged', { result: 'refused', detail: 'That model is not one this session offers.' }),
      'claude-opus-5',
    );
    expect(s.harnessModelSwitches.get('m1')).toMatchObject({
      state: 'acknowledged', result: 'refused', detail: 'That model is not one this session offers.',
    });
  });
});

describe('and what it is for', () => {
  test('the arrow stands until the resident names something else', () => {
    let s = apply(withRow(initialState, 'claude-opus-5'), ev('pending')).state;
    s = apply(s, ev('acknowledged', { result: 'accepted' })).state;
    const sw = s.lifecycle.harnessModelSwitches.get('m1');
    expect(pendingHarnessModel(sw, 'claude-opus-5')).toBe('sonnet');
    expect(pendingHarnessModel(sw, 'claude-sonnet-5')).toBeNull();
  });
});
