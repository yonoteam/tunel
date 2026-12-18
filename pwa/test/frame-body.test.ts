import { describe, it, expect } from 'vitest';
import {
  parseAck, parseApprovalAck, parseListing, parseActivity, parseNotifyState,
  parseHeartbeat, parseResidentExited, parseRefused, parseFileListing,
  parseFileWindow, parsePreviewReady, parseDeployCard, parseDeployResult,
  parseDeployFingerprint, parseCancelNativeAck, parseForgetManyAck, parserFor,
  parseDictationReady, parseDictationPartial, parseDictationFinal, parseDictationFailed,
  parseLaunchModelsAnswer,
  parseResolvePathsAnswer,
  parseFinishedChildrenAnswer, parseAppReady,
} from '../src/frame-body.js';
import { rejoin, type Pieces } from '../src/connection/conn-rejoin.js';
import type { Frame } from '../src/wire.js';

it('app_ready carries manifest when present and omits it when absent', () => {
  const base = { model_id: 'm1', path: 'site', name: 'Notes', origin: 'https://10.7.0.1:8601', started: true };
  expect(parseAppReady({ ...base, manifest: false })).toEqual({ ok: true, value: { ...base, manifest: false } });
  expect(parseAppReady(base)).toEqual({ ok: true, value: base });
  expect(parseAppReady({ ...base, manifest: 'no' }).ok).toBe(false);
});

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
    // Nullish defaults apply only to null or undefined. A string would pass
    // through `?? []` unchanged and reach code expecting an array.
    expect(parseListing({ path: '/x', parent: null, entries: 'not an array' }).ok).toBe(false);
  });

  it('rejects an entry missing its session count', () => {
    // A missing count would render as "undefined sessions running".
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
    // A non-string nonce cannot identify the folder request, so its browse
    // request must remain outstanding rather than accepting an unattributable reply.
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

  it('a listing carries its reason word, and its absence stays absent', () => {
    const body = { path: '/x', parent: null, entries: [], error: 'outside the root' };
    expect(parseListing({ ...body, reason: 'outside' })).toEqual({
      ok: true, value: { ...body, reason: 'outside' },
    });
    expect(parseListing(body)).toStrictEqual({ ok: true, value: body });
    for (const reason of [null, 1, false, [], {}]) {
      expect(parseListing({ ...body, reason }).ok).toBe(false);
    }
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
    // Using `.models` without validation could clear the session list or throw
    // when the body has no models array.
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
    // Dropping stop-progress fields would leave the kill-switch row labelled
    // Running after the server accepts a stop.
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
    // Older servers omit both fields. Preserve absence rather than inventing
    // an explicit false value.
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

  it('carries offered models with their names beside the ids, and omits them when absent', () => {
    const entries = [
      { id: 'opus', label: 'Opus 5.5', resolved: 'claude-opus-5-5' },
      { id: 'claude-opus-4-8', label: 'Opus 4.8' },
    ];
    const r = parseActivity({
      models: [
        { id: 'a', state: 'running', last_activity: 1,
          harness_models: ['opus', 'claude-opus-4-8'], harness_model_entries: entries },
        { id: 'b', state: 'running', last_activity: 1, harness_models: ['opus'] },
      ],
    });
    expect(r.ok).toBe(true);
    if (!r.ok) return;
    expect(r.value.models[0]!.harness_model_entries).toEqual(entries);
    expect(r.value.models[0]!.harness_models).toEqual(['opus', 'claude-opus-4-8']);
    // A row from a resident started before the names existed keeps its ids,
    // and the names stay absent rather than invented.
    expect(r.value.models[1]!.harness_models).toEqual(['opus']);
    expect(r.value.models[1]!.harness_model_entries).toBeUndefined();
  });

  it('refuses an offered model entry of the wrong shape', () => {
    for (const harness_model_entries of [
      null, 'opus', ['opus'], [{ id: 'opus' }], [{ id: 'opus', label: 7 }],
      [{ label: 'Opus' }], [{ id: 'opus', label: 'Opus', resolved: null }],
      [{ id: 'opus', label: 'Opus', resolved: 5 }],
    ]) {
      expect(parseActivity({
        models: [{ id: 'a', state: 'running', last_activity: 1, harness_model_entries }],
      }).ok, JSON.stringify(harness_model_entries)).toBe(false);
    }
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
    // The server omits `harness` for its Claude default, so absence here
    // indicates that default rather than unknown data.
    const body = JSON.parse('{"models":[{"id":"a","state":"running","last_activity":1}]}');
    const r = parseActivity(body);
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.models[0]!.harness).toBe('claude-code');
  });

  it('reads a row that names codex as a Codex row', () => {
    // Preserve the harness field so Codex rows do not display the default Claude badge.
    const body = JSON.parse('{"models":[{"id":"a","state":"running","last_activity":1,"harness":"codex"}]}');
    const r = parseActivity(body);
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.models[0]!.harness).toBe('codex');
  });

  it('rejects a harness that is present but not a string', () => {
    // Optional fields may be absent but must retain their declared type when present.
    const r = parseActivity({
      models: [{ id: 'a', state: 'running', last_activity: 1, harness: 7 }],
    });
    expect(r.ok).toBe(false);
  });

  it('keeps a row whose harness word this build has never heard of', () => {
    // Keep rows for unrecognized harness names so the operator can still stop
    // the resident. Use the default badge rather than hiding the row.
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

  // The `chat_ack` routing uses `model_id`. Accepting a non-string id can
  // misroute or discard the acknowledgement. Removing validation was previously
  // measured to pass until this case was added.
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

  // Several cards may be open for one session. Require the request id
  // to route the acknowledgement to the correct card, in addition to its nonce.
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
  // The connection updates kill-switch liveness on heartbeat arrival without
  // parsing the body. Keep this parser equally permissive: an unreadable
  // optional timestamp does not make a heartbeat invalid.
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
    // The server publishes `code: null` when it could not read an exit code.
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

  // Reject an incomplete refusal rather than rendering a line with no command
  // or reason. The parse failure must remain reportable.
  it('rejects a refusal that does not say which command, or why', () => {
    expect(parseRefused({ because: 'missing_field' }).ok).toBe(false);
    expect(parseRefused({ command: 'stop' }).ok).toBe(false);
    expect(parseRefused({ command: 7, because: 'missing_field' }).ok).toBe(false);
    expect(parseRefused({ command: 'stop', because: 7 }).ok).toBe(false);
    expect(parseRefused(null).ok).toBe(false);
  });

  // The internal link message carries the device id, but the published refusal
  // omits it. Tolerate additive fields if a later server includes them.
  it('tolerates a field it does not know rather than refusing the whole record', () => {
    expect(parseRefused({ command: 'stop', because: 'wrong_type', device_id: 'd1' }).ok).toBe(true);
  });

  // A `control` refusal names no session. Its nonce identifies the pending
  // request on the device that sent it.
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

  // An empty path names the session root. A failed read can have no entries
  // without being a malformed listing.
  it('accepts the root, and a read that failed', () => {
    expect(parseFileListing({ path: '', entries: [] }).ok).toBe(true);
    const r = parseFileListing({ path: 'gone', entries: [], error: 'no such directory' });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.error).toBe('no such directory');
  });

  // Defaulting absent `truncated` to zero would display "and 0 more"
  // for every uncapped listing.
  it('leaves truncated absent on a listing that was not capped, rather than defaulting it to zero', () => {
    const whole = parseFileListing({ path: 'src', entries: [entry] });
    expect(whole.ok).toBe(true);
    if (whole.ok) expect(whole.value.truncated).toBeUndefined();
    const capped = parseFileListing({ path: 'node_modules', entries: [entry], truncated: 400 });
    expect(capped.ok).toBe(true);
    if (capped.ok) expect(capped.value.truncated).toBe(400);
  });

  // A missing size can render an undefined byte count. Reject the complete
  // listing instead of skipping the bad entry and silently hiding a filename.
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

  // Keep entries with unrecognized kinds, including the empty string.
  // An inaccurate icon is preferable to hiding the filename.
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

  // Defaulting an absent offset to zero would label middle-of-file text as
  // opening lines and move the rail to the top without an explicit error.
  it('refuses a window that does not say where it starts', () => {
    const { offset, ...noOffset } = window;
    expect(offset).toBe(0);
    expect(parseFileWindow(noOffset).ok).toBe(false);
    expect(parseFileWindow({ ...window, offset: null }).ok).toBe(false);
  });

  // A numeric string passes a nullish default unchanged and can concatenate
  // in arithmetic, producing values such as "120" instead of the next offset.
  it('refuses a window whose total is a string rather than a number', () => {
    expect(parseFileWindow({ ...window, total: '12' }).ok).toBe(false);
  });

  it('refuses a window with no total and one with no length', () => {
    const { total, ...noTotal } = window;
    expect(total).toBe(4096);
    expect(parseFileWindow(noTotal).ok).toBe(false);
    const { length, ...noLength } = window;
    expect(length).toBe(13);
    // Defaulting length to zero prevents the next read offset from advancing.
    expect(parseFileWindow(noLength).ok).toBe(false);
  });

  // Above the line-count ceiling the server omits `first_line`. Line numbers
  // are one-based, so zero cannot represent unknown without drawing a false line.
  it('leaves first_line absent above the counting ceiling rather than defaulting it', () => {
    const { first_line, ...uncounted } = window;
    expect(first_line).toBe(1);
    const r = parseFileWindow({ ...uncounted, offset: 24576, length: 24576, total: 8388608 });
    expect(r.ok).toBe(true);
    if (r.ok) expect(r.value.first_line).toBeUndefined();
    expect(parseFileWindow({ ...window, first_line: '7' }).ok).toBe(false);
  });

  // A refusal uses an open reason string instead of file text, allowing newer
  // reasons without dropping the result. Empty text is also valid for a real
  // empty window and must not itself be rejected.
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

  // The token is a capability. An empty token redeems no document and would
  // produce an incomplete `/preview/` navigation URL.
  it('refuses a preview that names no token, empty as well as absent', () => {
    expect(parsePreviewReady({ ...ready, token: '' }).ok).toBe(false);
    const { token, ...noToken } = ready;
    expect(token).toBe('6f1c2d3e4f5a6b7c');
    expect(parsePreviewReady(noToken).ok).toBe(false);
    expect(parsePreviewReady({ ...ready, token: 7 }).ok).toBe(false);
  });

  // Only PDF previews are served. Reject other kinds before exposing an
  // unservable capability. Server validation and conformance vectors check
  // the same restriction.
  it('a_preview_ready_of_kind_html_is_refused', () => {
    for (const kind of ['html', 'txt', 'PDF', '', 7, null, undefined]) {
      expect(parsePreviewReady({ ...ready, kind }).ok, String(kind)).toBe(false);
    }
    expect(parsePreviewReady({ ...ready, kind: 'html', scripts: true }).ok).toBe(false);
    expect(parsePreviewReady({ ...ready, kind: 'pdf' }).ok).toBe(true);
  });

  // Older servers can include `scripts`. Ignore it like other unknown fields
  // rather than returning it or rejecting an otherwise valid PDF capability.
  it('ignores a scripts field rather than reading or refusing it', () => {
    for (const scripts of [true, false, 'yes', null, 1]) {
      const r = parsePreviewReady({ ...ready, scripts });
      expect(r.ok, String(scripts)).toBe(true);
      if (r.ok) expect('scripts' in r.value).toBe(false);
    }
  });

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
  // Require parsers for structured control messages so their bodies cannot
  // reach consumers as unchecked casts.
  const SERVER_KINDS = [
    'heartbeat', 'models', 'listing', 'stop_ack', 'launch_ack', 'resume_ack',
    'forget_ack', 'chat_ack', 'approval_ack', 'notify_state', 'resident_exited', 'refused',
    'file_listing', 'file_window', 'preview_ready', 'preview_refused',
    'deploy_card', 'deploy_result', 'deploy_fingerprint',
  ];

  it('has one for every kind the control plane sends', () => {
    for (const kind of SERVER_KINDS) {
      expect(parserFor(kind), `${kind} has no parser`).toBeTypeOf('function');
    }
  });

  it('has none for a trace record, so nothing here can refuse one', () => {
    // The trace reader displays unrecognized records as raw text. Parsing them
    // here would add a stricter validation step that could hide those records.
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

  // Large records previously appeared after reopening but not live. Rejoin
  // all pieces before parsing: a `chunk` object lacks the complete record's
  // fields. An incomplete set must produce no frame.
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
    expect((seen[0]!.body as { chunk?: string }).chunk).toBeUndefined();
    expect(parseActivity(seen[0]!.body).ok).toBe(true);
  });

  it('leaves the note for a set that would not rejoin intact', () => {
    // An invalid rejoined body becomes an `omitted_bytes` note displayed by
    // `trace-rows.ts`. A structured parser for trace records could reject and hide
    // that omission notice.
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

  // There is no preexisting deploy-card shape requiring that leniency.
  // Mutation: read `bundle_sha256` through `?? ''` instead of refusing an
  // absent one — this passes wrongly, since a card claiming no hash at all
  // would parse and render an approval for no identifiable bundle.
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

  // A nonempty string is insufficient to identify a SHA-256 digest.
  // Mutation: removing `isLowercaseSha256Hex` was run and failed this test's
  // rejection assertion for a shortened hash.
  it('rejects a bundle_sha256 that is not 64 lowercase hex characters', () => {
    const short = CARD_WITH_CLAIMS.bundle_sha256.slice(0, 63);
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, bundle_sha256: short }).ok).toBe(false);
    const uppercase = CARD_WITH_CLAIMS.bundle_sha256.toUpperCase();
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, bundle_sha256: uppercase }).ok).toBe(false);
  });

  // Mutation: read `serial` through
  // `Number(serial)` or similar coercion instead of `isNum` — this passes
  // wrongly, silently turning a malformed field into a plausible-looking one.
  it('rejects a serial that is present but spelled as a string', () => {
    expect(parseDeployCard({ ...CARD_WITH_CLAIMS, serial: '42' }).ok).toBe(false);
  });

  // Zero is valid for serials, timestamps and target byte counts. A truthiness
  // check would reject a legitimate zero instead of checking numeric presence.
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

  // Tolerate additive fields so newer servers do not require a protocol
  // version bump. Mutation: reject on `Object.keys(body).length` exceeding
  // the known set — this fails a card from a server that has grown one field
  // this build predates.
  it('tolerates a field this build has never heard of', () => {
    const r = parseDeployCard({ ...CARD_WITH_CLAIMS, a_field_from_a_newer_server: true });
    expect(r.ok).toBe(true);
  });

  // The staging process supplies `claimed_commit` and `claimed_summary`. The
  // parser does not verify either or compare them with each other or `provenance`.
  // Mutation: add a format check on `claimed_commit`
  // (say, requiring hex) or a cross-check against `claimed_summary` — this
  // wrongly refuses a card whose only fault is that its own claims disagree,
  // which the parser does not verify.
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

  // Read `outcome` as open text, unlike Rust's closed `DeployOutcome` enum.
  // A newer server's result must retain its request id, serial and message
  // on an older app, especially while the operator checks a deploy failure.
  // Mutation: restoring the closed-set check for `installed`, `refused` and
  // `rolled_back` was run and failed this test's first assertion.
  it('accepts an outcome word this build does not know, carrying the result through', () => {
    const r = parseDeployResult({ ...RESULT_INSTALLED, outcome: 'pending' });
    expect(r.ok).toBe(true);
    if (r.ok) {
      expect(r.value.outcome).toBe('pending');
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

  // The direct-answer path strictly correlates enrolment by nonce.
  // Mutation: default a missing or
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
    // A busy resolver has not checked the candidates. Treating busy as an empty
    // result list would falsely claim that none resolved to a file.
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
    // Dots within a path component are valid names, not parent traversal.
    for (const path of ['a..b.md', 'notes/..hidden', 'a/b...c/d']) {
      expect(one(path).ok, path).toBe(true);
    }
    // Reject the whole answer if one result is invalid. Dropping that result
    // would misalign the remaining positions with the request candidates.
    expect(parseResolvePathsAnswer({
      nonce: 'n1', results: [{ path: 'ok.md' }, { path: '/abs' }],
    }).ok).toBe(false);
  });
});

describe('a preview refusal correlates its cause and tolerates future reasons', () => {
  it('requires a nonce and a string reason', () => {
    const parse = parserFor('preview_refused');
    expect(parse).toBeTypeOf('function');
    if (!parse) return;
    expect(parse({nonce: 'n1', reason: 'future_reason', extra: true})).toEqual({ok: true,
      value: {nonce: 'n1', reason: 'future_reason'}});
    for (const body of [null, [], {}, {nonce: '', reason: 'not_found'}, {nonce: 'n1'},
      {nonce: 2, reason: 'not_found'}, {nonce: 'n1', reason: null}, {nonce: 'n1', reason: false}]) {
      expect(parse(body).ok).toBe(false);
    }
  });
});
