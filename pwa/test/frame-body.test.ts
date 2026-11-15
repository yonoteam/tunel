import { describe, it, expect } from 'vitest';
import {
  parseAck, parseApprovalAck, parseListing, parseActivity, parseNotifyState,
  parseHeartbeat, parseResidentExited, parseRefused, parseFileListing,
  parseFileWindow, parsePreviewReady, parseDeployCard, parseDeployResult,
  parseDeployFingerprint, parseCancelNativeAck, parseForgetManyAck, parserFor,
  parseDictationReady, parseDictationPartial, parseDictationFinal, parseDictationFailed,
  parseLaunchModelsAnswer,
  parseResolvePathsAnswer,
  parseFinishedChildrenAnswer,
} from '../src/frame-body.js';
import { rejoin, type Pieces } from '../src/conn-rejoin.js';
import type { Frame } from '../src/wire.js';

it('parses optional disk warnings and rejects malformed capacity without losing old-map compatibility', () => {
  const warning = { kind: 'disk', path: '/work', available_bytes: 15 * 1024 ** 3, total_bytes: 100 * 1024 ** 3, level: 'warning' };
  expect(parseActivity({ models: [], warnings: [warning] })).toEqual({ ok: true, value: { models: [], warnings: [warning] } });
  expect(parseActivity({ models: [] }).ok).toBe(true);
  expect(parseActivity({ models: [], warnings: [{ ...warning, total_bytes: 0 }] }).ok).toBe(false);
  expect(parseActivity({ models: [], warnings: [{ ...warning, available_bytes: -1 }] }).ok).toBe(false);
});

describe('dictation direct results', () => {
  it('reads the four shapes and tolerates additive fields', () => {
    expect(parseDictationReady({ model_id: 'm', request_id: 'r', token: 't', later: true }).ok).toBe(true);
    expect(parseDictationPartial({
      model_id: 'm', request_id: 'r', revision: 1, text: '', audio_through_ms: 0,
    }).ok).toBe(true);
    expect(parseDictationFinal({ model_id: 'm', request_id: 'r', revision: 2, text: 'x' }).ok).toBe(true);
    expect(parseDictationFailed({
      model_id: 'm', request_id: 'r', stage: 'final', reason: 'no_speech',
    }).ok).toBe(true);
  });

  it('refuses unsafe domains and unknown closed failure words', () => {
    expect(parseDictationPartial({
      model_id: 'm', request_id: 'r', revision: 0, text: 'x', audio_through_ms: 0,
    }).ok).toBe(false);
    expect(parseDictationPartial({
      model_id: 'm', request_id: 'r', revision: 1, text: 'x', audio_through_ms: -1,
    }).ok).toBe(false);
    expect(parseDictationFailed({
      model_id: 'm', request_id: 'r', stage: 'later', reason: 'backend-said-secret',
    }).ok).toBe(false);
  });
});

describe('parseListing', () => {
  it('accepts the shape the server actually sends', () => {
    const r = parseListing({
      path: '/home/op', parent: null, root: '/home/op', here_sessions: 0,
      entries: [{ name: 'a', sessions: 1, modified: 123 }],
    });
    expect(r.ok).toBe(true);
  });

  it('rejects entries that are not an array', () => {
    // `?? []` passes this through untouched: the default only fires on
    // undefined, so a string arrives downstream where an array is expected.
    expect(parseListing({ path: '/x', parent: null, entries: 'not an array' }).ok).toBe(false);
  });

  it('rejects an entry missing its session count', () => {
    // This is the one that renders "undefined sessions running" on the row.
    const r = parseListing({ path: '/x', parent: null, entries: [{ name: 'a', modified: 1 }] });
    expect(r.ok).toBe(false);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parseListing(null).ok).toBe(false);
    expect(parseListing('listing').ok).toBe(false);
  });

  it('omits root and here_sessions when the server predates them, rather than fabricating them', () => {
    const r = parseListing({ path: '/a', parent: null, entries: [] });
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.root).toBeUndefined();
      expect(r.value.here_sessions).toBeUndefined();
    }
  });

  it('rejects a parent that is present but not a string or null', () => {
    expect(parseListing({ path: '/x', parent: 7, entries: [] }).ok).toBe(false);
  });

  it('rejects a correlation token that is present but not a string', () => {
    // Nothing can be matched against it, and the browse it answers stays
    // outstanding — which is the honest outcome for a reply this app cannot
    // attribute to a folder.
    expect(parseListing({ path: '/x', parent: null, entries: [], nonce: 7 }).ok).toBe(false);
  });

  it('accepts a listing that carries no token, the way an older server sends one', () => {
    expect(parseListing({ path: '/x', parent: null, entries: [] }).ok).toBe(true);
  });

  it('carries a refusal error through untouched', () => {
    const r = parseListing({ path: '/x', parent: null, entries: [], error: 'outside the root' });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.error).toBe('outside the root');
  });
});

