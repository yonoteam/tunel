import { test, expect } from 'vitest';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import {
  encodeClient, encodeHello, decodeServer, frameAffectsView, PROTO_V, type Frame,
} from '../src/wire.js';

const REPO = path.resolve(__dirname, '../..');

test('a greeting names the schema this client speaks, on both paths', () => {
  // Both, because the version gates pairing as well as resuming: a phone
  // pairing fresh from a stale cached bundle reaches the same refusal, and a
  // version sent on one path only would let it through to fail later on a
  // frame the server could not read.
  expect(JSON.parse(encodeHello('pair'))).toEqual({ op: 'pair', v: PROTO_V });
  expect(JSON.parse(encodeHello('resume'))).toEqual({ op: 'resume', v: PROTO_V });
});

test('this client speaks the same schema version the server does', () => {
  // The one assertion that can fail for the reason this whole round exists:
  // two hand-maintained numbers, in two languages, that must be equal. Read
  // from the Rust source rather than mirrored here, because a mirror is the
  // duplication rather than a check on it.
  const rust = readFileSync(path.join(REPO, 'crates/proto/src/frame.rs'), 'utf8');
  const m = /pub const PROTO_V: u16 = (\d+);/.exec(rust);
  expect(m, 'PROTO_V not found in crates/proto/src/frame.rs').not.toBeNull();
  expect(Number(m![1])).toBe(PROTO_V);
});

test('an error message is readable from the frozen shape alone', () => {
  // The refusal an out-of-date app is shown rides this message, and that app
  // knows nothing else about the wire. So `message` has to carry the whole
  // sentence — including both version numbers, which the client cannot supply
  // because it does not know the server's — and a server that adds fields
  // beside it must not make the sentence unreadable.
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
  // It says the link is alive and nothing else. The connection state is
  // surfaced separately, as heartbeat-ok / heartbeat-lost.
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
  // The rule is about the control channel's own ping, not the word.
  const odd: Frame = {
    v: 1, channel: 'trace/m1', seq: 1, ts: 1,
    type: 'heartbeat', content_type: 'application/json', body: {},
  };
  expect(frameAffectsView(odd)).toBe(true);
});

test('a read answer is not a record the view redraws for', () => {
  // Delivered to one device rather than published, and drawn by the one screen
  // that asked for it from the state the connection's own event produces. A
  // blanket redraw on top of that is a full re-render of the app for every
  // page of a rail scrub — on the screen whose whole purpose is redrawing
  // under a moving finger — and it is what takes a half-typed path out of the
  // path field, which survives a re-render of its own screen and not a rebuild
  // of the screen.
  const base = { v: 1, channel: 'control', seq: 0, ts: 1, content_type: 'application/json', body: {} };
  expect(frameAffectsView({ ...base, type: 'file_listing' } as Frame)).toBe(false);
  expect(frameAffectsView({ ...base, type: 'file_window' } as Frame)).toBe(false);
});

test('an update-channel frame redraws — a new deploy card must not sit silently unrendered', () => {
  // Mutation: add 'deploy_card' (or 'deploy_result' / 'deploy_fingerprint') to
  // the control-channel exclusion list in `frameAffectsView` — this fails,
  // because the exemption is stated as "channel !== 'control'" and a card the
  // operator has not been shown is the exact failure this property guards.
  const base = { v: 1, channel: 'update', seq: 1, ts: 1, content_type: 'application/json', body: {} };
  for (const type of ['deploy_card', 'deploy_result', 'deploy_fingerprint']) {
    expect(frameAffectsView({ ...base, type } as Frame)).toBe(true);
  }
});

test("the exemption is the control channel's own answers, not the words", () => {
  // Same rule the heartbeat exemption follows: a trace record that happened to
  // be named this way is a record, and the session screen redraws for it.
  const base = { v: 1, channel: 'trace/m1', seq: 3, ts: 1, content_type: 'application/json', body: {} };
  expect(frameAffectsView({ ...base, type: 'file_listing' } as Frame)).toBe(true);
  expect(frameAffectsView({ ...base, type: 'file_window' } as Frame)).toBe(true);
});
