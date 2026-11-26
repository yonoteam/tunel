import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import {
  encodeClient, encodeHello, decodeServer, frameAffectsView, PROTO_V, type Frame,
} from '../src/wire.js';

const REPO = path.resolve(__dirname, '../..');
const constants = JSON.parse(readFileSync(path.join(REPO, 'crates/proto/tests/constants.json'), 'utf8'));

test('a greeting names the schema this client speaks, on both paths', () => {
  // Both greetings carry the schema version so the server rejects a stale
  // cached app before it sends an undecodable frame, even when pairing afresh.
  expect(JSON.parse(encodeHello('pair'))).toEqual({ op: 'pair', v: PROTO_V });
  expect(JSON.parse(encodeHello('resume'))).toEqual({ op: 'resume', v: PROTO_V });
});

test('this client speaks the same schema version the server does', () => {
  // Read the server's version from the file Rust generates
  // (`crates/proto/tests/constants.json`). Copying it into this test would add
  // another manually maintained number instead of checking the two implementations.
  expect(constants.proto_v).toBe(PROTO_V);
});

test('an error message is readable from the frozen shape alone', () => {
  // An out-of-date app can decode only this frozen error shape. The `message`
  // must include the complete refusal and both versions, since the client has
  // no other source for the server's version. Extra fields must not prevent decoding.
  const sentence = 'This app is out of date and the server will not talk to it. '
    + 'Force-close it and open it again to get the current version. '
    + 'server v2 · this app v1';
  const bytes = new TextEncoder().encode(JSON.stringify({ op: 'error', message: sentence, hint: 'later' }));
  const msg = decodeServer(bytes);
  expect(msg.op).toBe('error');
  expect(msg).toMatchObject({ message: sentence });
});

test('subscribe encodes to the exact server op JSON', () => {
  const bytes = encodeClient({ op: 'subscribe', channel: 'trace/m1', after_seq: 0, tail: 100 });
  expect(JSON.parse(new TextDecoder().decode(bytes))).toEqual({
    op: 'subscribe', channel: 'trace/m1', after_seq: 0, tail: 100,
  });
});

test('decodeServer parses a frame message', () => {
  const frame: Frame = {
    v: 1, channel: 'trace/m1', model_id: 'm1', seq: 3, ts: 10,
    type: 'trace', content_type: 'application/json', body: { n: 3 },
  };
  const msg = decodeServer(new TextEncoder().encode(JSON.stringify({ op: 'frame', frame })));
  expect(msg).toEqual({ op: 'frame', frame });
});

test('a heartbeat is not something the view has to redraw for', () => {
  const beat: Frame = {
    v: 1, channel: 'control', seq: 1, ts: 1,
    type: 'heartbeat', content_type: 'application/json', body: {},
  };
  // Connection state is reported separately through `heartbeat-ok` and
  // `heartbeat-lost`, so the liveness frame needs no view redraw.
  expect(frameAffectsView(beat)).toBe(false);
});

test('everything else a channel carries does affect the view', () => {
  const base = { v: 1, channel: 'control', seq: 1, ts: 1, content_type: 'application/json', body: {} };
  for (const type of ['models', 'listing', 'launch_ack', 'stop_ack', 'resident_exited']) {
    expect(frameAffectsView({ ...base, type } as Frame)).toBe(true);
  }
  expect(frameAffectsView({ ...base, channel: 'trace/m1', type: 'trace' } as Frame)).toBe(true);
});

test('a heartbeat on some other channel is not the liveness ping', () => {
  const odd: Frame = {
    v: 1, channel: 'trace/m1', seq: 1, ts: 1,
    type: 'heartbeat', content_type: 'application/json', body: {},
  };
  expect(frameAffectsView(odd)).toBe(true);
});

test('a read answer is not a record the view redraws for', () => {
  // File answers go directly to the requesting device. The connection event
  // updates the requesting screen's state. An extra app-wide redraw for each
  // page during rail scrubbing rebuilds the screen and clears a half-typed
  // path, which a redraw within the existing screen preserves.
  const base = { v: 1, channel: 'control', seq: 0, ts: 1, content_type: 'application/json', body: {} };
  expect(frameAffectsView({ ...base, type: 'file_listing' } as Frame)).toBe(false);
  expect(frameAffectsView({ ...base, type: 'file_window' } as Frame)).toBe(false);
});

test('an update-channel frame redraws — a new deploy card must not sit silently unrendered', () => {
  // Mutation: move the type exclusions ahead of the `frame.channel !== 'control'`
  // check in `frameAffectsView` and add `deploy_card`, `deploy_result` or
  // `deploy_fingerprint`. This test must fail: update-channel frames would
  // also be excluded, leaving the deploy card undisplayed.
  const base = { v: 1, channel: 'update', seq: 1, ts: 1, content_type: 'application/json', body: {} };
  for (const type of ['deploy_card', 'deploy_result', 'deploy_fingerprint']) {
    expect(frameAffectsView({ ...base, type } as Frame)).toBe(true);
  }
});

test("the exemption is the control channel's own answers, not the words", () => {
  const base = { v: 1, channel: 'trace/m1', seq: 3, ts: 1, content_type: 'application/json', body: {} };
  expect(frameAffectsView({ ...base, type: 'file_listing' } as Frame)).toBe(true);
  expect(frameAffectsView({ ...base, type: 'file_window' } as Frame)).toBe(true);
});