describe('parseActivity', () => {
  it('parse_model_row_keeps_counts_and_generation', () => {
    const r = parseActivity({ models: [
      { id: 'a', state: 'running', last_activity: 1, finished_children: 4, failed_children: 2, finished_generation: 'opaque' },
      { id: 'b', state: 'running', last_activity: 1, finished_children: 0, failed_children: 0, finished_generation: '' },
      { id: 'c', state: 'running', last_activity: 1 },
    ] });
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.value.models[0]).toMatchObject({ finished_children: 4, failed_children: 2, finishedGeneration: 'opaque' });
    expect(r.value.models[1]).toMatchObject({ finished_children: 0, failed_children: 0, finishedGeneration: '' });
    expect(r.value.models[2]).toMatchObject({ finished_children: 0, failed_children: 0 });
    expect(r.value.models[2]).not.toHaveProperty('finishedGeneration');
  });

  it('refuses malformed present finished metadata', () => {
    for (const field of ['finished_children', 'failed_children']) {
      for (const value of [null, '1', -1, 0.5, 2 ** 32, true]) {
        expect(parseActivity({ models: [{ id: 'a', state: 'running', last_activity: 1, [field]: value }] }).ok, `${field}: ${value}`).toBe(false);
      }
    }
    for (const finished_generation of [null, 3, false, []]) {
      expect(parseActivity({ models: [{ id: 'a', state: 'running', last_activity: 1, finished_generation }] }).ok).toBe(false);
    }
  });

  it('rejects a body with no models array', () => {
    // The live cast reads `.models` off whatever arrives. With no default,
    // this is the session list disappearing or throwing.
    expect(parseActivity({}).ok).toBe(false);
    expect(parseActivity(undefined).ok).toBe(false);
  });

  it('rejects a models array whose rows are not rows', () => {
    expect(parseActivity({ models: [{ id: 'a' }] }).ok).toBe(false);
  });

  it('accepts the shape the server actually sends', () => {
    const r = parseActivity({ models: [{ id: 'a', state: 'running', last_activity: 1 }] });
    expect(r.ok).toBe(true);
  });

  it('rejects a models value that is not an array at all', () => {
    expect(parseActivity({ models: 'nope' }).ok).toBe(false);
  });

  it('carries a stop in flight and its account through, and omits both when absent', () => {
    // The pill on the session list is drawn from these two, and the list is
    // the screen the kill switch is on: a field dropped at the parser is a
    // row that goes on saying `Running` through a kill the server already
    // accepted.
    const r = parseActivity({
      models: [
        { id: 'a', state: 'running', last_activity: 1, stopping: true,
          stopping_note: 'waiting for a child process to exit' },
        { id: 'b', state: 'running', last_activity: 1, stopping: false },
        { id: 'c', state: 'running', last_activity: 1 },
      ],
    });
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.value.models[0]!.stopping).toBe(true);
    expect(r.value.models[0]!.stopping_note).toBe('waiting for a child process to exit');
    expect(r.value.models[1]!.stopping).toBe(false);
    expect(r.value.models[1]!.stopping_note).toBeUndefined();
    // A server that predates the fields leaves both off, and absent must stay
    // absent rather than becoming a `false` this side invented.
    expect(r.value.models[2]!.stopping).toBeUndefined();
    expect(r.value.models[2]!.stopping_note).toBeUndefined();
  });

  it('refuses a stop mark of the wrong type rather than drawing whatever it is', () => {
    expect(parseActivity({
      models: [{ id: 'a', state: 'running', last_activity: 1, stopping: 'yes' }],
    }).ok).toBe(false);
    expect(parseActivity({
      models: [{ id: 'a', state: 'running', last_activity: 1, stopping: null }],
    }).ok).toBe(false);
    expect(parseActivity({
      models: [{ id: 'a', state: 'running', last_activity: 1, stopping_note: 7 }],
    }).ok).toBe(false);
  });

  it('carries a pending-approval count through, and omits it when absent', () => {
    const r = parseActivity({
      models: [
        { id: 'a', state: 'running', last_activity: 1, pending_approvals: 2 },
        { id: 'b', state: 'running', last_activity: 1 },
      ],
    });
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.models[0]!.pending_approvals).toBe(2);
      expect(r.value.models[1]!.pending_approvals).toBeUndefined();
    }
  });

  it('reads a row that names no harness as a Claude row', () => {
    // The server omits the field for its default, so the overwhelmingly
    // common row carries no `harness` key at all. Absent is not missing data
    // here, and there is no third state to fall into: every resident is one
    // harness or the other.
    const body = JSON.parse('{"models":[{"id":"a","state":"running","last_activity":1}]}');
    const r = parseActivity(body);
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.models[0]!.harness).toBe('claude-code');
  });

  it('reads a row that names codex as a Codex row', () => {
    // Without this the badge is drawn from a field nothing ever fills, and
    // reads "Claude" for every resident forever with every test still green.
    const body = JSON.parse('{"models":[{"id":"a","state":"running","last_activity":1,"harness":"codex"}]}');
    const r = parseActivity(body);
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.models[0]!.harness).toBe('codex');
  });

  it('rejects a harness that is present but not a string', () => {
    // The same rule every other optional field here is held to: absent is
    // fine, present-with-the-wrong-type is a server this app cannot read.
    const r = parseActivity({
      models: [{ id: 'a', state: 'running', last_activity: 1, harness: 7 }],
    });
    expect(r.ok).toBe(false);
  });

  it('keeps a row whose harness word this build has never heard of', () => {
    // A newer server naming a third harness must not cost the operator the
    // row: this map is the screen the kill switch is on, and a resident that
    // is missing from it cannot be stopped from the phone. It reads as the
    // default rather than disappearing.
    const r = parseActivity({
      models: [{ id: 'a', state: 'running', last_activity: 1, harness: 'gpt-5-cli' }],
    });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.models[0]!.harness).toBe('claude-code');
  });

  it('rejects a pending_approvals that is present but not a number', () => {
    const r = parseActivity({
      models: [{ id: 'a', state: 'running', last_activity: 1, pending_approvals: 'lots' }],
    });
    expect(r.ok).toBe(false);
  });

  it('preserves the typed workspace and native projection without exposing can_spawn', () => {
    const r = parseActivity({ models: [{
      id: 'native-01', state: 'running', last_activity: 12, dir: '/metadata/only',
      name: 'Review', workspace_id: 'workspace-01', workspace_label: 'repo',
      parent_id: 'owner-01', origin: 'native',
      capabilities: { coordinator: false, can_spawn: true },
      execution_kind: 'native', execution_owner_id: 'owner-01', authority_owner_id: 'owner-01',
      execution_scope: 'owner-unit', native_state: 'running', native_generation: 3,
      native_task_label: 'astra_pwa_correction',
      native_capabilities: {
        direct_input: true, cooperative_cancel: true, context_usage: false,
        model_selection: false, compaction: false, file_root: true,
      },
    }] });
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    const row = r.value.models[0]!;
    expect(row).toMatchObject({
      id: 'native-01', dir: '/metadata/only', name: 'Review',
      workspace_id: 'workspace-01', workspace_label: 'repo', parent_id: 'owner-01',
      origin: 'native', execution_kind: 'native', execution_owner_id: 'owner-01',
      authority_owner_id: 'owner-01', execution_scope: 'owner-unit', native_state: 'running',
      native_generation: 3, native_task_label: 'astra_pwa_correction',
      native_capabilities: {
        direct_input: true, cooperative_cancel: true, context_usage: false,
        model_selection: false, compaction: false, file_root: true,
      },
    });
    expect(row.capabilities).toEqual({ coordinator: false });
    expect('can_spawn' in row).toBe(false);
    expect('can_spawn' in row.capabilities).toBe(false);
  });

  it('gives a legacy row a per-resident fallback instead of grouping by its directory', () => {
    const r = parseActivity({ models: [
      { id: 'legacy-a', state: 'stopped', last_activity: 1, dir: '/shared/repo' },
      { id: 'legacy-b', state: 'stopped', last_activity: 2, dir: '/shared/repo' },
    ] });
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.value.models[0]).toMatchObject({
      id: 'legacy-a', name: 'legacy-a', origin: 'operator', execution_kind: 'independent',
      execution_owner_id: 'legacy-a', authority_owner_id: 'legacy-a',
      capabilities: { coordinator: false },
    });
    expect(r.value.models[0]!.workspace_id).not.toBe(r.value.models[1]!.workspace_id);
    expect(r.value.models[0]!.dir).toBe('/shared/repo');
  });

  it('rejects present workspace, ancestry, owner, and native-capability fields of the wrong type', () => {
    const base = { id: 'm1', state: 'running', last_activity: 1 };
    for (const bad of [
      { workspace_id: 2 }, { workspace_label: null }, { parent_id: 7 },
      { origin: 7 }, { execution_kind: 7 }, { execution_owner_id: false },
      { authority_owner_id: null }, { execution_scope: 7 }, { native_state: false },
      { native_generation: '3' }, { capabilities: [] },
      ...[null, 7, '', '/root/astra_pwa_correction', 'bad task', 'task\n', '..', 'x'.repeat(65)]
        .map((native_task_label) => ({ native_task_label })),
      { capabilities: { coordinator: 'yes' } }, { capabilities: { can_spawn: 1 } },
      { native_capabilities: [] }, { native_capabilities: { direct_input: 'yes' } },
    ]) {
      expect(parseActivity({ models: [{ ...base, ...bad }] }).ok, JSON.stringify(bad)).toBe(false);
    }
  });
});

describe('parseAck', () => {
  it('requires a nonce, since an ack without one matches nothing', () => {
    expect(parseAck({ result: 'stopped' }).ok).toBe(false);
  });

  it('accepts a bare nonce with no other fields', () => {
    expect(parseAck({ nonce: 'abc' }).ok).toBe(true);
  });

  it('rejects a body that is not an object', () => {
    expect(parseAck(null).ok).toBe(false);
    expect(parseAck('nonce').ok).toBe(false);
  });

  it('rejects a result that is present but not a string', () => {
    expect(parseAck({ nonce: 'abc', result: 5 }).ok).toBe(false);
  });

  // Found by mutating the check away and watching every test still pass. A
  // `chat_ack` is routed to the send it answers by `model_id`, so an ack
  // carrying one of some other type reaches the wrong session or none.
  it('rejects a session id that is present but not a string', () => {
    expect(parseAck({ nonce: 'abc', model_id: 7 }).ok).toBe(false);
  });
});

describe('parseNotifyState', () => {
  it('rejects a models list that is not strings', () => {
    expect(parseNotifyState({ models: [1, 2] }).ok).toBe(false);
  });

  it('defaults a missing models to empty, the same leniency `?? []` gave', () => {
    const r = parseNotifyState({});
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.models).toEqual([]);
  });

  it('rejects a models value that is not an array at all', () => {
    expect(parseNotifyState({ models: 'm1' }).ok).toBe(false);
  });
});

describe('parseApprovalAck', () => {
  it('accepts the shape the control plane actually sends', () => {
    const r = parseApprovalAck({ model_id: 'm1', request_id: 'r1', nonce: 'n1', result: 'resolved' });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.request_id).toBe('r1');
  });

  // A phone can hold several cards for one session at once, so an ack that
  // does not name its request cannot be routed to a card at all — the same
  // reason the shared parser refuses an ack with no nonce.
  it('rejects an ack that does not say which request it answers', () => {
    expect(parseApprovalAck({ model_id: 'm1', nonce: 'n1', result: 'resolved' }).ok).toBe(false);
    expect(parseApprovalAck({ model_id: 'm1', request_id: 7, nonce: 'n1' }).ok).toBe(false);
    expect(parseApprovalAck({ model_id: 'm1', request_id: '', nonce: 'n1' }).ok).toBe(false);
  });

  it('still refuses what the shared ack parser refuses', () => {
    expect(parseApprovalAck({ request_id: 'r1', result: 'resolved' }).ok).toBe(false);
    expect(parseApprovalAck({ request_id: 'r1', nonce: 'n1', result: 7 }).ok).toBe(false);
    expect(parseApprovalAck(null).ok).toBe(false);
  });
});

describe('native cancellation and bulk removal acknowledgements', () => {
  it('keeps the native generation on its correlated open-result acknowledgement', () => {
    const r = parseCancelNativeAck({
      nonce: 'n1', model_id: 'native-1', native_generation: 4, result: 'cancelled',
      future_field: 'additive',
    });
    expect(r).toEqual({
      ok: true,
      value: { nonce: 'n1', model_id: 'native-1', native_generation: 4, result: 'cancelled' },
    });
  });

  it('requires a complete cancellation correlation and generation', () => {
    expect(parseCancelNativeAck({ model_id: 'native-1', native_generation: 4, result: 'cancelled' }).ok).toBe(false);
    expect(parseCancelNativeAck({ nonce: 'n1', native_generation: 4, result: 'cancelled' }).ok).toBe(false);
    expect(parseCancelNativeAck({ nonce: 'n1', model_id: 'native-1', result: 'cancelled' }).ok).toBe(false);
    for (const native_generation of [-1, 1.5, '4', null]) {
      expect(parseCancelNativeAck({
        nonce: 'n1', model_id: 'native-1', native_generation, result: 'cancelled',
      }).ok).toBe(false);
    }
    expect(parseCancelNativeAck({
      nonce: 'n1', model_id: 'native-1', native_generation: 4, result: 7,
    }).ok).toBe(false);
  });

  it('preserves one nonce and ordered per-resident open outcomes', () => {
    const r = parseForgetManyAck({
      nonce: 'bulk-1', results: [
        { model_id: 'a', result: 'forgotten' },
        { model_id: 'b', result: 'running' },
        { model_id: 'c', result: 'future-result' },
      ],
      future_field: true,
    });
    expect(r).toEqual({
      ok: true,
      value: { nonce: 'bulk-1', results: [
        { model_id: 'a', result: 'forgotten' },
        { model_id: 'b', result: 'running' },
        { model_id: 'c', result: 'future-result' },
      ] },
    });
  });

  it('rejects missing correlations and malformed per-id entries, including present wrong types', () => {
    expect(parseForgetManyAck({ results: [] }).ok).toBe(false);
    expect(parseForgetManyAck({ nonce: 'bulk-1' }).ok).toBe(false);
    expect(parseForgetManyAck({ nonce: 'bulk-1', results: {} }).ok).toBe(false);
    for (const results of [
      [null], [{}], [{ model_id: 7, result: 'forgotten' }],
      [{ model_id: 'a' }], [{ model_id: 'a', result: 7 }],
    ]) {
      expect(parseForgetManyAck({ nonce: 'bulk-1', results }).ok).toBe(false);
    }
  });
});

describe('parseHeartbeat', () => {
  // The kill-switch warning is drawn from heartbeats arriving, not from
  // anything inside one. A parser that refused a heartbeat would take the
  // warning down while the link was healthy — nothing on screen would change,
  // which is the failure shape this codebase fears most — so every one of
  // these is a body that must still count as a beat.
  it('never refuses a heartbeat, whatever shape its body arrives in', () => {
    expect(parseHeartbeat({ t: 1 }).ok).toBe(true);
    expect(parseHeartbeat({}).ok).toBe(true);
    expect(parseHeartbeat({ t: 'soon' }).ok).toBe(true);
    expect(parseHeartbeat({ t: null }).ok).toBe(true);
    expect(parseHeartbeat(null).ok).toBe(true);
    expect(parseHeartbeat('beat').ok).toBe(true);
    expect(parseHeartbeat(undefined).ok).toBe(true);
  });

  it('offers the beat time when it is readable and nothing when it is not', () => {
    const good = parseHeartbeat({ t: 1723_000_000_000 });
    expect(good.ok && good.value.t).toBe(1723_000_000_000);
    const bad = parseHeartbeat({ t: 'soon' });
    expect(bad.ok && bad.value.t).toBeUndefined();
    const absent = parseHeartbeat({});
    expect(absent.ok && absent.value.t).toBeUndefined();
  });
});

describe('parseResidentExited', () => {
  it('accepts the shape the control plane actually sends', () => {
    const clean = parseResidentExited({ model_id: 'm1', code: 0 });
    expect(clean.ok).toBe(true);
    if (clean.ok) expect(clean.value.code).toBe(0);
    // A connection that ended without an exit code being read: the frame is
    // published with `code` null rather than omitted.
    const unread = parseResidentExited({ model_id: 'm1', code: null });
    expect(unread.ok).toBe(true);
    if (unread.ok) expect(unread.value.code).toBeNull();
  });

  it('rejects a session id that is present but not a string', () => {
    expect(parseResidentExited({ model_id: 7, code: 0 }).ok).toBe(false);
  });

  it('rejects an exit code that is present and is neither a number nor null', () => {
    expect(parseResidentExited({ model_id: 'm1', code: 'killed' }).ok).toBe(false);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parseResidentExited(null).ok).toBe(false);
    expect(parseResidentExited('exited').ok).toBe(false);
  });

  it('tolerates a field this app has never seen, so the record can grow one', () => {
    expect(parseResidentExited({ model_id: 'm1', code: 0, signal: 'SIGKILL' }).ok).toBe(true);
  });
});

describe('parseRefused', () => {
  it('accepts the two words the refusal record carries', () => {
    const r = parseRefused({ command: 'stop', because: 'missing_field' });
    expect(r.ok).toBe(true);
    if (r.ok) expect([r.value.command, r.value.because]).toEqual(['stop', 'missing_field']);
  });

  // A refusal nobody is shown is the state the record exists to end, so one
  // that cannot say what was refused is reported rather than half-drawn: the
  // list would otherwise carry a line naming no command.
  it('rejects a refusal that does not say which command, or why', () => {
    expect(parseRefused({ because: 'missing_field' }).ok).toBe(false);
    expect(parseRefused({ command: 'stop' }).ok).toBe(false);
    expect(parseRefused({ command: 7, because: 'missing_field' }).ok).toBe(false);
    expect(parseRefused({ command: 'stop', because: 7 }).ok).toBe(false);
    expect(parseRefused(null).ok).toBe(false);
  });

  // The link message that produces this record carries the device that sent
  // the refused command, and the record deliberately drops it. A body that
  // grows a field later must not stop the two words being read.
  it('tolerates a field it does not know rather than refusing the whole record', () => {
    expect(parseRefused({ command: 'stop', because: 'wrong_type', device_id: 'd1' }).ok).toBe(true);
  });

  // A refusal on `control` names no session, so the nonce of the refused
  // command is how the device that asked matches it to its own ask.
  it('keeps an optional string nonce, and still reads a record without one', () => {
    expect(parseRefused({ command: 'launch_models', because: 'stale', nonce: '0a1b' }))
      .toEqual({ ok: true, value: { command: 'launch_models', because: 'stale', nonce: '0a1b' } });
    expect(parseRefused({ command: 'launch', because: 'stale' }))
      .toEqual({ ok: true, value: { command: 'launch', because: 'stale' } });
    expect(parseRefused({ command: 'launch', because: 'stale', nonce: 7 }).ok).toBe(false);
    expect(parseRefused({ command: 'launch', because: 'stale', nonce: null }).ok).toBe(false);
  });
});

describe('parseFileListing', () => {
  const entry = { name: 'main.rs', kind: 'file', size: 128, modified: 1700000000000 };

  it('accepts the shape the server actually sends', () => {
    const r = parseFileListing({ model_id: 'm1', path: 'src', entries: [entry], nonce: 'n1' });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.entries).toEqual([entry]);
  });

  // The root of a session is `''`, and the failure arm carries no entries at
  // all — neither is a listing with a hole in it.
  it('accepts the root, and a read that failed', () => {
    expect(parseFileListing({ path: '', entries: [] }).ok).toBe(true);
    const r = parseFileListing({ path: 'gone', entries: [], error: 'no such directory' });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.error).toBe('no such directory');
  });

  // `truncated` is omitted rather than sent as zero, so an ordinary listing
  // must not come back claiming it was cut short by nothing: a reader drawing
  // "and 0 more" on every directory is what a default here would produce.
  it('leaves truncated absent on a listing that was not capped, rather than defaulting it to zero', () => {
    const whole = parseFileListing({ path: 'src', entries: [entry] });
    expect(whole.ok).toBe(true);
    if (whole.ok) expect(whole.value.truncated).toBeUndefined();
    const capped = parseFileListing({ path: 'node_modules', entries: [entry], truncated: 400 });
    expect(capped.ok).toBe(true);
    if (capped.ok) expect(capped.value.truncated).toBe(400);
  });

  // The rule `Entry` already states, and the reason it states it: a row read
  // with a gap in it renders a file as an undefined number of bytes. The whole
  // listing is refused rather than delivered with one bad row in it, which is
  // what a per-row skip would do — and a skipped row is a name the operator
  // never learns is there.
  it('refuses the whole listing over one entry missing its size', () => {
    const r = parseFileListing({
      path: 'src',
      entries: [entry, { name: 'lib.rs', kind: 'file', modified: 1 }],
    });
    expect(r.ok).toBe(false);
    expect(parseFileListing({ path: 'src', entries: [{ kind: 'file', size: 1, modified: 1 }] }).ok)
      .toBe(false);
    expect(parseFileListing({ path: 'src', entries: [{ name: 'a', size: 1, modified: 1 }] }).ok)
      .toBe(false);
    expect(parseFileListing({ path: 'src', entries: [{ name: 'a', kind: 'file', size: 1 }] }).ok)
      .toBe(false);
  });

  it('refuses an entries value that is not a list of entries', () => {
    expect(parseFileListing({ path: 'src', entries: 'not-a-list' }).ok).toBe(false);
    expect(parseFileListing({ path: 'src', entries: ['not-an-object'] }).ok).toBe(false);
    expect(parseFileListing({ path: 'src', entries: null }).ok).toBe(false);
  });

  it('refuses a field present with the wrong type, and tolerates one absent', () => {
    expect(parseFileListing({ path: 7, entries: [] }).ok).toBe(false);
    expect(parseFileListing({ model_id: 7, entries: [] }).ok).toBe(false);
    expect(parseFileListing({ path: 'src', entries: [], nonce: 7 }).ok).toBe(false);
    expect(parseFileListing({ path: 'src', entries: [], error: 7 }).ok).toBe(false);
    expect(parseFileListing({}).ok).toBe(true);
  });

  // An open word, so the empty one is a kind this build does not know rather
  // than a field that is missing — a name the operator cannot see at all is a
  // worse answer than a row whose icon is wrong.
  it('accepts an entry whose kind is a word it does not know, empty included', () => {
    expect(parseFileListing({ entries: [{ ...entry, kind: '' }] }).ok).toBe(true);
    expect(parseFileListing({ entries: [{ ...entry, kind: 'socket' }] }).ok).toBe(true);
  });

  it('tolerates a field it does not know, on the body and on a row', () => {
    expect(parseFileListing({ path: 'src', entries: [entry], mode: 33188 }).ok).toBe(true);
    expect(parseFileListing({ path: 'src', entries: [{ ...entry, mode: 33188 }] }).ok).toBe(true);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parseFileListing(null).ok).toBe(false);
    expect(parseFileListing('not-an-object').ok).toBe(false);
  });
});

describe('parseFileWindow', () => {
  const window = {
    model_id: 'm1', path: 'src/main.rs', total: 4096, offset: 0, length: 13,
    first_line: 1, text: 'fn main() {}\n', nonce: 'n1',
  };

  it('accepts the shape the server actually sends', () => {
    const r = parseFileWindow(window);
    expect(r.ok).toBe(true);
    if (r.ok) expect([r.value.total, r.value.offset, r.value.length]).toEqual([4096, 0, 13]);
  });

  // The one field in this module where defaulting would be a defect rather
  // than a leniency. Zero is the top of the file, so a window read through
  // `?? 0` is indistinguishable from one that really does start at the
  // beginning: the reader draws the middle of a file as its opening lines and
  // puts the rail at the top, and nothing observably breaks.
  it('refuses a window that does not say where it starts', () => {
    const { offset, ...noOffset } = window;
    expect(offset).toBe(0);
    expect(parseFileWindow(noOffset).ok).toBe(false);
    expect(parseFileWindow({ ...window, offset: null }).ok).toBe(false);
  });

  // Present and wrongly typed, which is the shape a default cannot catch at
  // all: `"12"` is not undefined, so it sails past `?? 0` into arithmetic that
  // produces `"120"` where the next offset should be.
  it('refuses a window whose total is a string rather than a number', () => {
    expect(parseFileWindow({ ...window, total: '12' }).ok).toBe(false);
  });

  it('refuses a window with no total and one with no length', () => {
    const { total, ...noTotal } = window;
    expect(total).toBe(4096);
    expect(parseFileWindow(noTotal).ok).toBe(false);
    const { length, ...noLength } = window;
    expect(length).toBe(13);
    // A defaulted zero here is not a short window, it is a rail that cannot
    // advance: the reader adds this to the offset to ask for the next one.
    expect(parseFileWindow(noLength).ok).toBe(false);
  });

  // Above the server's line-count ceiling there is no line number to send, and
  // a 1-based number has no value meaning "unknown" — so it is absent, and a
  // reader that saw zero would draw a line before the first one.
  it('leaves first_line absent above the counting ceiling rather than defaulting it', () => {
    const { first_line, ...uncounted } = window;
    expect(first_line).toBe(1);
    const r = parseFileWindow({ ...uncounted, offset: 24576, length: 24576, total: 8388608 });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.first_line).toBeUndefined();
    expect(parseFileWindow({ ...window, first_line: '7' }).ok).toBe(false);
  });

  // The refusal arm: a machine word set *instead of* the text, open for the
  // reason a refusal's `because` is open. An empty window of a real file is
  // also a legitimate answer, so an empty `text` is not a shape to refuse.
  it('accepts a refused window, and an empty one', () => {
    const r = parseFileWindow({
      model_id: 'm1', path: 'assets/logo.png', total: 204800, offset: 0, length: 0,
      text: '', refused: 'not_text',
    });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.refused).toBe('not_text');
    const bare = parseFileWindow({ total: 0, offset: 0, length: 0 });
    expect(bare.ok).toBe(true);
    if (bare.ok) expect([bare.value.text, bare.value.path]).toEqual(['', '']);
  });

  it('refuses a field present with the wrong type, and tolerates one absent', () => {
    expect(parseFileWindow({ ...window, path: 7 }).ok).toBe(false);
    expect(parseFileWindow({ ...window, model_id: 7 }).ok).toBe(false);
    expect(parseFileWindow({ ...window, text: 7 }).ok).toBe(false);
    expect(parseFileWindow({ ...window, refused: 7 }).ok).toBe(false);
    expect(parseFileWindow({ ...window, nonce: 7 }).ok).toBe(false);
  });

  it('tolerates a field it does not know rather than refusing the window', () => {
    expect(parseFileWindow({ ...window, encoding: 'utf-8' }).ok).toBe(true);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parseFileWindow(null).ok).toBe(false);
    expect(parseFileWindow('not-an-object').ok).toBe(false);
  });
});

describe('parsePreviewReady', () => {
  const ready = { model_id: 'm1', token: '6f1c2d3e4f5a6b7c', kind: 'pdf', nonce: 'n1' };

  it('accepts the shape the server actually sends', () => {
    const r = parsePreviewReady(ready);
    expect(r.ok).toBe(true);
    if (r.ok) expect([r.value.token, r.value.kind]).toEqual(['6f1c2d3e4f5a6b7c', 'pdf']);
  });

  // The one field here that is a capability rather than a description. An
  // empty one redeems nothing, and the app would frame `preview/` — a URL with
  // a hole in it — so it is refused for the reason an ack's nonce is.
  it('refuses a preview that names no token, empty as well as absent', () => {
    expect(parsePreviewReady({ ...ready, token: '' }).ok).toBe(false);
    const { token, ...noToken } = ready;
    expect(token).toBe('6f1c2d3e4f5a6b7c');
    expect(parsePreviewReady(noToken).ok).toBe(false);
    expect(parsePreviewReady({ ...ready, token: 7 }).ok).toBe(false);
  });

  // A preview is a PDF and nothing else. The page kind an earlier server sent
  // is refused with every other word, so a token for a document nothing
  // serves never reaches the screen; the server's own check refuses the same
  // bodies, and the vectors walk both sides.
  it('a_preview_ready_of_kind_html_is_refused', () => {
    for (const kind of ['html', 'txt', 'PDF', '', 7, null, undefined]) {
      expect(parsePreviewReady({ ...ready, kind }).ok, String(kind)).toBe(false);
    }
    expect(parsePreviewReady({ ...ready, kind: 'html', scripts: true }).ok).toBe(false);
    expect(parsePreviewReady({ ...ready, kind: 'pdf' }).ok).toBe(true);
  });

  // What an earlier server wrote beside the kind is a field this reader no
  // longer knows, and it is ignored like any other: it is not read into the
  // value, whatever it holds.
  it('ignores a scripts field rather than reading or refusing it', () => {
    for (const scripts of [true, false, 'yes', null, 1]) {
      const r = parsePreviewReady({ ...ready, scripts });
      expect(r.ok, String(scripts)).toBe(true);
      if (r.ok) expect('scripts' in r.value).toBe(false);
    }
  });

  // Required to be present, and present as the one word there is.
  it('requires a kind', () => {
    const { kind, ...noKind } = ready;
    expect(kind).toBe('pdf');
    expect(parsePreviewReady(noKind).ok).toBe(false);
  });

  it('refuses a field present with the wrong type, and tolerates one absent', () => {
    expect(parsePreviewReady({ ...ready, model_id: 7 }).ok).toBe(false);
    expect(parsePreviewReady({ ...ready, nonce: 7 }).ok).toBe(false);
    const { model_id, nonce, ...bare } = ready;
    expect([model_id, nonce]).toEqual(['m1', 'n1']);
    expect(parsePreviewReady(bare).ok).toBe(true);
  });

  it('tolerates a field it does not know rather than refusing the capability', () => {
    expect(parsePreviewReady({ ...ready, expires_at: 1700000000000 }).ok).toBe(true);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parsePreviewReady(null).ok).toBe(false);
    expect(parsePreviewReady('not-an-object').ok).toBe(false);
  });
});

describe('the kinds this module answers for', () => {
  // The fifteen the control plane sends a device. A kind with no parser is a
  // body still being cast and hoped over.
  const SERVER_KINDS = [
    'heartbeat', 'models', 'listing', 'stop_ack', 'launch_ack', 'resume_ack',
    'forget_ack', 'chat_ack', 'approval_ack', 'notify_state', 'resident_exited', 'refused',
    'file_listing', 'file_window', 'preview_ready',
    'deploy_card', 'deploy_result', 'deploy_fingerprint',
  ];

  it('has one for every kind the control plane sends', () => {
    for (const kind of SERVER_KINDS) {
      expect(parserFor(kind), `${kind} has no parser`).toBeTypeOf('function');
    }
  });

  it('has none for a trace record, so nothing here can refuse one', () => {
    // The trace body vocabulary is read by `trace.ts`, which falls an
    // unrecognised record to a visible raw line rather than dropping it. A
    // parser here would be a second, stricter opinion about the same bytes.
    expect(parserFor('trace')).toBeUndefined();
  });

  it('has none for a kind it has never heard of', () => {
    expect(parserFor('something_new')).toBeUndefined();
  });
});

describe('a record delivered in pieces', () => {
  const piece = (seq: number, part: number, parts: number, chunk: string): Frame =>
    ({ v: 2, channel: 'control', seq, ts: 0, type: 'models', content_type: 'application/json',
       body: { chunk }, part, parts } as Frame);

  // The regression this pins is one the project has already paid for: a large
  // record readable after reopening a session and never live. A parser that
  // ever saw a `{"chunk": …}` piece would refuse it — no piece carries the
  // fields of the record it belongs to — so the join has to complete before
  // any of this module runs, and an incomplete set must produce no frame at
  // all rather than a frame with a piece in it.
  it('reaches its parser whole, and never as a piece', () => {
    const body = JSON.stringify({ models: [{ id: 'm1', state: 'running', last_activity: 1 }] });
    const cuts = [body.slice(0, 10), body.slice(10, 25), body.slice(25)];
    let held: Pieces = new Map();
    const seen: Frame[] = [];
    cuts.forEach((chunk, i) => {
      const r = rejoin(held, piece(5, i, cuts.length, chunk));
      held = r.pieces;
      if (r.frame) seen.push(r.frame);
    });
    expect(seen).toHaveLength(1);
    // The piece bodies are what a parser must never be handed.
    expect((seen[0]!.body as { chunk?: string }).chunk).toBeUndefined();
    expect(parseActivity(seen[0]!.body).ok).toBe(true);
  });

  it('leaves the note for a set that would not rejoin intact', () => {
    // Pieces that do not rejoin into a record become a note carrying
    // `omitted_bytes` — the one line telling the reader something is here
    // they are not seeing. It is drawn by `trace.ts`; nothing in this module
    // claims that shape, and a parser that did would silence it.
    const first = rejoin(new Map(), piece(5, 0, 2, 'not '));
    expect(first.frame).toBeNull();
    const r = rejoin(first.pieces, piece(5, 1, 2, 'json'));
    expect((r.frame?.body as { omitted_bytes?: unknown }).omitted_bytes).toBe(8);
    expect(parserFor('trace')).toBeUndefined();
  });
});

const CARD_WITH_CLAIMS = {
  request_id: 'dr-a1b2c3',
  bundle_sha256: '9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08',
  short_hash: '9f86d081',
  serial: 42,
  targets: [{ name: 'tunel-cp', bytes: 8_388_608 }, { name: 'tunneld', bytes: 6_291_456 }],
  staged_at: 1_700_000_000_000,
  expires_at: 1_700_000_900_000,
  provenance: 'ci-build-1287',
  claimed_commit: 'f87157dabc1234567890abcdef1234567890abcd',
  claimed_summary: 'fix: h2 0.4.16, closing a RUSTSEC advisory',
};

describe('parseDeployCard', () => {
  it('accepts the shape the server actually sends, claims included', () => {
    const r = parseDeployCard(CARD_WITH_CLAIMS);
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.claimed_commit).toBe(CARD_WITH_CLAIMS.claimed_commit);
      expect(r.value.claimed_summary).toBe(CARD_WITH_CLAIMS.claimed_summary);
      expect(r.value.targets).toEqual(CARD_WITH_CLAIMS.targets);
    }
  });

  it('accepts a card whose staging process offered no git information at all', () => {
    const { claimed_commit: _c, claimed_summary: _s, ...withoutClaims } = CARD_WITH_CLAIMS;
    const r = parseDeployCard(withoutClaims);
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.claimed_commit).toBeUndefined();
      expect(r.value.claimed_summary).toBeUndefined();
    }
  });

  // Property: a body missing a field this shape has never sent as anything
  // else falls to reject, on `FileWindow`'s footing — nothing predates this
  // shape, so there is no older server for the usual leniency to protect.
  // Mutation: read `bundle_sha256` through `?? ''` instead of refusing an
  // absent one — this passes wrongly, since a card claiming no hash at all
  // would parse and render "authorizing" nothing nameable.
  it('rejects a body missing bundle_sha256, the fact the whole card rests on', () => {
    const { bundle_sha256: _h, ...noHash } = CARD_WITH_CLAIMS;
    expect(parseDeployCard(noHash).ok).toBe(false);
  });

  it('rejects a body missing request_id', () => {
    const { request_id: _r, ...noId } = CARD_WITH_CLAIMS;
    expect(parseDeployCard(noId).ok).toBe(false);
  });

  it('rejects an empty request_id or bundle_sha256, which correlate with nothing', () => {
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, request_id: '' }).ok).toBe(false);
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, bundle_sha256: '' }).ok).toBe(false);
  });

  // Property: `bundle_sha256` must be exactly a SHA-256 digest's hex shape.
  // Mutation: drop the `isLowercaseSha256Hex` check and accept any non-empty
  // string — this passes wrongly, since a hash one character short is not a
  // smaller version of the card's account of itself.
  it('rejects a bundle_sha256 that is not 64 lowercase hex characters', () => {
    const short = CARD_WITH_CLAIMS.bundle_sha256.slice(0, 63);
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, bundle_sha256: short }).ok).toBe(false);
    const uppercase = CARD_WITH_CLAIMS.bundle_sha256.toUpperCase();
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, bundle_sha256: uppercase }).ok).toBe(false);
  });

  // A field present but of the wrong type — the shape of the live defects
  // this whole module exists to catch. Mutation: read `serial` through
  // `Number(serial)` or similar coercion instead of `isNum` — this passes
  // wrongly, silently turning a malformed field into a plausible-looking one.
  it('rejects a serial that is present but spelled as a string', () => {
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, serial: '42' }).ok).toBe(false);
  });

  // `serial`, `staged_at`, `expires_at` and a target's `bytes` all have a real
  // zero value, so a naive `!field` truthiness check would refuse a
  // legitimate first staging attempt at the epoch. This pins that the check is
  // presence (`isNum`), not truthiness.
  it('accepts a serial, staged_at or expires_at of exactly zero', () => {
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, serial: 0 }).ok).toBe(true);
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, staged_at: 0 }).ok).toBe(true);
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, expires_at: 0 }).ok).toBe(true);
  });

  it('rejects a target missing its byte count', () => {
    const bad = { ...CARD_WITH_CLAIMS, targets: [{ name: 'tunel-cp' }] };
    expect(parseDeployCard(bad).ok).toBe(false);
  });

  it('rejects targets that is not an array', () => {
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, targets: 'nope' }).ok).toBe(false);
  });

  // An unknown extra field is tolerated everywhere in this module — leniency
  // about fields nobody asked for is what lets the protocol grow without a
  // version bump. Mutation: reject on `Object.keys(body).length` exceeding
  // the known set — this fails a card from a server that has grown one field
  // this build predates.
  it('tolerates a field this build has never heard of', () => {
    const r = parseDeployCard({ ...CARD_WITH_CLAIMS, a_field_from_a_newer_server: true });
    expect(r.ok).toBe(true);
  });

  // Adversarial: a body that would parse but whose claims contradict each
  // other, or contradict what a claim can even look like. `claimed_commit`
  // and `claimed_summary` are the staging process's own account of itself —
  // never a fact this reader verifies, and never checked against one another
  // or against `provenance`. Property: the parser carries them through
  // verbatim regardless. Mutation: add a format check on `claimed_commit`
  // (say, requiring hex) or a cross-check against `claimed_summary` — this
  // wrongly refuses a card whose only fault is that its own claims disagree,
  // which is not this reader's business to adjudicate.
  it('carries contradictory or nonsensical claims through unverified, exactly as sent', () => {
    const r = parseDeployCard({
      ...CARD_WITH_CLAIMS,
      claimed_commit: 'not a commit hash at all — 🎉',
      claimed_summary: 'this build fixes nothing, is not built from that commit, and is unrelated to ci-build-1287',
    });
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.claimed_commit).toBe('not a commit hash at all — 🎉');
      expect(r.value.claimed_summary).toContain('unrelated to ci-build-1287');
    }
  });

  it('passes the watchdog flags of a card through, and omits what was not sent', () => {
    const r = parseDeployCard({ ...CARD_WITH_CLAIMS, watchdog: true, previous_rollback_failed: true });
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.watchdog).toBe(true);
      expect(r.value.previous_rollback_failed).toBe(true);
    }
    const old = parseDeployCard(CARD_WITH_CLAIMS);
    expect(old.ok).toBe(true);
    if (old.ok) {
      expect('watchdog' in old.value).toBe(false);
      expect('previous_rollback_failed' in old.value).toBe(false);
    }
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, watchdog: 1 }).ok).toBe(false);
  });

  it('rejects a claimed_commit that is present but not a string', () => {
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, claimed_commit: 12345 }).ok).toBe(false);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parseDeployCard(null).ok).toBe(false);
    expect(parseDeployCard('card').ok).toBe(false);
  });
});

const RESULT_INSTALLED = {
  request_id: 'dr-a1b2c3', serial: 42, outcome: 'installed', message: 'restarted tunel-cp and tunneld',
};

describe('parseDeployResult', () => {
  it('accepts every outcome this build knows', () => {
    for (const outcome of ['installed', 'refused', 'rolled_back', 'awaiting_commit', 'rollback_failed']) {
      const r = parseDeployResult({ ...RESULT_INSTALLED, outcome });
      expect(r.ok, outcome).toBe(true);
    }
  });

  it('passes the watchdog fields of a result through, and omits what was not sent', () => {
    const r = parseDeployResult({
      ...RESULT_INSTALLED, outcome: 'rolled_back', reason: 'no_device_reached',
      candidate_build: 'tunel-shell-0123abcd', outstanding_rollback_failure: true,
    });
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.reason).toBe('no_device_reached');
      expect(r.value.candidate_build).toBe('tunel-shell-0123abcd');
      expect(r.value.outstanding_rollback_failure).toBe(true);
    }
    const old = parseDeployResult(RESULT_INSTALLED);
    expect(old.ok).toBe(true);
    if (old.ok) {
      expect('reason' in old.value).toBe(false);
      expect('candidate_build' in old.value).toBe(false);
      expect('outstanding_rollback_failure' in old.value).toBe(false);
    }
  });

  it('rejects a watchdog field of the wrong type', () => {
    expect(parseDeployResult({ ...RESULT_INSTALLED, reason: 3 }).ok).toBe(false);
    expect(parseDeployResult({ ...RESULT_INSTALLED, candidate_build: 3 }).ok).toBe(false);
    expect(parseDeployResult({ ...RESULT_INSTALLED, outstanding_rollback_failure: 'yes' }).ok).toBe(false);
  });

  it('defaults message to an empty string when absent, mirroring the Rust default', () => {
    const { message: _m, ...noMessage } = RESULT_INSTALLED;
    const r = parseDeployResult(noMessage);
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.message).toBe('');
  });

  // Adversarial, required by name: a `deploy_result` naming an outcome word
  // this build does not know — the scenario is a *newer* server sending a
  // *older* phone a fourth outcome. Property: `outcome` is read as open text,
  // on `state`/`kind`'s footing, deliberately not mirroring `DeployOutcome`'s
  // closed Rust enum — see this parser's own doc comment for why refusing the
  // whole body here would be the wrong trade (it throws away `request_id`,
  // `serial` and the human-readable `message` at exactly the moment the
  // operator is checking whether their approved install broke the server).
  // Mutation: reintroduce a closed-set check on `outcome` (a `Set` of the
  // three known words) — this test's first assertion then fails, since a
  // fourth word would be refused rather than carried through.
  it('accepts an outcome word this build does not know, carrying the result through', () => {
    const r = parseDeployResult({ ...RESULT_INSTALLED, outcome: 'pending' });
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.outcome).toBe('pending');
      // The reason this matters: message survives even when outcome is a
      // stranger to this build.
      expect(r.value.message).toBe(RESULT_INSTALLED.message);
    }
  });

  it('rejects a missing or non-string outcome — open does not mean absent', () => {
    const { outcome: _o, ...noOutcome } = RESULT_INSTALLED;
    expect(parseDeployResult(noOutcome).ok).toBe(false);
    expect(parseDeployResult({ ...RESULT_INSTALLED, outcome: 7 }).ok).toBe(false);
  });

  it('rejects an empty request_id, which correlates with nothing the phone asked about', () => {
    expect(parseDeployResult({ ...RESULT_INSTALLED, request_id: '' }).ok).toBe(false);
  });

  it('rejects a serial that is present but of the wrong type', () => {
    expect(parseDeployResult({ ...RESULT_INSTALLED, serial: '42' }).ok).toBe(false);
  });

  it('tolerates a field this build has never heard of', () => {
    expect(parseDeployResult({ ...RESULT_INSTALLED, extra: true }).ok).toBe(true);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parseDeployResult(null).ok).toBe(false);
  });
});

describe('parseDeployFingerprint', () => {
  it('accepts the shape tunneld actually sends', () => {
    const r = parseDeployFingerprint({ fingerprint: 'SHA256:abcd', nonce: 'n-enroll-1' });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value).toEqual({ fingerprint: 'SHA256:abcd', nonce: 'n-enroll-1' });
  });

  // `nonce` is the enroll's own correlation, matched strictly by the phone's
  // direct-answer path (`pendingReads`-style correlation, `conn.ts`) — an
  // empty one matches nothing it asked for. Mutation: default a missing or
  // empty `nonce` to `''` instead of refusing it — this passes wrongly, and
  // the fingerprint becomes undeliverable by construction rather than
  // visibly refused.
  it('rejects an empty or missing nonce', () => {
    expect(parseDeployFingerprint({ fingerprint: 'SHA256:abcd', nonce: '' }).ok).toBe(false);
    expect(parseDeployFingerprint({ fingerprint: 'SHA256:abcd' }).ok).toBe(false);
  });

  it('rejects an empty or missing fingerprint, which names no identity at all', () => {
    expect(parseDeployFingerprint({ fingerprint: '', nonce: 'n-1' }).ok).toBe(false);
    expect(parseDeployFingerprint({ nonce: 'n-1' }).ok).toBe(false);
  });

  it('rejects a fingerprint or nonce that is present but not a string', () => {
    expect(parseDeployFingerprint({ fingerprint: 7, nonce: 'n-1' }).ok).toBe(false);
    expect(parseDeployFingerprint({ fingerprint: 'SHA256:abcd', nonce: 7 }).ok).toBe(false);
  });

  it('tolerates a device_id field, the card.sock shape carries but this frame does not', () => {
    const r = parseDeployFingerprint({ fingerprint: 'SHA256:abcd', nonce: 'n-1', device_id: '5f2a' });
    expect(r.ok).toBe(true);
  });

  it('rejects a body that is not an object at all', () => {
    expect(parseDeployFingerprint(null).ok).toBe(false);
  });
});

describe('device rows and rename', () => {
  it('passes last_seen_at through parseDeviceList and defaults it to unknown', async () => {
    const { parseDeviceList } = await import('../src/model/devices.js');
    const row = {
      device_id: 'a', name: 'n', fingerprint: 'f', enrolled_at: 1,
      this_one: false, revocable: true, note: null,
    };
    const r = parseDeviceList({ devices: [{ ...row, last_seen_at: 1700000000000 }, row] });
    expect(r.ok && r.value.map((d) => d.last_seen_at)).toEqual([1700000000000, 0]);
    const bad = parseDeviceList({ devices: [{ ...row, last_seen_at: 'x' }] });
    expect(bad.ok && bad.value).toEqual([]);
  });

  it('reads rename_refused by its two words only', () => {
    const p = parserFor('rename_refused')!;
    expect(p({ reason: 'blank' }).ok).toBe(true);
    expect(p({ reason: 'too_long' }).ok).toBe(true);
    expect(p({ reason: 'other' }).ok).toBe(false);
    expect(p({}).ok).toBe(false);
  });
});

describe('parseLaunchModelsAnswer', () => {
  const claude = {
    nonce: 'n1',
    models: ['opus', 'sonnet', 'haiku', 'fable'].map((id) => ({ id, label: id })),
    recent: [],
    default: 'opus',
    unreachable: false,
  };
  const ollama = {
    nonce: 'n2',
    models: [
      { id: 'gemma4:e4b', label: 'gemma4:e4b', place: 'local' },
      { id: 'glm-5.3:cloud', label: 'glm-5.3', place: 'cloud' },
    ],
    recent: ['glm-5.3:cloud'],
    default: 'gemma4:e4b',
    unreachable: false,
  };
  const unreachable = { nonce: 'n3', models: [], recent: [], unreachable: true };

  it('accepts a Claude, an Ollama and an unreachable answer', () => {
    expect(parseLaunchModelsAnswer(claude)).toEqual({ ok: true, value: claude });
    expect(parseLaunchModelsAnswer(ollama)).toEqual({ ok: true, value: ollama });
    expect(parseLaunchModelsAnswer(unreachable)).toEqual({ ok: true, value: unreachable });
    expect(parserFor('launch_models_answer')).toBe(parseLaunchModelsAnswer);
  });

  it('refuses a missing nonce, an entry without id or label, an unknown place, a non-string recent, a non-boolean unreachable', () => {
    const { nonce: _n, ...noNonce } = ollama;
    expect(parseLaunchModelsAnswer(noNonce).ok).toBe(false);
    expect(parseLaunchModelsAnswer({ ...ollama, models: [{ label: 'x' }] }).ok).toBe(false);
    expect(parseLaunchModelsAnswer({ ...ollama, models: [{ id: 'x' }] }).ok).toBe(false);
    expect(parseLaunchModelsAnswer({ ...ollama, models: [{ id: 'x', label: 'x', place: 'mars' }] }).ok).toBe(false);
    expect(parseLaunchModelsAnswer({ ...ollama, recent: [7] }).ok).toBe(false);
    expect(parseLaunchModelsAnswer({ ...ollama, unreachable: 'no' }).ok).toBe(false);
  });
});

describe('parseFinishedChildrenAnswer', () => {
  const row = {
    id: 'child', state: 'completed', last_activity: 7, parent_id: 'owner',
    execution_kind: 'native', native_state: 'completed', native_generation: 4,
    finished_children: 0, failed_children: 0,
  };

  it('parses_list_and_slim_rows_with_the_empty_generation_sentinel', () => {
    const body = {
      nonce: 'n1', finished_generation: '', rows: [{ ...row, slim: true }],
      total: 2, next: '7:child',
    };
    const parsed = parseFinishedChildrenAnswer(body);
    expect(parsed.ok).toBe(true);
    if (parsed.ok && 'rows' in parsed.value) {
      expect(parsed.value.finished_generation).toBe('');
      expect(parsed.value.rows[0]).toMatchObject({ id: 'child', slim: true, finished_children: 0 });
    }
    expect(parserFor('finished_children_answer')).toBe(parseFinishedChildrenAnswer);
  });

  it('parses_rows_by_id_with_visible_hidden_absent_and_retry_entries', () => {
    const body = {
      nonce: 'n2', finished_generation: 'opaque', entries: [
        { id: 'child', row },
        { id: 'visible', row: { ...row, id: 'visible', state: 'running', native_state: 'running' } },
        { id: 'gone', absent: true },
        { id: 'other-tree', retry: true },
      ],
    };
    expect(parseFinishedChildrenAnswer(body)).toMatchObject({ ok: true, value: body });
  });

  it('enforces_utf8_nonce_bytes_and_a_bigint_safe_u64_cursor', () => {
    const base = { finished_generation: '', rows: [], total: 0 };
    const maxNonce = 'é'.repeat(64);
    const maxCursor = `18446744073709551615:${'x'.repeat(235)}`;
    expect(new TextEncoder().encode(maxNonce)).toHaveLength(128);
    expect(new TextEncoder().encode(maxCursor)).toHaveLength(256);
    expect(parseFinishedChildrenAnswer({ ...base, nonce: maxNonce, next: maxCursor }).ok).toBe(true);
    for (const body of [
      { ...base, nonce: `${maxNonce}x` },
      { ...base, nonce: 'n', next: 'bad' },
      { ...base, nonce: 'n', next: '1:' },
      { ...base, nonce: 'n', next: '18446744073709551616:child' },
      { ...base, nonce: 'n', next: `${maxCursor}x` },
    ]) expect(parseFinishedChildrenAnswer(body).ok).toBe(false);
  });

  it('accepts_explicit_false_result_flags_and_normalizes_them_away', () => {
    const list = parseFinishedChildrenAnswer({
      nonce: 'n', finished_generation: '', rows: [{ ...row, slim: false }], total: 1,
    });
    expect(list.ok).toBe(true);
    if (list.ok && 'rows' in list.value) {
      expect(list.value.rows[0]).toMatchObject(row);
      expect(list.value.rows[0]).not.toHaveProperty('slim');
    }
    expect(parseFinishedChildrenAnswer({
      nonce: 'n', finished_generation: '', entries: [
        { id: 'gone', absent: true, retry: false },
        { id: 'later', absent: false, retry: true },
      ],
    })).toEqual({ ok: true, value: {
      nonce: 'n', finished_generation: '', entries: [
        { id: 'gone', absent: true }, { id: 'later', retry: true },
      ],
    } });
    expect(parseFinishedChildrenAnswer({
      nonce: 'n', finished_generation: '', entries: [
        { id: 'none', absent: false, retry: false },
      ],
    }).ok).toBe(false);
  });

  it('refuses_mixed_forms_bad_slim_and_entries_without_exactly_one_result', () => {
    expect(parseFinishedChildrenAnswer({ nonce: 'n', finished_generation: '', rows: [], total: 0, entries: [] }).ok).toBe(false);
    expect(parseFinishedChildrenAnswer({ nonce: 'n', finished_generation: '', entries: [{ id: 'x', absent: true, retry: true }] }).ok).toBe(false);
    expect(parseFinishedChildrenAnswer({ nonce: 'n', finished_generation: '', entries: [{ id: 'x', row }] }).ok).toBe(false);
    expect(parseFinishedChildrenAnswer({ nonce: 'n', rows: [], total: 0 }).ok).toBe(false);
  });
});

describe('parseResolvePathsAnswer', () => {
  it('parses_busy', () => {
    // Busy is its own answer. Read as an empty list it would say that none of
    // the candidates is a file, which nobody looked at the disk to decide.
    const parsed = parseResolvePathsAnswer({ nonce: 'n1', busy: true });
    expect(parsed).toEqual({ ok: true, value: { nonce: 'n1', busy: true } });
    expect(parsed.ok && 'results' in parsed.value).toBe(false);
    expect(parserFor('resolve_paths_answer')).toBe(parseResolvePathsAnswer);
    expect(parseResolvePathsAnswer({ nonce: 'n1', busy: 'true' }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n1', busy: false }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n1' }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n1', busy: true, results: [] }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: '', busy: true }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ busy: true }).ok).toBe(false);
  });

  it('parses_results_with_nulls', () => {
    const body = {
      nonce: 'n2',
      results: [{ path: 'crates/proto/src/payload.rs' }, null, { path: 'a..b.md' }],
    };
    expect(parseResolvePathsAnswer(body)).toEqual({ ok: true, value: body });
    // A field from a later server is dropped, on the body and inside a result.
    expect(parseResolvePathsAnswer({
      nonce: 'n2', later: 1, results: [{ path: 'a.md', later: 1 }, null],
    })).toEqual({ ok: true, value: { nonce: 'n2', results: [{ path: 'a.md' }, null] } });
    expect(parseResolvePathsAnswer({ nonce: 'n3', results: [] }))
      .toEqual({ ok: true, value: { nonce: 'n3', results: [] } });
    expect(parseResolvePathsAnswer({ nonce: 'n2', results: null }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n2', results: 'not-a-list' }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n2', results: ['a.md'] }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n2', results: [{}] }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n2', results: [{ path: 7 }] }).ok).toBe(false);
    expect(parseResolvePathsAnswer({ nonce: 'n2', results: [undefined] }).ok).toBe(false);
  });

  it('refuses_a_result_that_is_not_a_relative_path', () => {
    const one = (path: string) => parseResolvePathsAnswer({ nonce: 'n1', results: [{ path }] });
    for (const path of ['/etc/passwd', '..', '../outside', 'a/../../outside', 'a/..', '']) {
      expect(one(path).ok, path).toBe(false);
    }
    // Two dots inside a name are a name.
    for (const path of ['a..b.md', 'notes/..hidden', 'a/b...c/d']) {
      expect(one(path).ok, path).toBe(true);
    }
    // One bad result refuses the answer whole: the rest cannot be lined up
    // against the candidates once one of them is dropped.
    expect(parseResolvePathsAnswer({
      nonce: 'n1', results: [{ path: 'ok.md' }, { path: '/abs' }],
    }).ok).toBe(false);
  });
});
