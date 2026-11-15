// @vitest-environment jsdom
//
// jsdom for the lifecycle rows at the bottom of this file, which assert what
// `traceRow` actually draws and not only what `toTraceItems` returns. The two
// belong together: a mark is a subtype, a set of words and a way of being
// drawn, and splitting them across two files is how a subtype comes to be
// parsed into an item nothing renders. Everything above them is a pure
// function and does not care what environment it runs in.
import { test, expect, vi } from 'vitest';
import {
  toTraceItems, suggestionLabel, RECORD_TYPES, TUNEL_SUBTYPES, APPROVAL_OUTCOMES,
  type TraceItem,
} from '../src/trace.js';
import { traceRow, type TraceContext } from '../src/views/session-parts.js';
import { renderSession, type SessionState } from '../src/views/session.js';
import type { Frame } from '../src/wire.js';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { clockTime } from '../src/views/parts.js';

test('an assistant text block becomes one text item', () => {
  const items = toTraceItems({
    type: 'assistant',
    message: { role: 'assistant', content: [{ type: 'text', text: 'hello' }] },
  });
  expect(items).toEqual([{ kind: 'text', role: 'assistant', text: 'hello' }]);
});

const coordinatorMessage = (over: Record<string, unknown> = {}) => ({
  type: 'tunel', subtype: 'coordinator_message',
  message_id: 'message-1', projection_id: 'projection-1', participant_id: 'resident-1',
  exchange_id: 'exchange-1', sender_id: 'coordinator-1', sender_name: 'Ada',
  recipient_id: 'resident-1', recipient_name: 'Reviewer',
  direction: 'coordinator-to-resident', timestamp_ms: 1_700_000_000_000,
  text: 'Review the changed files.', stage: 'transport-accepted',
  coordinator_origin: { version: 1, coordinator_id: 'coordinator-1', coordinator_name: 'Ada' },
  ...over,
});

test('typed coordinator origin renders a compact accessible purple input and keeps delivery truth', () => {
  const envelope = coordinatorMessage();
  const item = toTraceItems(envelope)[0]!;
  expect(item).toMatchObject({
    kind: 'coordinatorMessage', messageId: 'message-1', text: 'Review the changed files.',
    coordinatorOrigin: { coordinatorId: 'coordinator-1', coordinatorName: 'Ada' },
    stage: 'transport-accepted',
  });
  const row = traceRow(item, 1_700_000_000_000, CTX);
  expect(row.classList.contains('is-coordinator')).toBe(true);
  expect(row.getAttribute('aria-label')).toBe('Message from Ada');
  expect(row.querySelector('.tlabel')?.textContent).toContain('Ada');
  expect(row.textContent).not.toContain('Coordinator');
  expect(row.querySelector('.coordinator-delivery')?.textContent).toBe('Sent');
  expect(row.textContent).not.toContain('Harness accepted');
  // The stored record is not drawn under the message.
  expect(row.querySelector('details')).toBeNull();
  expect(row.textContent).not.toContain('Inspect message envelope');
  expect(row.textContent).not.toContain('exchange-1');
});

test('message text, display name, and direction without typed origin stay neutral', () => {
  const lookalike = toTraceItems({
    type: 'assistant', coordinator_name: 'Ada', direction: 'coordinator-to-resident',
    message: { content: [{ type: 'text', text: '[tunel-message:message-1] review these files' }] },
  })[0]!;
  const row = traceRow(lookalike, 0, CTX);
  expect(row.classList.contains('is-coordinator')).toBe(false);
  expect(row.classList.contains('is-model')).toBe(true);

  const operator = traceRow(toTraceItems({
    type: 'user', tunel_origin: 'operator', message: { content: [{ type: 'text', text: 'my words' }] },
  })[0]!, 0, CTX);
  expect(operator.classList.contains('is-user')).toBe(true);
  expect(operator.classList.contains('is-coordinator')).toBe(false);

  const residentReply = toTraceItems(coordinatorMessage({
    direction: 'resident-to-coordinator', sender_id: 'resident-1', sender_name: 'Reviewer',
    recipient_id: 'coordinator-1', recipient_name: 'Ada', participant_id: 'coordinator-1',
  }))[0]!;
  const replyRow = traceRow(residentReply, 0, CTX);
  expect(replyRow.classList.contains('is-coordinator')).toBe(false);
  expect(replyRow.classList.contains('is-model')).toBe(true);
});

test('coordinator messages without a typed versioned origin stay raw and never become an approval', () => {
  const item = toTraceItems({
    ...coordinatorMessage(), coordinator_origin: { version: 2, coordinator_id: 'coordinator-1', coordinator_name: 'Ada' },
  })[0]!;
  expect(item.kind).toBe('raw');
  const row = traceRow(item, 0, CTX);
  expect(row.classList.contains('is-coordinator')).toBe(false);
  expect(row.querySelector('[data-approval]')).toBeNull();
});

test('write-grant approval records parse the complete typed card without inferring fields', () => {
  const card = {
    card: 'write_grant', operation_id: 'grant-op-1', owner_id: 'resident-1',
    owner_generation: 'generation-3', reason: 'The task needs to update shared fixtures.',
    requested_root: '/home/op/Programs/my_projects/tunel/fixtures',
    effective_revision: 'effective-r4', desired_revision: 'desired-r5',
    approved_readonly_pins: ['/home/op/.ssh', '/home/op/.config/secrets'],
    permanent_exclusions: ['/var/lib/tunel', '/run/tunel/adapter.sock'],
    warnings: [
      { warning: 'sensitive-pins', details: ['/home/op/.ssh', '/home/op/.config/secrets'] },
      { warning: 'other-workspace', details: { resident_id: 'other', root: '/work/other' } },
      { warning: 'home-or-root' },
      { warning: 'permanent-exclusions' },
      { warning: 'general-expansion' },
    ],
    harness: 'claude-code', resumable_session: 'session-7', owner_scope: 'owner-unit',
    consequence: 'The owner unit will be restarted; interrupted work is not restored.',
  };
  const item = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'grant-request-1',
    tool_name: 'request_access', display_name: 'Request write access',
    reason: 'The task needs to update shared fixtures.', card, suggestions: [],
  })[0]!;
  expect(item).toMatchObject({ kind: 'approval', card: {
    card: 'write_grant', operationId: 'grant-op-1', ownerId: 'resident-1',
    requestedRoot: '/home/op/Programs/my_projects/tunel/fixtures',
    effectiveRevision: 'effective-r4', desiredRevision: 'desired-r5',
    approvedReadonlyPins: ['/home/op/.ssh', '/home/op/.config/secrets'],
    permanentExclusions: ['/var/lib/tunel', '/run/tunel/adapter.sock'],
    warnings: [
      { warning: 'sensitive-pins', details: ['/home/op/.ssh', '/home/op/.config/secrets'] },
      { warning: 'other-workspace', details: { residentId: 'other', root: '/work/other' } },
      { warning: 'home-or-root' }, { warning: 'permanent-exclusions' },
      { warning: 'general-expansion' },
    ],
    ownerScope: 'owner-unit',
    consequence: 'The owner unit will be restarted; interrupted work is not restored.',
  } });
  const status = toTraceItems({
    type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1', phase: 'awaiting-registration',
  })[0]!;
  expect(status.kind).toBe('grantPhase');
  expect(status.kind).not.toBe('approval');
});

test('typed write-grant phases render durable status without manufacturing a card', () => {
  const phases = [
    'approved-desired', 'stopping-old', 'starting-new', 'awaiting-registration',
    'rolling-back', 'failed',
  ];
  for (const phase of phases) {
    const item = toTraceItems({
      type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1', phase,
      ...(phase === 'rolling-back' ? { reason: 'harness-configuration-changed' } : {}),
    })[0]!;
    expect(item.kind).toBe('grantPhase');
    const row = traceRow(item, 1_700_000_000_000, CTX);
    expect(row.getAttribute('data-grant-phase')).toBe(phase);
    expect(row.querySelector('[data-approval]')).toBeNull();
    expect(row.querySelector('[data-grant-phase-copy]')).not.toBeNull();
    // Said as the session it is to the operator, never as a "resident".
    expect(row.querySelector('[data-grant-phase-copy]')?.textContent).not.toMatch(/resident/i);
    if (phase === 'awaiting-registration') {
      expect(row.textContent).toContain('authority outcome unknown');
      expect(row.textContent).not.toContain('old revision remains in force');
    }
    if (phase === 'rolling-back') {
      expect(row.querySelector('[data-grant-reason]')?.textContent).toBe('harness-configuration-changed');
      expect(row.textContent).not.toMatch(/is effective/i);
    }
  }
});

test('a phase-only effective write-grant record stays raw and cannot claim registered authority', () => {
  const record = {
    type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1', phase: 'effective',
  };
  const item = toTraceItems(record)[0]!;
  expect(item.kind).toBe('raw');
  const row = traceRow(item, 1_700_000_000_000, CTX);
  expect(row.querySelector('[data-raw] pre')?.textContent).toBe(JSON.stringify(record));
  expect(row.textContent).not.toContain('Registered authority is effective.');
});

test('only a typed effective outcome with a registered revision is shown as effective', () => {
  const effective = toTraceItems({
    type: 'tunel', subtype: 'write-grant-outcome', operation_id: 'grant-op-1', outcome: 'effective',
    generation: 'generation-4', revision: 'desired-r5',
  })[0]!;
  expect(effective.kind).toBe('grantOutcome');
  const row = traceRow(effective, 1_700_000_000_000, CTX);
  expect(row.getAttribute('data-grant-outcome')).toBe('effective');
  expect(row.querySelector('[data-grant-effective-revision]')?.textContent)
    .toBe('Registered effective authority revision: desired-r5.');

  const malformed = toTraceItems({
    type: 'tunel', subtype: 'write-grant-outcome', operation_id: 'grant-op-1', outcome: 'effective',
  })[0]!;
  expect(malformed.kind).toBe('raw');
});

test('rollback, stop, and expiry outcomes retain exact status without claiming requested success', () => {
  for (const outcome of ['rolled-back', 'stopped', 'expired']) {
    const item = toTraceItems({
      type: 'tunel', subtype: 'write-grant-outcome', operation_id: 'grant-op-1', outcome,
      ...(outcome === 'rolled-back' ? { reason: 'harness-configuration-changed' } : {}),
    })[0]!;
    const row = traceRow(item, 1_700_000_000_000, CTX);
    expect(row.getAttribute('data-grant-outcome')).toBe(outcome);
    expect(row.textContent).not.toMatch(/requested.*effective/i);
  }
  const expired = traceRow(toTraceItems({
    type: 'tunel', subtype: 'write-grant-outcome', operation_id: 'grant-op-1', outcome: 'expired',
  })[0]!, 0, CTX);
  expect(expired.textContent).toContain('No approval was received; no authority changed.');
});

test('all durable write-grant phases and terminal outcomes preserve revision and failure truth', () => {
  const phases = [
    'approved-desired', 'stopping-old', 'starting-new', 'awaiting-registration',
    'rolling-back', 'failed',
  ];
  for (const phase of phases) {
    expect(toTraceItems({
      type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1', phase,
    })[0]).toMatchObject({ kind: 'grantPhase', operationId: 'grant-op-1', phase });
  }
  expect(toTraceItems({
    type: 'tunel', subtype: 'write-grant-outcome', operation_id: 'grant-op-1',
    outcome: 'effective', generation: 'generation-4', revision: 'desired-r5',
  })[0]).toMatchObject({
    kind: 'grantOutcome', outcome: 'effective', revision: 'desired-r5',
  });
  expect(toTraceItems({
    type: 'tunel', subtype: 'write-grant-phase', operation_id: 'grant-op-1',
    phase: 'rolling-back', reason: 'harness-configuration-changed',
  })[0]).toMatchObject({ kind: 'grantPhase', reason: 'harness-configuration-changed' });
});

test('text and two tool_use blocks become three items, in order', () => {
  const items = toTraceItems({
    type: 'assistant',
    message: {
      content: [
        { type: 'text', text: 'looking' },
        { type: 'tool_use', name: 'Read', input: { file_path: '/a/b.rs' } },
        { type: 'tool_use', name: 'Bash', input: { command: 'cargo test' } },
      ],
    },
  });
  expect(items.map((i) => i.kind)).toEqual(['text', 'tool', 'tool']);
  expect(items[1]).toMatchObject({ kind: 'tool', name: 'Read', summary: 'Read: /a/b.rs' });
  expect(items[2]).toMatchObject({ kind: 'tool', name: 'Bash', summary: 'Bash: cargo test' });
});

test('an unlisted tool falls back to the first string field', () => {
  const items = toTraceItems({
    type: 'assistant',
    message: { content: [{ type: 'tool_use', name: 'Mystery', input: { n: 3, why: 'because' } }] },
  });
  expect(items[0]).toMatchObject({ kind: 'tool', name: 'Mystery', summary: 'Mystery: because' });
});

test('a tool with no string field summarises as its bare name', () => {
  const items = toTraceItems({
    type: 'assistant',
    message: { content: [{ type: 'tool_use', name: 'Tick', input: { n: 3 } }] },
  });
  expect(items[0]).toMatchObject({ kind: 'tool', name: 'Tick', summary: 'Tick' });
});

test('a summary clips at 80 characters', () => {
  const long = 'x'.repeat(200);
  const items = toTraceItems({
    type: 'assistant',
    message: { content: [{ type: 'tool_use', name: 'Bash', input: { command: long } }] },
  });
  const summary = (items[0]! as { summary: string }).summary;
  // 'Bash: ' + 80 clipped characters.
  expect(summary.length).toBe('Bash: '.length + 80);
  expect(summary.endsWith('…')).toBe(true);
});

test('a Bash detail holds the real command, not its JSON encoding', () => {
  const items = toTraceItems({
    type: 'assistant',
    message: {
      content: [{ type: 'tool_use', name: 'Bash', input: { command: 'set -e\ncargo test', timeout: 60 } }],
    },
  });
  const detail = (items[0] as { detail: string }).detail;
  expect(detail).toContain('set -e\ncargo test');
  expect(detail).not.toContain('\\n');
  expect(detail).toContain('timeout: 60');
});

test('a tool_result becomes a tool item holding the whole result', () => {
  const items = toTraceItems({
    type: 'user',
    message: { content: [{ type: 'tool_result', content: 'line one\nline two' }] },
  });
  expect(items[0]).toMatchObject({ kind: 'tool', name: 'result', detail: 'line one\nline two' });
  expect((items[0] as { summary: string }).summary).toContain('line one');
});

test('a tool_result carrying blocks joins their text', () => {
  const items = toTraceItems({
    type: 'user',
    message: { content: [{ type: 'tool_result', content: [{ type: 'text', text: 'a' }, { type: 'text', text: 'b' }] }] },
  });
  expect((items[0] as { detail: string }).detail).toBe('a\nb');
});

test('does not announce a session on every turn', () => {
  // Measured against the real harness: one process fed two messages emitted
  // two of these, carrying the same session_id. It is a per-turn context
  // header, not news that a session began — rendered in the conversation it
  // reads as though the session restarted on every message.
  const items = toTraceItems({
    type: 'system', subtype: 'init', cwd: '/home/op/work', model: 'claude-opus-5',
  });
  expect(items).toEqual([]);
});

test('a system record with an unknown subtype is kept raw', () => {
  const items = toTraceItems({ type: 'system', subtype: 'something-new', detail: 1 });
  expect(items).toHaveLength(1);
  expect(items[0]!.kind).toBe('raw');
});

test('a result record becomes a result item', () => {
  const items = toTraceItems({ type: 'result', subtype: 'success', result: 'all done', duration_ms: 2500 });
  expect(items[0]!.kind).toBe('result');
  expect((items[0]! as { text: string }).text).toContain('all done');
  expect((items[0]! as { text: string }).text).toContain('2.5s');
});

test('a non-success result names its subtype', () => {
  const items = toTraceItems({ type: 'result', subtype: 'error_max_turns', result: 'gave up' });
  expect((items[0] as { text: string }).text).toContain('error_max_turns');
});

test('a withheld record becomes a note carrying its byte count', () => {
  const items = toTraceItems({ text: 'too large', omitted_bytes: 204830 });
  expect(items).toEqual([{ kind: 'note', text: 'too large', omittedBytes: 204830 }]);
});

test('a withheld record with no text still explains itself', () => {
  const items = toTraceItems({ omitted_bytes: 99000 });
  expect(items[0]).toMatchObject({ kind: 'note', omittedBytes: 99000 });
  expect((items[0] as { text: string }).text).toBe('Too large to show here (99000 bytes). It is kept in full.');
});

// The guarantee the whole design rests on: nothing vanishes.
test('an unrecognised record yields exactly one raw item holding its JSON', () => {
  const record = { type: 'something_new', payload: { a: 1 } };
  const items = toTraceItems(record);
  expect(items).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
});

test('a message whose content array yields no items is kept raw, not dropped', () => {
  const record = { type: 'assistant', message: { content: [] } };
  expect(toTraceItems(record)).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
});

test('an unknown content block is kept raw alongside its siblings', () => {
  const items = toTraceItems({
    type: 'assistant',
    message: { content: [{ type: 'text', text: 'hi' }, { type: 'thinking_v2', data: 7 }] },
  });
  expect(items.map((i) => i.kind)).toEqual(['text', 'raw']);
});

test('a message with no content array is kept raw', () => {
  const record = { type: 'assistant', message: {} };
  expect(toTraceItems(record)).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
});

test('a non-object body is kept raw', () => {
  expect(toTraceItems('a bare string')).toEqual([{ kind: 'raw', text: '"a bare string"' }]);
  expect(toTraceItems(null)).toEqual([{ kind: 'raw', text: 'null' }]);
});

test('does not attribute a record the harness injected to the operator', () => {
  // A skill's body arrives as a user record with text blocks — the same shape
  // as a message the operator typed. Only the control plane knows which is
  // which, because it writes its own with the marker below.
  const injected = toTraceItems({
    type: 'user',
    message: { role: 'user', content: [{ type: 'text', text: 'name: some-skill\nuse when...' }] },
  });
  expect(injected.every((i) => !(i.kind === 'text' && i.role === 'user'))).toBe(true);
  expect(injected).toEqual([
    {
      kind: 'tool',
      name: 'context',
      summary: 'context: name: some-skill',
      detail: 'name: some-skill\nuse when...',
    },
  ]);

  const typed = toTraceItems({
    type: 'user',
    tunel_origin: 'operator',
    message: { role: 'user', content: [{ type: 'text', text: 'are you there' }] },
  });
  expect(typed.some((i) => i.kind === 'text' && i.role === 'user')).toBe(true);
  expect(typed).toEqual([{ kind: 'text', role: 'user', text: 'are you there' }]);
});

test('a permission request becomes an approval item', () => {
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash',
    display_name: 'Bash', description: 'Say hi', reason: 'rule',
    card: { card: 'permission', input: { command: 'echo hi' } }, suggestions: [],
  });
  expect(items).toEqual([{
    kind: 'approval', requestId: 'r1', toolName: 'Bash', displayName: 'Bash',
    description: 'Say hi', reason: 'rule',
    card: { card: 'permission', input: { command: 'echo hi' } }, suggestions: [],
  }]);
});

test('a plan request keeps its markdown', () => {
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r2', tool_name: 'ExitPlanMode',
    display_name: 'ExitPlanMode', description: null, reason: null,
    card: { card: 'plan', plan: '# Steps\n\n1. do it' }, suggestions: [],
  });
  expect(items[0]).toMatchObject({ kind: 'approval', card: { card: 'plan', plan: '# Steps\n\n1. do it' } });
});

test('a question request keeps every option and its description', () => {
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r3', tool_name: 'AskUserQuestion',
    display_name: 'AskUserQuestion', description: null, reason: null,
    card: {
      card: 'question',
      questions: [{
        header: 'Indentation', question: 'Tabs or spaces?', multi_select: false,
        options: [
          { label: 'Tabs', description: 'Tab characters' },
          { label: 'Spaces', description: 'Space characters' },
        ],
      }],
    },
    suggestions: [],
  });
  const item = items[0] as { kind: string; card: { questions: unknown[] } };
  expect(item.kind).toBe('approval');
  expect(item.card).toEqual({
    card: 'question',
    questions: [{
      header: 'Indentation', question: 'Tabs or spaces?', multiSelect: false, isOther: false,
      // The card this fixture is built from is one the store already holds:
      // the control plane skips `is_secret` on the wire when it is false, so
      // an unremarkable question carries no such field and must still read as
      // a question nobody needs hidden.
      isSecret: false,
      options: [
        { label: 'Tabs', description: 'Tab characters' },
        { label: 'Spaces', description: 'Space characters' },
      ],
    }],
  });
});

// A question the harness wants a hidden answer to. What the card does with it
// is `test/views/approval.test.ts`'s business; what matters here is that the
// fact survives the one validator that decides whether a card is drawn at all.
test('a question marked secret keeps that fact through validation', () => {
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r3s', tool_name: 'requestUserInput',
    display_name: 'Question', description: null, reason: null,
    card: {
      card: 'question',
      // `options` is a `Vec` on the wire, so an option-less question carries
      // an empty array rather than a null; `header` and `multi_select` are
      // absent, which is the shape a card stored before either field existed
      // still has.
      questions: [{ question: 'Paste the deploy token', is_secret: true, options: [] }],
    },
    suggestions: [],
  });
  expect(items[0]).toMatchObject({
    kind: 'approval',
    card: { card: 'question', questions: [{ question: 'Paste the deploy token', isSecret: true, options: [] }] },
  });
});

// A card whose `is_secret` is not a boolean is not a card this build can read
// the secrecy of, and a question drawn with the field defaulted to `false`
// would echo on screen an answer the harness asked to have hidden. The whole
// record falls to raw rather than being drawn with a guess in it.
test('a question whose secrecy is not a boolean is kept raw, not defaulted', () => {
  const record = {
    type: 'tunel', subtype: 'approval_request', request_id: 'r3x', tool_name: 'requestUserInput',
    display_name: 'Question', description: null, reason: null,
    card: {
      card: 'question',
      questions: [{ question: 'Paste the deploy token', is_secret: 'yes', options: [] }],
    },
    suggestions: [],
  };
  expect(toTraceItems(record)).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
});

test('a request whose card is missing or malformed is kept raw, not a broken card', () => {
  const missing = {
    type: 'tunel', subtype: 'approval_request', request_id: 'r4', tool_name: 'Bash',
    display_name: 'Bash', description: null, reason: null, suggestions: [],
  };
  expect(toTraceItems(missing)).toEqual([{ kind: 'raw', text: JSON.stringify(missing) }]);

  const badCard = {
    type: 'tunel', subtype: 'approval_request', request_id: 'r5', tool_name: 'Bash',
    display_name: 'Bash', description: null, reason: null,
    card: { card: 'permission' }, // no `input`
    suggestions: [],
  };
  expect(toTraceItems(badCard)).toEqual([{ kind: 'raw', text: JSON.stringify(badCard) }]);

  const unknownCard = {
    type: 'tunel', subtype: 'approval_request', request_id: 'r6', tool_name: 'Bash',
    display_name: 'Bash', description: null, reason: null,
    card: { card: 'mystery' },
    suggestions: [],
  };
  expect(toTraceItems(unknownCard)).toEqual([{ kind: 'raw', text: JSON.stringify(unknownCard) }]);

  const badPlan = {
    type: 'tunel', subtype: 'approval_request', request_id: 'r7', tool_name: 'ExitPlanMode',
    display_name: 'ExitPlanMode', description: null, reason: null,
    card: { card: 'plan', plan: 7 },
    suggestions: [],
  };
  expect(toTraceItems(badPlan)).toEqual([{ kind: 'raw', text: JSON.stringify(badPlan) }]);
});

test('a resolved record becomes an approvalResolved item', () => {
  const allowed = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'allowed',
    suggestion_applied: true,
  });
  expect(allowed).toEqual([
    { kind: 'approvalResolved', requestId: 'r1', outcome: 'allowed', suggestionApplied: true },
  ]);

  const answered = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered', reply: 'Spaces',
  });
  expect(answered).toEqual([{ kind: 'approvalResolved', requestId: 'r1', outcome: 'answered', reply: 'Spaces' }]);
});

// The flag the record carries when a secret answer was kept out of the trace.
// It was written by the control plane, stored, and then thrown away here — so
// the row that draws the resolution had nothing to say it with, and the
// withheld answer read exactly like an answer of no words at all.
test('a resolved record says when the answer was kept out of the trace', () => {
  const withheld = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered',
    answer_withheld: true,
  });
  expect(withheld).toEqual([
    { kind: 'approvalResolved', requestId: 'r1', outcome: 'answered', answerWithheld: true },
  ]);
});

// Read only where it is a boolean, like `suggestion_applied` beside it: a
// malformed flag is no information about what was withheld, and no information
// draws nothing rather than costing the outcome the record exists to carry.
test('a withheld flag that is not a boolean costs the footnote and not the record', () => {
  expect(toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered',
    answer_withheld: 'yes',
  })).toEqual([{ kind: 'approvalResolved', requestId: 'r1', outcome: 'answered' }]);
});

// The operator's own words about the card. Written into the record by their
// own choice — a note belongs to no question, so nothing can decide it was
// meant to be secret — and it reaches the row only if the parse keeps it.
test('a resolved record carries the note the operator left', () => {
  const [item] = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered',
    reply: 'Postgres', note: 'neither — use the existing one',
  });
  expect(item).toEqual({
    kind: 'approvalResolved', requestId: 'r1', outcome: 'answered', reply: 'Postgres',
    note: 'neither — use the existing one',
  });
});

test('a note that is not a string costs the note and not the record', () => {
  expect(toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered',
    reply: 'Postgres', note: 7,
  })).toEqual([
    { kind: 'approvalResolved', requestId: 'r1', outcome: 'answered', reply: 'Postgres' },
  ]);
});

test('a resolved record with an unrecognised outcome is kept raw', () => {
  const record = { type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'mystery' };
  expect(toTraceItems(record)).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
});

test('an unrecognised tunel subtype is kept raw', () => {
  const record = { type: 'tunel', subtype: 'something_new', request_id: 'r1' };
  expect(toTraceItems(record)).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
});

test('a setMode suggestion is labelled from its own contents', () => {
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash',
    display_name: 'Bash', description: null, reason: null,
    card: { card: 'permission', input: {} },
    suggestions: [{ type: 'setMode', mode: 'acceptEdits', destination: 'session' }],
  });
  const item = items[0] as { suggestions: { label: string; raw: unknown }[] };
  expect(item.suggestions).toHaveLength(1);
  expect(item.suggestions[0]!.label).toMatch(/edits.*session/i);
  expect(item.suggestions[0]!.raw).toEqual({ type: 'setMode', mode: 'acceptEdits', destination: 'session' });
});

test('an addRules suggestion is labelled from the rule content', () => {
  const sugg = {
    type: 'addRules', rules: [{ toolName: 'Bash', ruleContent: '*' }],
    behavior: 'allow', destination: 'localSettings',
  };
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash',
    display_name: 'Bash', description: null, reason: null,
    card: { card: 'permission', input: {} },
    suggestions: [sugg],
  });
  const item = items[0] as { suggestions: { label: string; raw: unknown }[] };
  expect(item.suggestions[0]!.label).toContain('Bash');
  expect(item.suggestions[0]!.label).toContain('*');
  expect(item.suggestions[0]!.raw).toEqual(sugg);
});

test('an unrecognised suggestion shape falls back to a generic label rather than being dropped', () => {
  const sugg = { type: 'somethingElse', weird: true };
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash',
    display_name: 'Bash', description: null, reason: null,
    card: { card: 'permission', input: {} },
    suggestions: [sugg],
  });
  const item = items[0] as { suggestions: { label: string; raw: unknown }[] };
  expect(item.suggestions).toHaveLength(1);
  expect(item.suggestions[0]!.label.length).toBeGreaterThan(0);
  expect(item.suggestions[0]!.raw).toEqual(sugg);
});

// The control plane's own record of the session's life, not something a
// harness said. The subtypes are minted by `MarkKind::as_subtype`
// (`crates/tunel-cp/src/lifecycle.rs`) and drained into the trace by the
// daemon; what each one *means* is the marks table in that same file, and the
// words below are read against it rather than guessed from the subtype.
//
// Asserted here at the unit level as well as in the walkthrough because the
// walkthrough proves a marker reaches a screen, not what each of the seven
// says on its own — and five of the seven need a transition the walkthrough
// cannot cheaply produce.

/** Every subtype, with what a reader should be told and how the row is
 *  registered — filled dot for a session that is up afterwards, hollow for one
 *  that is not, and the halt colour for the one that is neither. The table is
 *  duplicated from the source deliberately: a test that imported the same
 *  table it is checking would pass on any wording at all. */
const MARKS: [string, { tone: string; label: string; detail?: string }][] = [
  ['handed_off', {
    tone: 'ended',
    label: 'Handed off to a terminal',
    detail: 'Anything said there is not recorded here until it is picked back up.',
  }],
  ['picked_up', { tone: 'live', label: 'Picked back up from the terminal' }],
  ['resumed', { tone: 'live', label: 'Resumed' }],
  ['interrupted', { tone: 'live', label: 'Interrupted to be relaunched' }],
  ['stopped', { tone: 'ended', label: 'Stopped' }],
  ['exited', { tone: 'ended', label: 'Ended on its own' }],
  ['unreachable', { tone: 'lost', label: 'Contact lost' }],
];

test.each(MARKS)('the %s mark reads as its own boundary, not as something said', (subtype, want) => {
  const items = toTraceItems({ type: 'tunel', subtype, state_since: 1_700_000_000_000 });
  expect(items).toEqual([{
    kind: 'lifecycle',
    mark: subtype,
    tone: want.tone,
    label: want.label,
    ...(want.detail !== undefined ? { detail: want.detail } : {}),
    at: 1_700_000_000_000,
  }]);
});

// The two marks that already existed before the control plane recorded them as
// obligations, in the exact shape the old daemon wrote — subtype and nothing
// else. These records are in live traces on the server right now, and they
// outlive the code that wrote them, so a build that dropped them would put a
// hole back in exactly the conversations the markers were added to explain.
test.each(['handed_off', 'picked_up'])(
  'a stored %s record from before the transition carried its own time still reads',
  (subtype) => {
    const items = toTraceItems({ type: 'tunel', subtype });
    const item = items[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
    expect(item.kind).toBe('lifecycle');
    expect(item.mark).toBe(subtype);
    // No time of its own, so the view falls back to the frame's.
    expect(item.at).toBeUndefined();
  },
);

test('a lifecycle mark carries the reason the control plane gave for it', () => {
  const items = toTraceItems({
    type: 'tunel',
    subtype: 'unreachable',
    state_since: 42,
    reason: "this resident's connection ended and its process could not be confirmed gone",
  });
  const item = items[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
  expect(item.reason).toBe(
    "this resident's connection ended and its process could not be confirmed gone",
  );
});

// The namespace is shared, and the approval subtypes were in it first.
test('the approval subtypes are not swallowed by the lifecycle arm', () => {
  const request = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash',
    display_name: 'Bash', description: null, reason: null,
    card: { card: 'permission', input: {} }, suggestions: [],
  });
  expect(request[0]!.kind).toBe('approval');
  const resolved = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'allowed',
  });
  expect(resolved[0]!.kind).toBe('approvalResolved');
});

// The `raw` arm is the point of the design rather than its fallback: a subtype
// a later server invents must appear, unstyled, rather than vanish from a view
// whose whole job is to be complete.
test('a subtype this build does not know stays visible as a raw record', () => {
  const items = toTraceItems({ type: 'tunel', subtype: 'teleported', state_since: 1 });
  expect(items[0]!.kind).toBe('raw');
});

test('a typed spawn outcome carries a compact child link and preserves its raw envelope', () => {
  const envelope = {
    type: 'tunel', subtype: 'spawn_outcome', event_id: 'e1', operation_id: 'op1',
    result: 'launched', child_id: 'child-1',
  };
  expect(toTraceItems(envelope)).toEqual([{
    kind: 'spawnOutcome', result: 'launched', eventId: 'e1', operationId: 'op1',
    childId: 'child-1', raw: envelope,
  }]);
});

test('malformed spawn outcomes remain inspectable raw evidence rather than guessed links', () => {
  const malformed = {
    type: 'tunel', subtype: 'spawn_outcome', event_id: 'e1', operation_id: 'op1',
    result: 'launched', child_id: 7,
  };
  expect(toTraceItems(malformed)).toEqual([{ kind: 'raw', text: JSON.stringify(malformed) }]);
});

test('spawn outcome child link opens through the parent route and raw envelope is inspectable', () => {
  const onOpenSpawnedChild = vi.fn();
  const body = {
    type: 'tunel', subtype: 'spawn_outcome', event_id: 'e2', operation_id: 'op2',
    result: 'launched', child_id: 'child-2',
  };
  const item = toTraceItems(body)[0]!;
  const row = traceRow(item, 1, {
    ...CTX, h: { onOpenSpawnedChild } as unknown as TraceContext['h'], modelId: 'parent-2',
  });
  const link = row.querySelector('[data-open-spawned-child]') as HTMLButtonElement | null;
  expect(link?.getAttribute('aria-label')).toBe('Open child-2');
  expect(link?.textContent).toBe('Open child-2');
  link?.click();
  expect(onOpenSpawnedChild).toHaveBeenCalledWith('parent-2', 'child-2');
  const raw = row.querySelector('[data-spawn-envelope]') as HTMLPreElement | null;
  expect(raw?.textContent).toBe(JSON.stringify(body, null, 2));
});

test('parent native collaboration stays a compact Spawned link, never child text bubbles', () => {
  const onOpenSpawnedPane = vi.fn();
  for (const type of ['subAgentActivity', 'collabAgentToolCall']) {
    const body = { threadId: 'parent-thread', item: { type, id: 'call-1',
      agentThreadId: 'child-thread', receiverThreadIds: ['child-thread'], result: 'child-only words' } };
    const items = toTraceItems(body, 'codex');
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({ kind: 'nativeDelegation', itemId: 'call-1', childIds: [] });
    const row = traceRow(items[0]!, 1, { ...CTX, h: { onOpenSpawnedPane } as unknown as TraceContext['h'] });
    expect(row.querySelector('.tbubble')).toBeNull();
    expect(row.querySelector('details')?.open).toBe(false);
    expect(row.querySelector('pre')?.textContent).toContain('child-only words');
    (row.querySelector('[data-native-spawned-link]') as HTMLButtonElement).click();
    expect(onOpenSpawnedPane).toHaveBeenCalledWith(CTX.modelId);
  }
});

test('structured Codex collaboration messages never render as parent conversation bubbles', () => {
  const onOpenSpawnedPane = vi.fn();
  const body = { threadId: 'parent-thread', item: {
    id: 'relay-item', type: 'agentMessage', author: '/root/child', recipient: '/root',
    content: [{ type: 'text', text: 'child report' }],
  } };
  const items = toTraceItems(body, 'codex');
  expect(items).toHaveLength(1);
  expect(items[0]).toMatchObject({ kind: 'nativeDelegation', itemId: 'relay-item', childIds: [] });
  const row = traceRow(items[0]!, 1, { ...CTX, h: { onOpenSpawnedPane } as unknown as TraceContext['h'] });
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.querySelector('details')?.open).toBe(false);
  expect(row.querySelector('pre')?.textContent).toContain('child report');
  (row.querySelector('[data-native-spawned-link]') as HTMLButtonElement).click();
  expect(onOpenSpawnedPane).toHaveBeenCalledWith(CTX.modelId);

  expect(toTraceItems({ item: {
    id: 'ordinary-answer', type: 'agentMessage', text: 'ordinary parent answer',
  } }, 'codex')).toEqual([{ kind: 'text', role: 'assistant', text: 'ordinary parent answer' }]);
});

test('verified native delegation links use exact child IDs and immediate parent route', () => {
  const onOpenSpawnedChild = vi.fn();
  const body = { type: 'tunel', subtype: 'native_delegation', item_id: 'activity-1',
    child_ids: ['native-grandchild'], thread_ids: ['grandchild-thread'], raw: { item: { type: 'subAgentActivity' } } };
  const item = toTraceItems(body, 'codex')[0]!;
  expect(item).toMatchObject({ kind: 'nativeDelegation', childIds: ['native-grandchild'] });
  const row = traceRow(item, 1, { ...CTX, modelId: 'native-parent', h: { onOpenSpawnedChild } as unknown as TraceContext['h'] });
  (row.querySelector('[data-open-spawned-child]') as HTMLButtonElement).click();
  expect(onOpenSpawnedChild).toHaveBeenCalledWith('native-parent', 'native-grandchild');
});

test('durably attributed Codex history renders the child item inside its receipt envelope', () => {
  const body = { event_id: 'receipt-1', raw: { method: 'native/history', params: {
    threadId: 'child', turnId: 'turn', item: { id: 'item', type: 'agentMessage', content: [{ type: 'text', text: 'child only' }] },
  } } };
  expect(toTraceItems(body, 'codex')).toEqual([{ kind: 'text', role: 'assistant', text: 'child only' }]);
});

const claudeChildHistory = (itemOver: Record<string, unknown> = {}, envelopeOver: Record<string, unknown> = {}) => ({
  event_id: 'receipt-claude-1',
  raw: { method: 'native/claude-history', params: {
    sessionId: 'owner-session-1', agentId: 'native-agent-1',
    item: {
      type: 'assistant', uuid: 'record-uuid-1', sessionId: 'owner-session-1',
      agentId: 'native-agent-1', isSidechain: true,
      message: { role: 'assistant', content: [{ type: 'text', text: 'child transcript only' }] },
      ...itemOver,
    },
  } },
  ...envelopeOver,
});

test('verified native Claude sidechain history uses the Claude parser and keeps its receipt inspectable', () => {
  const body = claudeChildHistory();
  const [item] = toTraceItems(body);
  expect(item).toMatchObject({
    kind: 'nativeClaudeHistory',
    items: [{ kind: 'text', role: 'assistant', text: 'child transcript only' }],
    source: body,
  });
  const row = traceRow(item!, 1, CTX);
  expect(row.getAttribute('data-native-claude-history')).toBe('');
  expect(row.querySelector('.tbubble')?.textContent).toBe('child transcript only');
  expect(row.querySelector('[data-claude-history-source] pre')?.textContent)
    .toBe(JSON.stringify(body, null, 2));
  expect(row.querySelector('[data-approval]')).toBeNull();
});

test('native Claude sidechain user records keep the existing context classification', () => {
  const body = claudeChildHistory({
    type: 'user',
    message: { role: 'user', content: [{ type: 'text', text: 'child tool context' }] },
  });
  const [history] = toTraceItems(body);
  expect(history).toMatchObject({ kind: 'nativeClaudeHistory', items: [{
    kind: 'tool', name: 'context', summary: 'context: child tool context',
  }] });
  const row = traceRow(history!, 1, CTX);
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.querySelector('.toolname')?.textContent).toBe('context');
});

test.each([
  ['owner session mismatch', claudeChildHistory({ sessionId: 'other-session' })],
  ['native agent mismatch', claudeChildHistory({ agentId: 'other-agent' })],
  ['not a sidechain', claudeChildHistory({ isSidechain: false })],
  ['unrecognized Claude record role', claudeChildHistory({ type: 'agentMessage' })],
  ['missing record uuid', claudeChildHistory({ uuid: undefined })],
  ['empty owner session', claudeChildHistory({}, { raw: { method: 'native/claude-history', params: {
    sessionId: ' ', agentId: 'native-agent-1', item: claudeChildHistory().raw.params.item,
  } } })],
  ['empty native agent', claudeChildHistory({}, { raw: { method: 'native/claude-history', params: {
    sessionId: 'owner-session-1', agentId: '', item: claudeChildHistory().raw.params.item,
  } } })],
  ['missing receipt id', claudeChildHistory({}, { event_id: undefined })],
] as const)('malformed native Claude history (%s) stays raw and cannot create conversation or approval UI', (_reason, body) => {
  const [item] = toTraceItems(body);
  expect(item).toEqual({ kind: 'raw', text: JSON.stringify(body) });
  const row = traceRow(item!, 1, CTX);
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.querySelector('[data-approval]')).toBeNull();
});

test('Claude-looking sidechain data without the typed native history method stays raw', () => {
  const body = claudeChildHistory({}, { raw: {
    method: 'other/history', params: claudeChildHistory().raw.params,
  } });
  expect(toTraceItems(body)).toEqual([{ kind: 'raw', text: JSON.stringify(body) }]);
});

// A record whose `state_since` is not a number is still a boundary that
// happened; only its time is unreadable. Falling the whole record to `raw`
// over a bad field would lose the account to protect the clock.
test('a marker with an unreadable time is still a marker', () => {
  const items = toTraceItems({ type: 'tunel', subtype: 'stopped', state_since: 'lunchtime' });
  const item = items[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
  expect(item.kind).toBe('lifecycle');
  expect(item.at).toBeUndefined();
});

const CTX: TraceContext = {
  modelId: 'm-1', h: {} as TraceContext['h'], stateWord: 'running',
  settled: new Map(), offeredRule: new Set(), chosen: new Map(),
  display: { formatMessages: true, thinkingAnimation: true },
};

const lifecycleRow = (body: Record<string, unknown>, ts = 0): HTMLElement =>
  traceRow(toTraceItems(body)[0]!, ts, CTX);

// The drawing, not the item. "The session stopped and was picked up" has to be
// readable at a glance and must not read as two more things somebody said —
// which is what the note bubble these replaced did read as, sitting in the same
// column as the conversation in the same shape as a remark.
test('a lifecycle mark is drawn as a rule across the conversation, not as a bubble', () => {
  const row = lifecycleRow({ type: 'tunel', subtype: 'stopped', state_since: 0 });
  expect(row.className).toContain('lifemark');
  expect(row.querySelector('.lifemark-line .rule')).not.toBeNull();
  // Not a bubble, and not in the two roles a bubble can have. A row that grew
  // a `.tbubble` would be back in the column of things that were said.
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.getAttribute('data-role')).toBeNull();
});

test('the row names its subtype, so what it is can be read without parsing the prose', () => {
  const row = lifecycleRow({ type: 'tunel', subtype: 'exited', state_since: 0 });
  expect(row.getAttribute('data-lifecycle')).toBe('exited');
  expect(row.getAttribute('data-line')).toBe('');
});

// The boundary's own time, which is the point of the server carrying
// `state_since`: the frame is stamped when the marker was written down, and an
// obligation queued by a one-shot process can be discharged a daemon restart
// later.
test('the time shown is when the boundary happened, not when it was written down', () => {
  const boundary = new Date(2026, 7, 14, 9, 5).getTime();
  const written = new Date(2026, 7, 14, 17, 40).getTime();
  const row = lifecycleRow({ type: 'tunel', subtype: 'stopped', state_since: boundary }, written);
  expect(row.textContent).toContain('09:05');
  expect(row.textContent).not.toContain('17:40');
});

test('a marker with no time of its own falls back to the frame it arrived on', () => {
  const written = new Date(2026, 7, 14, 17, 40).getTime();
  const row = lifecycleRow({ type: 'tunel', subtype: 'handed_off' }, written);
  expect(row.textContent).toContain('17:40');
});

// The only account the operator gets of a transition they did not choose.
test('the reason is on the row, not only in the record', () => {
  const row = lifecycleRow({
    type: 'tunel', subtype: 'stopped', state_since: 0,
    reason: 'this resident was launched but never connected, and its process is gone',
  });
  const why = row.querySelector('[data-lifecycle-reason]');
  expect(why?.textContent).toBe(
    'this resident was launched but never connected, and its process is gone',
  );
});

test('a mark nobody explained draws no empty explanation', () => {
  const row = lifecycleRow({ type: 'tunel', subtype: 'stopped', state_since: 0 });
  expect(row.querySelector('[data-lifecycle-reason]')).toBeNull();
});

// Ended and up differ by shape as well as by colour, the same way the state
// pill's dot does — colour alone is not something every reader has.
test.each([
  ['resumed', false],
  ['stopped', true],
  ['unreachable', true],
])('the %s mark draws a dot the state pill vocabulary already means', (subtype, hollow) => {
  const row = lifecycleRow({ type: 'tunel', subtype, state_since: 0 });
  const dot = row.querySelector('.dot') as HTMLElement;
  expect(dot).not.toBeNull();
  expect(dot.className.includes('is-hollow')).toBe(hollow);
});

// A death nothing could confirm is not a death. It is the one mark that asks
// the operator to go and look at the machine, and it is registered apart from
// the ends that were chosen.
test('a resident nobody could confirm down is drawn apart from one that stopped', () => {
  const lost = lifecycleRow({ type: 'tunel', subtype: 'unreachable', state_since: 0 });
  const ended = lifecycleRow({ type: 'tunel', subtype: 'stopped', state_since: 0 });
  expect(lost.className).toContain('is-lost');
  expect(ended.className).not.toContain('is-lost');
});

// ---------- a command that was refused at the wire ----------
//
// The eighth subtype the control plane can write, and the only one that is not
// a transition: nothing about the session changed, a command aimed at it was
// turned away before it ran. The record carries two machine words and no
// sentence at all — deliberately, because a parser's error string names the
// offending field and on an unknown field that name *is* the sender's bytes —
// so every word a person reads here is the app's own.
//
// The shape below is the one `marker_body` writes
// (`crates/tunel-cp/src/daemon/held_import.rs`), not one invented for the test.

/** A refusal record as the control plane writes it. */
const refused = (over: Record<string, unknown> = {}): Record<string, unknown> => ({
  type: 'tunel',
  subtype: 'refused',
  command: 'stop',
  because: 'missing_field',
  state_since: 1_755_000_000_000,
  ...over,
});

const refusedRow = (body: Record<string, unknown>, ts = 0): HTMLElement =>
  traceRow(toTraceItems(body)[0]!, ts, CTX);

test('a refused command is a mark on the session, composed from the two words', () => {
  const items = toTraceItems(refused());
  expect(items).toEqual([{
    kind: 'lifecycle',
    mark: 'refused',
    tone: 'unchanged',
    label: 'REFUSED',
    detail: 'Stop — something it needs was missing',
    at: 1_755_000_000_000,
  }]);
});

/** Each command word and the word the operator is shown for it. Duplicated
 *  from the source deliberately, for the reason `MARKS` is: a test that
 *  imported the table it is checking would pass on any wording at all. */
const COMMANDS: [string, string][] = [
  ['dictate_begin', 'Dictate'],
  ['stop', 'Stop'],
  ['launch', 'Launch'],
  ['resume', 'Pick up'],
  ['forget', 'Remove'],
  ['approval_response', 'Answer'],
  ['chat', 'Message'],
  ['notify', 'Alerts'],
  // A deploy command names no session on the frame it was refused from, but
  // the boundary resolves a `model_id` from the envelope generically — see
  // `RefusedCommand`'s own doc comment — so one of these two can, in
  // principle, land inside a real session's trace rather than only among the
  // homeless refusals `model/refusals.ts` collects.
  ['deploy_response', 'Answer deploy'],
  ['deploy_enroll', 'Enroll deploy key'],
  ['preview', 'Preview'],
  ['compact', 'Compact'],
  ['set_harness_model', 'Switch model'],
  // "Remove" is already `forget`, which removes a session; this removes a
  // phone, and the bare word would name neither.
  ['revoke_device', 'Remove device'],
];

test.each(COMMANDS)('a refused %s says which command it was, in the phone’s own words', (command, word) => {
  const row = refusedRow(refused({ command }));
  expect(row.querySelector('.lifemark-said')?.textContent).toBe(
    `${word} — something it needs was missing`,
  );
  // The machine word never reaches the screen; it is what the app reads, not
  // what the operator does.
  expect(row.textContent).not.toContain(command);
});

const REASONS: [string, string][] = [
  ['missing_field', 'something it needs was missing'],
  ['wrong_type', 'a value was of the wrong kind'],
  ['unknown_field', 'it carried a field this server does not know'],
  ['unknown_action', 'it named something this server cannot do'],
  ['malformed', 'it could not be read at all'],
  // The three below are the exception to the rule the other five keep: they
  // name something a second action fixes, so they say what it is. The wording
  // is the operator's own, approved as written, and is duplicated here for the
  // reason the whole table is — a test reading the table it checks would pass
  // on any rewording at all, which is precisely what must not happen to these.
  ['unknown_model', 'it named a session this server is not running — start it again'],
  ['stale', 'it was signed too long ago — send it again'],
  ['replayed', 'it had already been carried out once'],
];

test.each(REASONS)('a refusal for %s says why in a sentence, not in a machine word', (because, sentence) => {
  const row = refusedRow(refused({ because }));
  expect(row.querySelector('.lifemark-said')?.textContent).toBe(`Stop — ${sentence}`);
  expect(row.textContent).not.toContain(because);
});

// A later server may refuse a command, or refuse for a reason, this build has
// never heard of. Rendering the word it sent would put an unvetted string on
// the screen — and on an unknown field that string is the sender's own bytes,
// which is the one thing the record shape exists to keep out of the trace.
test('a command word this build does not know is described, never quoted', () => {
  const row = refusedRow(refused({ command: 'reboot' }));
  expect(row.textContent).not.toContain('reboot');
  expect(row.querySelector('.lifemark-said')?.textContent).toBe(
    'A command this build does not know — something it needs was missing',
  );
});

test('a reason this build does not know is described, never quoted', () => {
  const row = refusedRow(refused({ because: 'cosmic_ray' }));
  expect(row.textContent).not.toContain('cosmic_ray');
  expect(row.querySelector('.lifemark-said')?.textContent).toBe(
    'Stop — it was refused for a reason this build does not know',
  );
});

// Neither word is a name off `Object.prototype`. A record whose `because` is
// `toString` must read as a word nobody knows, not as a function.
test('a word that names something on the prototype chain is still just an unknown word', () => {
  const row = refusedRow(refused({ command: 'constructor', because: 'toString' }));
  expect(row.querySelector('.lifemark-said')?.textContent).toBe(
    'A command this build does not know — it was refused for a reason this build does not know',
  );
});

// The leniency split the other marks make, made here for the same reason and
// in the other direction: a lifecycle mark's whole content is its subtype, so
// a bad field costs a clock reading. A refusal's content *is* the two words,
// and with neither of them there is nothing to tell the operator — so the
// record stays visible as itself rather than as a rule that says nothing.
test('a refusal missing the words it is made of stays visible as a raw record', () => {
  expect(toTraceItems({ type: 'tunel', subtype: 'refused', state_since: 1 })[0]!.kind).toBe('raw');
  expect(toTraceItems(refused({ command: 7 }))[0]!.kind).toBe('raw');
  expect(toTraceItems(refused({ because: null }))[0]!.kind).toBe('raw');
});

test('a refusal with an unreadable time is still a refusal', () => {
  const item = toTraceItems(refused({ state_since: 'lunchtime' }))[0] as Extract<
    TraceItem,
    { kind: 'lifecycle' }
  >;
  expect(item.kind).toBe('lifecycle');
  expect(item.at).toBeUndefined();
});

// The drawing. A refusal is something that happened to the session, so it cuts
// the conversation the way the other marks do rather than sitting in the column
// of things that were said.
test('a refusal is drawn as a rule across the conversation, not as a bubble', () => {
  const row = refusedRow(refused());
  expect(row.className).toContain('lifemark');
  expect(row.querySelector('.lifemark-line .rule')).not.toBeNull();
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.getAttribute('data-role')).toBeNull();
});

test('the refusal row names its subtype, and the rule says REFUSED', () => {
  const row = refusedRow(refused());
  expect(row.getAttribute('data-lifecycle')).toBe('refused');
  expect(row.querySelector('.eyebrow')?.textContent).toContain('REFUSED');
});

// Nothing about the session changed, so the mark must not be drawn in the
// register that means "and it is up" — nor in the one that asks the operator to
// go and look at the machine.
test('a refusal claims nothing about whether the session is still up', () => {
  const row = refusedRow(refused());
  expect((row.querySelector('.dot') as HTMLElement).className).toContain('is-hollow');
  expect(row.className).not.toContain('is-lost');
  // Nor filed among the ends. The two draw alike today, so this is a claim
  // about the register the row is in rather than about a pixel — and the
  // register is what a later stylesheet would colour.
  expect(row.className).not.toContain('is-ended');
  expect(row.className).toContain('is-unchanged');
});

test('the time on a refusal is when it was refused, not when it was written down', () => {
  const at = new Date(2026, 7, 14, 9, 14).getTime();
  const written = new Date(2026, 7, 14, 17, 40).getTime();
  const row = refusedRow(refused({ state_since: at }), written);
  expect(row.textContent).toContain('09:14');
  expect(row.textContent).not.toContain('17:40');
});

test('a refusal with no time of its own falls back to the frame it arrived on', () => {
  const written = new Date(2026, 7, 14, 17, 40).getTime();
  const row = refusedRow(refused({ state_since: undefined }), written);
  expect(row.textContent).toContain('17:40');
});

// ---------- what was said at a keyboard, carried across afterwards ----------
//
// A session stopped from the phone and carried on in a terminal writes to the
// harness's own transcript and to nothing this tunnel can see. The control
// plane reads that file back at pick-up (`crates/tunel-cp/src/daemon/
// transcript.rs`) and files what it finds as records of their own kind. The
// whole point of the separate kind is that a reader — a person or an agent —
// can tell what this tunnel *watched happen* from what it *read afterwards*,
// so these tests are about that distinction surviving the trip to the screen.

/** An imported message, in the shape the control plane writes one. */
const importedSaid = (over: Record<string, unknown> = {}): Record<string, unknown> => ({
  type: 'imported',
  source: 'terminal',
  role: 'assistant',
  at: 0,
  message: { role: 'assistant', content: [{ type: 'text', text: 'said at a keyboard' }] },
  ...over,
});

test('an imported record is not mistaken for one the tunnel witnessed', () => {
  const imported = toTraceItems(importedSaid());
  expect(imported).toHaveLength(1);
  expect(imported[0]!.kind).toBe('imported');
  // The same words arriving as a witnessed record produce the ordinary item,
  // so the two are distinguishable by kind alone and not only by a field.
  const witnessed = toTraceItems({
    type: 'assistant',
    message: { role: 'assistant', content: [{ type: 'text', text: 'said at a keyboard' }] },
  });
  expect(witnessed[0]!.kind).toBe('text');
});

test('an imported message is still whatever it was — a reply, a tool call', () => {
  const reply = toTraceItems(importedSaid())[0] as Extract<TraceItem, { kind: 'imported' }>;
  expect(reply.item).toEqual({ kind: 'text', role: 'assistant', text: 'said at a keyboard' });

  const call = toTraceItems(
    importedSaid({
      message: {
        role: 'assistant',
        content: [{ type: 'tool_use', name: 'Bash', input: { command: 'ls' } }],
      },
    }),
  )[0] as Extract<TraceItem, { kind: 'imported' }>;
  expect(call.item.kind).toBe('tool');
});

// The operator's own typed words cross the link, which is what they chose
// knowing it. What must not happen is the reverse: something the harness fed
// into its own conversation drawn as though the operator had typed it.
test('only what the operator typed at the keyboard reads as theirs', () => {
  const typed = toTraceItems(
    importedSaid({
      role: 'user',
      tunel_origin: 'operator',
      message: { role: 'user', content: [{ type: 'text', text: 'what I typed' }] },
    }),
  )[0] as Extract<TraceItem, { kind: 'imported' }>;
  expect(typed.item).toEqual({ kind: 'text', role: 'user', text: 'what I typed' });

  const fed = toTraceItems(
    importedSaid({
      role: 'user',
      message: { role: 'user', content: [{ type: 'text', text: 'a skill body' }] },
    }),
  )[0] as Extract<TraceItem, { kind: 'imported' }>;
  expect(fed.item.kind).toBe('tool');
});

test('the time on an imported record is when it was said, not when it was carried', () => {
  const said = new Date(2026, 7, 14, 9, 5).getTime();
  const item = toTraceItems(importedSaid({ at: said }))[0] as Extract<
    TraceItem,
    { kind: 'imported' }
  >;
  expect(item.at).toBe(said);
});

test('an imported record of a kind this build cannot read stays visible', () => {
  expect(toTraceItems(importedSaid({ role: 'narrator' }))[0]!.kind).toBe('raw');
  expect(toTraceItems({ type: 'imported', subtype: 'something-newer' })[0]!.kind).toBe('raw');
});

// A message the session was stopped in the middle of has no reply and never
// will — the model's answer was never persisted anywhere. Marking it is what
// keeps the operator from reading their own last question as one the model
// ignored.
test('a message that was never answered says so, once', () => {
  const items = toTraceItems(
    importedSaid({
      role: 'user',
      tunel_origin: 'operator',
      unanswered: true,
      message: {
        role: 'user',
        content: [
          { type: 'text', text: 'first paragraph' },
          { type: 'text', text: 'second paragraph' },
        ],
      },
    }),
  ) as Extract<TraceItem, { kind: 'imported' }>[];
  expect(items.map((i) => i.unanswered === true)).toEqual([false, true]);
});

const importedRow = (body: Record<string, unknown>, ts = 0): HTMLElement =>
  traceRow(toTraceItems(body)[0]!, ts, CTX);

test('an imported row says so where a test or an agent reads it', () => {
  const row = importedRow(importedSaid());
  expect(row.getAttribute('data-imported')).toBe('');
  // And still the row it would have been, rather than a shape invented for it.
  expect(row.querySelector('.tbubble')?.textContent).toBe('said at a keyboard');
});

test('an imported row says where the words came from, where a person reads it', () => {
  const row = importedRow(importedSaid());
  expect(row.querySelector('.tlabel')?.textContent).toContain('from the terminal');
});

test('the clock on an imported row is the transcript’s time, not the import’s', () => {
  const said = new Date(2026, 7, 14, 9, 5).getTime();
  const carried = new Date(2026, 7, 14, 17, 40).getTime();
  const row = importedRow(importedSaid({ at: said }), carried);
  expect(row.textContent).toContain('09:05');
  expect(row.textContent).not.toContain('17:40');
});

test('the unanswered message carries its mark on the row', () => {
  const row = importedRow(
    importedSaid({
      role: 'user',
      tunel_origin: 'operator',
      unanswered: true,
      message: { role: 'user', content: [{ type: 'text', text: 'a question' }] },
    }),
  );
  expect(row.querySelector('[data-unanswered]')?.textContent).toContain('Never answered');
});

test('an ordinary imported message carries no unanswered mark', () => {
  expect(importedRow(importedSaid()).querySelector('[data-unanswered]')).toBeNull();
});

// ---------- the same period, from a Codex resident ----------
//
// A Codex thread has neither roles nor a Claude `message`: what a held period
// carries back is the app-server's own `ThreadItem`, so the imported envelope
// carries `item` where a Claude one carries `role` and `message`
// (`crates/tunel-cp/src/daemon/transcript.rs`). Each item is drawn by exactly
// the mapper a witnessed Codex record goes through and then wrapped, so an
// imported command reads like a witnessed one with the one thing added that
// this whole kind exists to say: nothing here saw it happen.

/** An imported Codex item, in the shape the control plane writes one. */
const importedItem = (
  item: Record<string, unknown>,
  over: Record<string, unknown> = {},
): Record<string, unknown> => ({
  type: 'imported',
  source: 'terminal',
  at: 0,
  item,
  ...over,
});

const wrapperOf = (body: Record<string, unknown>): Extract<TraceItem, { kind: 'imported' }> => {
  const items = toTraceItems(body);
  expect(items).toHaveLength(1);
  expect(items[0]!.kind).toBe('imported');
  return items[0] as Extract<TraceItem, { kind: 'imported' }>;
};

test('an imported Codex reply is the reply it was, marked imported', () => {
  const wrapper = wrapperOf(
    importedItem({ type: 'agentMessage', id: 'item-1', text: 'done at the desk' }),
  );
  expect(wrapper.item).toEqual({ kind: 'text', role: 'assistant', text: 'done at the desk' });
});

// The measured headline case of the whole path: a turn interrupted by a stop
// comes back carrying only what the operator typed, so this is the commonest
// imported Codex record there is. It has to read as their own words, exactly
// as a witnessed Codex `userMessage` already does — a thread carries the turn
// input the shim itself sent, so there is no second source to confuse it with.
test('an imported Codex user message reads as the operator’s own words', () => {
  const wrapper = wrapperOf(
    importedItem({
      type: 'userMessage',
      id: 'item-1',
      content: [{ type: 'text', text: 'carry on without me' }],
    }),
  );
  expect(wrapper.item).toEqual({ kind: 'text', role: 'user', text: 'carry on without me' });
});

test('an imported Codex command is a tool row naming what it ran', () => {
  const ran = {
    type: 'commandExecution',
    id: 'item-2',
    command: 'cargo test',
    cwd: '/srv/p',
    status: 'completed',
    exitCode: 0,
  };
  const wrapper = wrapperOf(importedItem(ran));
  expect(wrapper.item.kind).toBe('tool');
  expect((wrapper.item as Extract<TraceItem, { kind: 'tool' }>).summary).toContain('cargo test');
  // And exactly the row the witnessed record draws, because it is the same
  // mapper: two mappers would let an imported command drift into reading
  // differently from a live one, which is a difference the server does not
  // have.
  expect(wrapper.item).toEqual(toTraceItems({ item: ran }, 'codex')[0]);
});

// The raw arm is the point of the design rather than its fallback. Codex is
// experimental and moving, and a record whose shape changed must produce a
// visible line — a line that quietly vanishes from a view whose whole job is
// to be complete is the one failure this path exists to avoid.
test('an imported Codex item this build has never seen stays visible', () => {
  const wrapper = wrapperOf(importedItem({ type: 'somethingNewEntirely', id: 'item-3' }));
  expect(wrapper.item.kind).toBe('raw');
  expect((wrapper.item as Extract<TraceItem, { kind: 'raw' }>).text).toContain(
    'somethingNewEntirely',
  );
});

// Items inside a resumed thread carry no timestamp of their own — only the
// turn does — so the envelope's `at` is the only time there is, and the frame's
// is the time of the *import*, which can be hours later.
test('the clock on an imported Codex row is the turn’s time, not the import’s', () => {
  const said = new Date(2026, 7, 26, 9, 5).getTime();
  const carried = new Date(2026, 7, 26, 17, 40).getTime();
  const wrapper = wrapperOf(
    importedItem({ type: 'agentMessage', id: 'item-1', text: 'done at the desk' }, { at: said }),
  );
  expect(wrapper.at).toBe(said);
  const row = importedRow(
    importedItem({ type: 'agentMessage', id: 'item-1', text: 'done at the desk' }, { at: said }),
    carried,
  );
  expect(row.getAttribute('data-imported')).toBe('');
  expect(row.textContent).toContain('09:05');
  expect(row.textContent).not.toContain('17:40');
});

// A pin, not a discovery: the Claude form of an imported record is untouched by
// the Codex form arriving beside it. It passes the moment the change compiles,
// and its job is to fail if the two forms are ever read by one branch that
// splits the difference.
test('an imported Claude record is read exactly as it was', () => {
  expect(toTraceItems(importedSaid())).toEqual([
    {
      kind: 'imported',
      item: { kind: 'text', role: 'assistant', text: 'said at a keyboard' },
      at: 0,
    },
  ]);
  // Including the record this build cannot account for: a Claude imported
  // record with no role and no item is still a raw line and not a Codex item.
  expect(toTraceItems(importedSaid({ role: 'narrator' }))[0]!.kind).toBe('raw');
});

// The boundary is inferred from the transcript's own timestamps — nothing
// witnessed it — so it must not answer a question about what the control plane
// recorded.
test('the reconstructed boundary is drawn as a rule but is not a lifecycle mark', () => {
  const row = importedRow({ type: 'imported', subtype: 'keyboard_resume', at: 0 });
  expect(row.className).toContain('lifemark');
  expect(row.querySelector('.lifemark-line .rule')).not.toBeNull();
  expect(row.getAttribute('data-imported-boundary')).toBe('keyboard_resume');
  expect(row.getAttribute('data-lifecycle')).toBeNull();
});

test('the boundary says in words that nothing here saw it happen', () => {
  const row = importedRow({ type: 'imported', subtype: 'keyboard_resume', at: 0 });
  expect(row.textContent).toContain('Carried on at a keyboard');
  expect(row.textContent).toContain('Nothing here saw it happen');
});

// Degrading to "we could not read it" is the requirement; degrading to a
// reconstruction is the failure. The note has to reach the screen or the
// conversation resumes with a silent hole in it.
test('a transcript that could not be read reaches the screen as a note, with its reason', () => {
  const row = importedRow({
    type: 'imported',
    subtype: 'unreadable',
    at: 0,
    reason: 'the transcript at /nowhere.jsonl could not be read (No such file or directory)',
  });
  expect(row.getAttribute('data-imported-boundary')).toBe('unreadable');
  expect(row.textContent).toContain('could not be read');
  expect(row.querySelector('[data-imported-reason]')?.textContent).toContain('/nowhere.jsonl');
});

// ---------- the mirror itself: every word the two languages must agree on ----------
//
// `trace.ts` is a hand-written mirror of vocabularies Rust mints, and prose is
// what has held it together — one comment had already gone stale naming a file
// that had moved. These tests hold the two halves of the claim this side can
// actually check.
//
// The lists below are **transcribed** from the Rust that mints each word, file
// and symbol named beside it, and deliberately not imported from the tables
// they check: a test that read its own subject would pass on any vocabulary at
// all. What they catch is a word appearing in or disappearing from the
// dispatch with nothing saying where it came from. What they cannot catch is a
// word added on the Rust side and never brought across — only the conformance
// vectors can, and until those exist this is what says out loud that the list
// is a copy.

/** Every `type` a stored trace record carries. */
const RECORD_TYPES_MINTED = [
  // The harness's own records, forwarded by the shim exactly as it emitted
  // them (`crates/tunel-cp/src/bin/tunel-resident.rs`).
  'system',
  'assistant',
  'user',
  'result',
  // The harness's own record, forwarded by the shim like the rest.
  'rate_limit_event',
  // The harness's own record, forwarded by the shim: Claude Code's heartbeat
  // while a Bash command runs.
  'tool_progress',
  // This tunnel's own: `TUNEL` in `crates/tunel-cp/src/daemon/approvals.rs`,
  // and `marker_body` in `crates/tunel-cp/src/daemon/held_import.rs`.
  'tunel',
  // `IMPORTED` in `crates/tunel-cp/src/daemon/transcript.rs`.
  'imported',
  // `native_adapter_refused` in `crates/tunel-cp/src/daemon/shims.rs`
  'native_adapter_refused',
];

test('every record type the wire carries has a reader here, and no reader has no type', () => {
  expect([...RECORD_TYPES].sort()).toEqual([...RECORD_TYPES_MINTED].sort());
});

test('a stored native_adapter_refused record draws as one plain line', () => {
  const note = [{ kind: 'note', text: 'A record was too large to show.' }];
  const envelope = {
    type: 'native_adapter_refused',
    reason: 'native envelope or raw record exceeded the fixed byte limit',
  };
  const adapterLine = {
    type: 'native_adapter_refused',
    reason: 'adapter line exceeded the fixed byte limit',
    prefix_sha256_64: '0123456789abcdef',
  };
  const metadata = {
    type: 'native_adapter_refused',
    reason: 'native event metadata exceeded the fixed byte limit',
  };
  for (const harness of ['claude-code', 'codex'] as const) {
    expect(toTraceItems(envelope, harness)).toEqual(note);
    expect(toTraceItems(adapterLine, harness)).toEqual(note);
    expect(toTraceItems(metadata, harness)).toEqual(note);
  }
});

// Operator, 2026-10-27, on what the owner's conversation shows for a Bash heartbeat: "Nothing".
// Quantity: number of items drawn for one heartbeat record.
test('a tool_progress heartbeat draws nothing', () => {
  expect(toTraceItems({ type: 'tool_progress', tool_name: 'Bash', heartbeat: true,
    elapsed_time_seconds: 30, parent_tool_use_id: 'toolu_x', tool_use_id: 'toolu_x-heartbeat-0' })).toEqual([]);
});

/** Every subtype the `{"type":"tunel","subtype":…}` namespace holds. */
const TUNEL_SUBTYPES_MINTED = [
  'native_delegation',
  // `MarkDetail::SUBTYPES`, `crates/tunel-cp/src/lifecycle.rs` — the wire
  // shape, which is flat. `MarkKind` in the same file is what the registry
  // holds and nests the refusal's two words under the subtype; a mirror built
  // from that one would read the wire wrong.
  'picked_up',
  'resumed',
  'interrupted',
  'handed_off',
  'stopped',
  'exited',
  'unreachable',
  'refused',
  // `request_record` and `resolved_record`,
  // `crates/tunel-cp/src/daemon/approvals.rs`.
  'approval_request',
  'approval_resolved',
  'coordinator_message',
  // Written by the daemon from the Codex shim's ordered `TurnCompleted`
  // adapter event. It is a projection boundary and draws no row.
  'codex_turn_completed',
  'write-grant-phase',
  'write-grant-outcome',
  // The shim's own account of its own troubles,
  // `crates/tunel-cp/src/bin/tunel-resident.rs` and
  // `crates/tunel-cp/src/bin/harness/claude.rs`.
  'spool_overflow',
  'unknown_control_request',
  'harness_failed',
  'no_approval_channel',
  // A Codex resident's account of its link to the app-server it drives,
  // `crates/tunel-cp/src/bin/harness/codex/session.rs`. Every one of these is
  // a way to be alive and unable to do what was asked — the state that is
  // hardest to see from a phone, because the session looks open and nothing
  // is happening.
  'harness_handshake_timeout',
  'harness_thread_unusable',
  'harness_request_timed_out',
  'harness_request_failed',
  'harness_request_not_sent',
  'harness_reply_unmatched',
  'harness_line_unreadable',
  'harness_history_unreadable',
  'message_undeliverable',
  'approval_answer_undeliverable',
  // What a Codex resident says about the operator's own answer,
  // `crates/tunel-cp/src/bin/harness/codex/approvals.rs`. The second of these
  // is that file's own word for the trouble `approval_answer_undeliverable`
  // names on the other path; both are minted, so both are transcribed here.
  // Renaming either would change what an operator reads on a shipped path.
  'approval_answer_not_addressable',
  'approval_answer_not_delivered',
  'steer_fell_back_to_turn_start',
  'unknown_server_request',
  'allowed_tools_not_applied',
  // A Codex resident's notes about its own sub-agents,
  // `crates/tunel-cp/src/bin/harness/codex/session.rs`.
  'harness_version_unmeasured',
  'harness_events_dropped',
  // Spawn/delegation result written by `resident_ops.rs` and replayed in the
  // parent conversation as the compact child-link event.
  'spawn_outcome',
];

test('every subtype the tunel namespace holds is declared here, and no more', () => {
  expect([...TUNEL_SUBTYPES].sort()).toEqual([...TUNEL_SUBTYPES_MINTED].sort());
});

// ---------- the four the shim mints about its own troubles ----------
//
// Each of these is the **only** account the operator gets of the thing it
// names: work the spool dropped, a harness that would not start, a request
// nothing could answer, and a resident that can never ask its operator
// anything at all. Until this build they arrived as a `JSON.stringify` line,
// which is complete and unreadable.
//
// The records below are the shapes `crates/tunel-cp/src/bin/tunel-resident.rs`
// actually constructs, field for field, including the two prose `detail`
// strings verbatim. A fixture invented here would let this file agree with
// itself about a record nothing sends.
const SHIM_RECORDS: Record<string, unknown>[] = [
  // `report_drops`
  {
    type: 'tunel',
    subtype: 'spool_overflow',
    dropped_records: 12,
    dropped_bytes: 4096,
    spool_max_bytes: 1024,
  },
  // `classify_line`
  {
    type: 'tunel',
    subtype: 'unknown_control_request',
    request_id: 'req-1',
    request_subtype: 'request_user_dialog',
    detail:
      "the harness asked something this resident's adapter does not understand; it was " +
      'refused so the harness is not left waiting, and nothing was put to the operator',
  },
  // the spawn failure in `main`
  {
    type: 'tunel',
    subtype: 'harness_failed',
    harness_bin: '/usr/local/bin/claude',
    error: 'No such file or directory (os error 2)',
  },
  // the probe's answer, when the harness will not take the flag
  {
    type: 'tunel',
    subtype: 'no_approval_channel',
    detail:
      'this harness does not accept --permission-prompt-tool, so anything it would ask ' +
      'about is refused without reaching the phone',
  },
];

const shimRecord = (subtype: string): Record<string, unknown> =>
  SHIM_RECORDS.find((r) => r.subtype === subtype)!;

/** What each of the four must read as. Written out rather than imported from
 *  the table under test: a test that reads its own subject passes on any
 *  wording at all, including none. */
const SHIM_WORDS: Record<string, { label: string; detail: string }> = {
  spool_overflow: {
    label: 'RECORDS LOST',
    detail: 'Some messages were lost on the way.',
  },
  unknown_control_request: {
    label: 'NOT UNDERSTOOD',
    detail: 'The harness asked for something tunel can’t answer.',
  },
  harness_failed: {
    label: 'DID NOT START',
    detail: 'Couldn’t start. Try again.',
  },
  no_approval_channel: {
    label: 'CANNOT ASK YOU',
    detail: 'It can’t ask you, so it will refuse instead.',
  },
};

test.each(SHIM_RECORDS.map((r) => [r.subtype, r] as const))(
  'a %s record reads as a sentence, not as a line of JSON',
  (subtype, record) => {
    const items = toTraceItems(record);
    expect(items).toHaveLength(1);
    const item = items[0]! as Extract<TraceItem, { kind: 'failure' }>;
    expect(item.kind).toBe('failure');
    expect(item.subtype).toBe(subtype);
    expect(item.label).toBe(SHIM_WORDS[subtype as string]!.label);
    expect(item.detail).toBe(SHIM_WORDS[subtype as string]!.detail);
  },
);

const failureRow = (body: Record<string, unknown>, ts = 0): HTMLElement =>
  traceRow(toTraceItems(body)[0]!, ts, CTX);

// The shape, which is the whole point of giving them words: a rule straight
// across the conversation saying something went wrong, not a remark in the
// column of things that were said. And deliberately *not* a lifecycle mark —
// nothing about the session's state changed, and a query for "what did the
// control plane record about this session's life?" must not answer with the
// shim's account of its own spool.
test.each(SHIM_RECORDS.map((r) => [r.subtype, r] as const))(
  'a %s record is drawn as a rule, and does not claim to be a lifecycle mark',
  (subtype, record) => {
    const row = failureRow(record);
    expect(row.className).toContain('lifemark');
    expect(row.querySelector('.lifemark-line .rule')).not.toBeNull();
    expect(row.querySelector('.tbubble')).toBeNull();
    expect(row.getAttribute('data-failure')).toBe(subtype);
    expect(row.getAttribute('data-lifecycle')).toBeNull();
    expect(row.getAttribute('data-line')).toBe('');
    expect(row.textContent).toContain(SHIM_WORDS[subtype as string]!.label);
    expect(row.textContent).toContain(SHIM_WORDS[subtype as string]!.detail);
  },
);

// The one that matters most, spelled out whole: a resident with no approval
// channel refuses every gated call for its entire life without ever asking,
// and this record is the only thing that says so. A row that said "NOT
// UNDERSTOOD" here, or said nothing under the label, would leave the operator
// reading a string of refusals with no explanation anywhere.
test('a resident that can never ask says exactly that', () => {
  const row = failureRow(shimRecord('no_approval_channel'));
  expect(row.textContent).toContain('CANNOT ASK YOU');
  expect(row.textContent).toContain(
    'It can’t ask you, so it will refuse instead.',
  );
});

// The two the operator approved word for word: a start that never finished,
// and a line nothing could read, with the raw text kept beneath it.
test('a start that never finished and an unreadable line read in the approved words', () => {
  const hello = failureRow({ type: 'tunel', subtype: 'harness_handshake_timeout', detail: 'no initialize answer' });
  expect(hello.querySelector('.lifemark-said')?.textContent).toBe('Didn’t start. Try again.');
  const line = failureRow({ type: 'tunel', subtype: 'harness_line_unreadable', raw: '{not json' });
  expect(line.querySelector('.lifemark-said')?.textContent).toBe('Unreadable message (raw text below)');
  expect(line.querySelector('[data-failure-reason]')?.textContent).toBe('{not json');
});

// The record's own account of what happened, beneath the sentence, the way a
// lifecycle mark shows its reason. It is the diagnostic half — which binary,
// which errno, which subtype the harness asked for — and the sentence above it
// is deliberately general enough to be the same on every occurrence.
test('the reason the record carries reaches the screen with it', () => {
  const failed = failureRow(shimRecord('harness_failed'));
  expect(failed.querySelector('[data-failure-reason]')?.textContent).toBe(
    'No such file or directory (os error 2)',
  );

  const unknown = failureRow(shimRecord('unknown_control_request'));
  expect(unknown.querySelector('[data-failure-reason]')?.textContent).toContain(
    'does not understand',
  );

  const noChannel = failureRow(shimRecord('no_approval_channel'));
  expect(noChannel.querySelector('[data-failure-reason]')?.textContent).toContain(
    '--permission-prompt-tool',
  );
});

// Written by the shim when part of what the operator sent had no address in
// the response the harness protocol accepts. It was minted, written and stored
// — and drew nothing at all, because a `tunel` subtype this app does not know
// returns null: invisible on the one path whose whole purpose is to say that
// something the operator chose went nowhere.
test('an answer with no question to file it under is drawn rather than swallowed', () => {
  const row = failureRow({
    type: 'tunel',
    subtype: 'approval_answer_not_addressable',
    request_id: 'r1',
    method: 'item/tool/requestUserInput',
    dropped: [{ what: 'answer', question: 1 }],
    detail:
      'this protocol keys answers by question id, and the request posed a question that '
      + 'carries none; the answer chosen for it was dropped rather than delivered under '
      + "another question's id",
  });
  expect(row.getAttribute('data-failure')).toBe('approval_answer_not_addressable');
  expect(row.textContent).toContain('PART OF WHAT YOU SENT DID NOT ARRIVE');
  expect(row.textContent).toContain(
    'One of your answers had nowhere to go.',
  );
  expect(row.querySelector('[data-failure-reason]')?.textContent)
    .toContain('keys answers by question id');
});

// The Codex path's own word for a reply the shim could not write back. It says
// the same thing `approval_answer_undeliverable` does on the other path, and
// is drawn in the same words on purpose: two sentences for one event would
// tell the operator they had met two different troubles.
test('an answer the Codex shim could not write back is drawn as one that did not arrive', () => {
  const row = failureRow({
    type: 'tunel',
    subtype: 'approval_answer_not_delivered',
    request_id: 'r1',
    method: 'item/tool/requestUserInput',
    error: 'broken pipe',
  });
  expect(row.getAttribute('data-failure')).toBe('approval_answer_not_delivered');
  expect(row.textContent).toContain('YOUR ANSWER DID NOT ARRIVE');
  expect(row.textContent).toContain('Your choice didn’t reach the question.');
  expect(row.querySelector('[data-failure-reason]')?.textContent).toBe('broken pipe');
});

// The spool's record carries counts and no sentence of its own, and the three
// numbers (`dropped_records`, `dropped_bytes`, `spool_max_bytes`) are the only
// quantification of the loss anywhere in the system. They were on the screen
// while the record was drawn raw and nowhere at all once it had words, which is
// a sentence that reads well and says less than the JSON did.
test('the spool says how much was lost, in the numbers only it carries', () => {
  const row = failureRow(shimRecord('spool_overflow'));
  expect(row.textContent).toContain('RECORDS LOST');
  expect(row.textContent).toContain(
    'Some messages were lost on the way.',
  );
  expect(row.querySelector('[data-failure-reason]')?.textContent).toBe(
    '12 records and 4096 bytes lost; at most 1024 bytes can wait',
  );
});

// One of each is the count a plural reads wrong on, and it is not a rare one:
// the spool reports the first drop as readily as the thousandth.
test('the spool counts one record and one byte in the singular', () => {
  const row = failureRow({
    type: 'tunel',
    subtype: 'spool_overflow',
    dropped_records: 1,
    dropped_bytes: 1,
    spool_max_bytes: 1024,
  });
  expect(row.querySelector('[data-failure-reason]')?.textContent).toBe(
    '1 record and 1 byte lost; at most 1024 bytes can wait',
  );
});

// Omitted rather than invented. An older shim, or one whose counts arrive as
// something other than numbers, leaves the news standing and takes the
// quantification away with it — a phone must not manufacture a figure for how
// much work was lost.
test('a spool record without its counts says what happened and claims no figures', () => {
  for (const over of [
    {},
    { dropped_records: 12 },
    { dropped_records: 12, dropped_bytes: 4096 },
    { dropped_records: 'lots', dropped_bytes: 4096, spool_max_bytes: 1024 },
    { dropped_records: 12, dropped_bytes: 4096, spool_max_bytes: null },
  ]) {
    const row = failureRow({ type: 'tunel', subtype: 'spool_overflow', ...over });
    expect(row.textContent).toContain('RECORDS LOST');
    expect(row.querySelector('[data-failure-reason]'), JSON.stringify(over)).toBeNull();
  }
});

// Lenient about everything but the subtype, which is the same balance
// `lifecycleItem` strikes and for the same reason: this record's content *is*
// its subtype. A shim that stopped writing its `detail` would still have to
// reach the operator with the news.
test('a shim record stripped of everything but its subtype still says what happened', () => {
  const row = failureRow({ type: 'tunel', subtype: 'harness_failed' });
  expect(row.textContent).toContain('DID NOT START');
  expect(row.textContent).toContain('Couldn’t start. Try again.');
  expect(row.querySelector('[data-failure-reason]')).toBeNull();
});

// A reason field of the wrong kind costs the explanation and not the news.
test('a shim record whose reason is not a string still says what happened', () => {
  const row = failureRow({ type: 'tunel', subtype: 'harness_failed', error: { code: 2 } });
  expect(row.textContent).toContain('DID NOT START');
  expect(row.querySelector('[data-failure-reason]')).toBeNull();
});

// These records carry no time of their own — the shim writes none — so the
// frame's own timestamp is the only clock there is.
test('a shim record is stamped with the frame that carried it', () => {
  const written = new Date(2026, 7, 15, 21, 12).getTime();
  expect(failureRow(shimRecord('spool_overflow'), written).textContent).toContain('21:12');
});

// The lookup rule wave 3½ established for the refusal's two words, held for
// the two vocabularies that decide which reader runs at all. A record whose
// `type` or `subtype` names something off `Object.prototype` must read as a
// word nobody knows — not as a function, and not as a reader for some other
// kind of record.
test('a record type that names something on the prototype chain is an unknown type', () => {
  for (const word of ['constructor', 'toString', 'hasOwnProperty', 'valueOf']) {
    const record = { type: word, message: { content: [{ type: 'text', text: 'x' }] } };
    expect(toTraceItems(record)).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
  }
});

test('a subtype that names something on the prototype chain is an unknown subtype', () => {
  for (const word of ['constructor', 'toString', 'hasOwnProperty', 'valueOf']) {
    const record = { type: 'tunel', subtype: word, state_since: 1 };
    expect(toTraceItems(record)).toEqual([{ kind: 'raw', text: JSON.stringify(record) }]);
  }
});

// The same rule for the tool table, which is a lookup on a name the harness
// chose. Unlike the two above it is a name and not a vocabulary, so the answer
// is "summarise it like any tool nobody listed" rather than "unknown".
test('a tool whose name is on the prototype chain summarises like any unlisted tool', () => {
  for (const name of ['constructor', 'toString', 'valueOf']) {
    const items = toTraceItems({
      type: 'assistant',
      message: { content: [{ type: 'tool_use', name, input: { why: 'because' } }] },
    });
    expect(items[0]).toMatchObject({ kind: 'tool', name, summary: `${name}: because` });
  }
});

// Two fields the server sends and this build does not read. Pinned rather than
// commented, because a comment saying "not read yet" is how the last mirror
// went stale: showing either becomes a change with a failing test in front of
// it rather than a discovery years later.

test('where an imported record came from is carried and not read', () => {
  // `source` in `record_body` and `boundary_body`
  // (`crates/tunel-cp/src/daemon/transcript.rs`) is a field rather than an
  // assumption, and "terminal" is its one value. Nothing here reads it, and
  // the words this build draws — "at a keyboard", "from the terminal" — say
  // terminal whatever it holds.
  const elsewhere = toTraceItems(importedSaid({ source: 'somewhere-nobody-has-built-yet' }));
  expect(elsewhere).toEqual(toTraceItems(importedSaid()));
});

// `boundary_body` (`crates/tunel-cp/src/daemon/transcript.rs`) reports the
// lines it could not parse because "a transcript this control plane could only
// partly read must say so" — and until this build the phone said nothing, so
// the import read as complete. It is drawn where a boundary's reason is drawn,
// under the sentence, because it is the same kind of thing: what this account
// of the period is missing.
const keyboardResume = (over: Record<string, unknown> = {}): Record<string, unknown> => ({
  type: 'imported',
  source: 'terminal',
  subtype: 'keyboard_resume',
  at: 1_600_000_000_000,
  ...over,
});

test('a transcript only partly read says how much of it could not be read', () => {
  const row = importedRow(keyboardResume({ unreadable_lines: 7 }));
  expect(row.getAttribute('data-imported-boundary')).toBe('keyboard_resume');
  expect(row.querySelector('[data-imported-reason]')?.textContent).toBe(
    '7 lines could not be read',
  );
});

// One line is the count this sentence reads wrong on, and the commonest count
// there is: a single line the parser choked on is what a transcript with one
// truncated write leaves behind.
test('a transcript missing a single line counts it in the singular', () => {
  const row = importedRow(keyboardResume({ unreadable_lines: 1 }));
  expect(row.querySelector('[data-imported-reason]')?.textContent).toBe(
    '1 line could not be read',
  );
});

// The server omits the field when it read the whole file — "a zero written out
// reads as a claim rather than as silence" — and a phone that manufactured one
// would put that claim back.
test('a transcript read whole claims nothing about lines it could not read', () => {
  const whole = importedRow(keyboardResume());
  expect(whole.querySelector('[data-imported-reason]')).toBeNull();
  const zero = importedRow(keyboardResume({ unreadable_lines: 0 }));
  expect(zero.querySelector('[data-imported-reason]')).toBeNull();
  const nonsense = importedRow(keyboardResume({ unreadable_lines: 'lots' }));
  expect(nonsense.querySelector('[data-imported-reason]')).toBeNull();
  // The boundary itself is unaffected by any of it: the words under the label
  // are what is at stake, never whether the period is marked at all.
  expect(whole.textContent).toContain('Carried on at a keyboard');
  expect(nonsense.textContent).toContain('Carried on at a keyboard');
});

// `resolved_record` (`crates/tunel-cp/src/daemon/approvals.rs`) records whether
// the harness's own offer travelled with the allow, so that "the transcript
// must show that it was not applied rather than leave the operator believing a
// rule was written". The field is read here; what the row does with it is
// `approvalResolvedRow`'s, and is measured in `test/views/approval.test.ts`.
test('whether the rule was written is read off the resolution', () => {
  const notApplied = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'allowed',
    suggestion_applied: false,
  });
  expect(notApplied).toEqual([
    { kind: 'approvalResolved', requestId: 'r1', outcome: 'allowed', suggestionApplied: false },
  ]);

  const applied = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'allowed',
    suggestion_applied: true,
  });
  expect(applied).toEqual([
    { kind: 'approvalResolved', requestId: 'r1', outcome: 'allowed', suggestionApplied: true },
  ]);
});

// The three outcomes that are not an allow never carry the field, and a phone
// that read an absent one as `false` would tell the operator a rule failed to
// save on every decline and every expiry.
test('an outcome that offers no rule says nothing about one', () => {
  const declined = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'declined',
  });
  expect(declined).toEqual([{ kind: 'approvalResolved', requestId: 'r1', outcome: 'declined' }]);
  // And a value of the wrong kind is no information rather than a false one:
  // the outcome is the record's content and must not be lost to a bad flag.
  const nonsense = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'allowed',
    suggestion_applied: 'no',
  });
  expect(nonsense).toEqual([{ kind: 'approvalResolved', requestId: 'r1', outcome: 'allowed' }]);
});

// --- A Codex resident's trace ---------------------------------------------
//
// Codex records are the app-server's own `item/*` notification bodies,
// forwarded by the shim exactly as they arrived — so the envelope is `{item:
// {type, …}}` and nothing else. The harness is passed in rather than sniffed
// out of the record, because the two vocabularies overlap: `type` means a
// harness record kind to Claude and an *item* kind to Codex, and guessing
// between them is how a record comes to be read as the wrong thing entirely.

test('draws a Codex message as a message', () => {
  expect(toTraceItems({ item: { type: 'agentMessage', id: 'i1', text: 'done' } }, 'codex'))
    .toEqual([{ kind: 'text', role: 'assistant', text: 'done' }]);
});

test('draws a Codex command as a tool call naming what it ran', () => {
  const [item] = toTraceItems({ item: { type: 'commandExecution', id: 'i2',
    command: 'cargo test', cwd: '/srv/p', status: 'completed', exitCode: 0 } }, 'codex');
  expect(item!.kind).toBe('tool');
  expect((item as Extract<TraceItem, { kind: 'tool' }>).summary).toContain('cargo test');
});

// A command is traced when it starts and again when it finishes, deliberately
// — the same two-row shape a Claude tool call already has. The rows are drawn
// from two records that differ only in `status` and the fields that arrive
// with the ending, so if the summary does not say which end it is the operator
// reads the same line twice with nothing to tell them apart.
test('a command traced at both ends says which end each row is', () => {
  const started = toTraceItems({ item: { type: 'commandExecution', id: 'i2',
    command: 'cargo test', cwd: '/srv/p', status: 'inProgress' } }, 'codex')[0];
  const ended = toTraceItems({ item: { type: 'commandExecution', id: 'i2',
    command: 'cargo test', cwd: '/srv/p', status: 'completed', exitCode: 3 } }, 'codex')[0];
  const summaryOf = (i: TraceItem | undefined) =>
    (i as Extract<TraceItem, { kind: 'tool' }>).summary;
  expect(summaryOf(started)).not.toBe(summaryOf(ended));
  expect(summaryOf(ended)).toContain('3');
});

test('a record shape this build has never seen becomes a visible raw line', () => {
  // The raw arm is the point of the design rather than its fallback: Codex is
  // experimental and moving, and the failure being avoided is a line that
  // quietly vanishes from a view whose whole job is to be complete.
  const [item] = toTraceItems({ item: { type: 'somethingNewEntirely', id: 'i3' } }, 'codex');
  expect(item!.kind).toBe('raw');
  expect((item as Extract<TraceItem, { kind: 'raw' }>).text).toContain('somethingNewEntirely');
});

test('a Codex reasoning summary reads as a note and not as something said', () => {
  expect(toTraceItems({ item: { type: 'reasoning', id: 'i4',
    summary: ['weighing two options'], content: [] } }, 'codex'))
    .toEqual([{ kind: 'note', text: 'weighing two options' }]);
});

test("leaves a Claude record read exactly as it did before", () => {
  const record = { type: 'assistant', message: { role: 'assistant',
    content: [{ type: 'text', text: 'hi' }] } };
  expect(toTraceItems(record, 'claude-code'))
    .toEqual([{ kind: 'text', role: 'assistant', text: 'hi' }]);
});

// The other direction of the same rule. A Codex-shaped body on a Claude
// session is a record this build cannot account for, and reading it anyway
// would be the app deciding what harness a session is from the bytes rather
// than from the registry.
test('a Codex-shaped record on a Claude session is drawn raw rather than guessed at', () => {
  const body = { item: { type: 'agentMessage', id: 'i1', text: 'done' } };
  expect(toTraceItems(body, 'claude-code')).toEqual([{ kind: 'raw', text: JSON.stringify(body) }]);
});

test('a resolved approval is drawn the same way for either harness', () => {
  // These come from control-plane records, so the harness must not change them.
  const record = { type: 'tunel', subtype: 'approval_resolved',
    request_id: 'r1', outcome: 'allowed' };
  expect(toTraceItems(record, 'codex')).toEqual(toTraceItems(record, 'claude-code'));
});

test('a withdrawn approval is understood rather than refused', () => {
  // Until `withdrawn` is a known outcome the record draws as a raw line and
  // the card keeps its buttons — the withdrawal is invisible.
  const [item] = toTraceItems({ type: 'tunel', subtype: 'approval_resolved',
    request_id: 'r1', outcome: 'withdrawn' }, 'codex');
  expect(item!.kind).toBe('approvalResolved');
  expect((item as Extract<TraceItem, { kind: 'approvalResolved' }>).outcome).toBe('withdrawn');
});

// The words, not only the parse. A withdrawal is the one outcome nobody chose
// and nobody missed: `expired` would tell the operator they let a question go
// unanswered, which is exactly what did not happen.
test('a withdrawal reads as the harness taking the question back', () => {
  const row = traceRow(
    toTraceItems({ type: 'tunel', subtype: 'approval_resolved',
      request_id: 'r1', outcome: 'withdrawn' }, 'codex')[0]!,
    0, CTX,
  );
  expect(row.getAttribute('data-approval-outcome')).toBe('withdrawn');
  expect(row.textContent).toContain('withdrew');
  expect(row.textContent).not.toContain('expired');
});

test('the session-scope offer says what it actually does', () => {
  expect(suggestionLabel('acceptForSession')).toContain('this session');
});

// Every outcome this build names is one it will parse *and* one it has words
// for. The set and the item type are one list so the first half cannot drift;
// the second half is what a `Record` over the union cannot check, since an
// empty string satisfies it and draws an outcome row saying nothing.
test('every outcome the app names is parsed and drawn with words', () => {
  for (const outcome of APPROVAL_OUTCOMES) {
    const [item] = toTraceItems({ type: 'tunel', subtype: 'approval_resolved',
      request_id: 'r1', outcome });
    expect(item!.kind, `${outcome} was refused`).toBe('approvalResolved');
    const row = traceRow(item!, 0, CTX);
    expect(row.getAttribute('data-approval-outcome')).toBe(outcome);
    expect((row.textContent ?? '').trim().length, `${outcome} drew no words`)
      .toBeGreaterThan(10);
  }
});

// The wiring, which is the whole of what makes any of the above visible.
//
// `toTraceItems` has two callers and both are in the tail. A mapper that is
// correct and unreached reads a Codex trace as a wall of unrecognised records
// while every test above passes — the inert-control failure this project has
// paid for repeatedly — so this drives the real view and asserts what it drew,
// rather than calling the mapper again with an argument written here.
const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onExpandGap: vi.fn(), onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(),
  onResume: vi.fn(), onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(),
  onApproval: vi.fn(), onDraftChanged: vi.fn(),
};

const codexFrame = (seq: number, body: unknown): Frame => ({
  v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
  content_type: 'application/json', body,
});

const sessionOf = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], gap: null, stop: null,
  resume: null, chat: null, ...over,
});

test('the session tail reads a Codex resident with the Codex mapper', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames = [codexFrame(1, { item: { type: 'agentMessage', id: 'i1', text: 'done' } })];

  renderSession(root, 'm1', sessionOf({ frames, harness: 'codex' }), noop);
  const row = root.querySelector('.trace-tail [data-role="assistant"]');
  expect(row).not.toBeNull();
  expect(row!.textContent).toContain('done');
});

// The same frame on a Claude session, through the same view: the harness has
// to be reaching the mapper for these two to differ at all.
test('the session tail reads a Claude resident with the Claude mapper', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames = [codexFrame(1, { item: { type: 'agentMessage', id: 'i1', text: 'done' } })];

  renderSession(root, 'm1', sessionOf({ frames, harness: 'claude-code' }), noop);
  expect(root.querySelector('.trace-tail [data-role="assistant"]')).toBeNull();
  expect(root.querySelector('.trace-tail [data-raw]')).not.toBeNull();
});

// The splice path draws arriving records without rebuilding the tail, and it
// is a second call to the mapper — threading the harness through only the full
// rebuild leaves a Codex session correct when it is opened and wrong from the
// next record onward, which is the harder half to notice.
test('a record arriving on a Codex session is spliced in as Codex', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const first = codexFrame(1, { item: { type: 'agentMessage', id: 'i1', text: 'first' } });
  renderSession(root, 'm1', sessionOf({ frames: [first], harness: 'codex' }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.children);

  const second = codexFrame(2, { item: { type: 'agentMessage', id: 'i2', text: 'second' } });
  renderSession(root, 'm1', sessionOf({ frames: [first, second], harness: 'codex' }), noop);

  // Node identity says this was the splice and not a full rebuild; without it
  // the assertion below would pass on either path and prove nothing about the
  // call site being tested.
  expect(Array.from(tail.children)[0]).toBe(before[0]);
  const rows = Array.from(tail.querySelectorAll('[data-role="assistant"]'));
  expect(rows).toHaveLength(2);
  expect(rows[1]!.textContent).toContain('second');
});

// A resident's harness never changes, but the app's knowledge of it does: a
// freshly launched session emits trace frames before its activity-map row
// arrives, so the tail can be drawn once with no harness and again with one —
// on the very same frame objects. The tail redraws only when something it
// draws has moved, so unless the harness is part of that comparison those
// first records stay drawn as unrecognised for as long as the session is open.
test('records drawn before the map arrived are redrawn once the harness is known', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames = [codexFrame(1, { item: { type: 'agentMessage', id: 'i1', text: 'done' } })];

  renderSession(root, 'm1', sessionOf({ frames }), noop);
  expect(root.querySelector('.trace-tail [data-raw]')).not.toBeNull();

  // The map lands. Same frames, same objects — only the harness is new.
  renderSession(root, 'm1', sessionOf({ frames, harness: 'codex' }), noop);
  expect(root.querySelector('.trace-tail [data-raw]')).toBeNull();
  expect(root.querySelector('.trace-tail [data-role="assistant"]')!.textContent).toContain('done');
});

// ---------- the control plane's child receipts, read in the child pane ----------
//
// Every receipt the control plane writes on a native child's channel is one
// envelope: `event_id`, `raw: { method, params }`. The shapes below are the
// ones `crates/tunel-cp/src/daemon/native_events.rs` writes; nothing here is a
// guessed schema.

const receipt = (method: string, params: Record<string, unknown>, eventId = 'receipt-1') => ({
  event_id: eventId, raw: { method, params }, folds_fallback: false, diagnostic: null,
});

// Installed app-server v2 Turn shape, including its explicit evidence of success.
const completedChildTurn = {
  id: 't', items: [], itemsView: 'full', status: 'completed', error: null,
  startedAt: 1791748370, completedAt: 1791748379, durationMs: 9000,
};

test('a native/collaboration receipt is an authored text row, child-authored by path depth', () => {
  const fromChild = receipt('native/collaboration', {
    threadId: 'child', turnId: 'owner-turn', originThreadId: 'owner',
    item: { type: 'agent_message', id: 'amsg-1', author: '/root/count_to_ten', recipient: '/root',
      content: [{ type: 'input_text', text: '1 2 3' }, { type: 'input_text', text: '4 5' }] },
  });
  expect(toTraceItems(fromChild, 'codex')).toEqual([{
    kind: 'text', role: 'assistant', text: '1 2 3\n4 5', author: '/root/count_to_ten',
  }]);
  const fromParent = receipt('native/collaboration', {
    threadId: 'child', turnId: 'owner-turn', originThreadId: 'owner',
    item: { type: 'agent_message', id: 'amsg-2', author: '/root', recipient: '/root/count_to_ten',
      content: [{ type: 'input_text', text: 'count to ten' }] },
  });
  expect(toTraceItems(fromParent, 'codex')).toEqual([{
    kind: 'text', role: 'user', text: 'count to ten', author: '/root',
  }]);
  // Drawn plain so the words can be compared as they arrived; formatting the
  // model's words is pinned on its own below.
  const row = traceRow(toTraceItems(fromChild, 'codex')[0]!, 1,
    { ...CTX, display: { formatMessages: false, thinkingAnimation: true } });
  expect(row.querySelector('.tlabel')?.textContent).toContain('/root/count_to_ten');
  expect(row.querySelector('.tbubble')?.textContent).toBe('1 2 3\n4 5');
  expect(row.querySelector('[data-raw]')).toBeNull();
  // A lookalike with no author stays inspectable evidence, never a bubble.
  const malformed = receipt('native/collaboration', { threadId: 'child', item: { type: 'agent_message', content: [] } });
  expect(toTraceItems(malformed, 'codex')[0]?.kind).toBe('raw');
});

test('a native/delegation-detail receipt is an activity row with no navigation', () => {
  const detail = receipt('native/delegation-detail', {
    threadId: 'child', turnId: 'owner-turn', originThreadId: 'session', sourceTimestamp: 1791748379000,
    item: { id: 'call-1', type: 'collabAgentToolCall', receiverThreadIds: ['child'],
      prompt: 'child-only words: prompt', result: 'child-only words: result',
      agentsStates: { child: { status: 'completed', message: 'child-only words: state answer' } } },
  });
  const [item] = toTraceItems(detail, 'codex');
  expect(item).toMatchObject({
    kind: 'nativeActivity', itemId: 'call-1', activity: 'collabAgentToolCall', status: 'completed',
    prompt: 'child-only words: prompt', result: 'child-only words: result',
  });
  const row = traceRow(item!, 1, { ...CTX, h: { onOpenSpawnedChild: vi.fn(), onOpenSpawnedPane: vi.fn() } as never });
  expect(row.getAttribute('data-native-activity')).toBe('call-1');
  expect(row.querySelector('button')).toBeNull();
  expect(row.textContent).toContain('child-only words: prompt');
  expect(row.textContent).toContain('child-only words: result');
  expect(row.querySelector('details')?.open).toBe(false);
  expect(row.querySelector('pre')?.textContent).toContain('state answer');
});

test('routed child lifecycle notifications are folded away and an item receipt draws its item', () => {
  for (const [method, params] of [
    ['thread/goal/cleared', { threadId: 'child' }],
    ['thread/status/changed', { threadId: 'child', status: { type: 'idle' } }],
    ['mcpServer/startupStatus/updated', { threadId: 'child', name: 'tunel', status: 'ready', error: null, failureReason: null }],
    ['turn/completed', { threadId: 'child', turn: completedChildTurn }],
  ] as const) {
    expect(toTraceItems(receipt(method, params as Record<string, unknown>), 'codex'), method).toEqual([]);
  }
  expect(toTraceItems(receipt('item/completed', {
    threadId: 'child', item: { id: 'message', type: 'agentMessage', text: 'child only' },
  }), 'codex')).toEqual([{ kind: 'text', role: 'assistant', text: 'child only' }]);
  expect(toTraceItems(receipt('item/completed', {
    threadId: 'child', item: { id: 'cmd', type: 'commandExecution', command: 'ls', status: 'completed' },
  }), 'codex')[0]?.kind).toBe('tool');
});

test('the parent native_delegation link reads the lifecycle status the control plane kept', () => {
  const [item] = toTraceItems({
    type: 'tunel', subtype: 'native_delegation', item_id: 'call-1', thread_ids: ['t-child'], child_ids: ['child-1'],
    raw: { threadId: 'session', turnId: 'turn', item: { id: 'call-1', type: 'subAgentActivity', kind: 'interacted',
      agentThreadId: 't-child', agentPath: '/root/count_to_ten', status: 'completed' } },
  });
  expect(item).toMatchObject({ kind: 'nativeDelegation', childIds: ['child-1'], status: 'completed' });
});


test('only recognised bookkeeping notifications fold away; evidence keeps a compact labelled disclosure', () => {
  // Installed-schema shapes (tmp/spawned-schema/v2/*.ts).
  for (const [method, params] of [
    ['thread/status/changed', { threadId: 'child', status: { type: 'idle' } }],
    ['thread/goal/cleared', { threadId: 'child' }],
    ['mcpServer/startupStatus/updated', { threadId: 'child', name: 'tunel', status: 'ready', error: null, failureReason: null }],
    ['turn/started', { threadId: 'child', turn: { id: 't' } }],
    ['turn/completed', { threadId: 'child', turn: completedChildTurn }],
    ['thread/started', { thread: { id: 'child' } }],
  ] as const) {
    expect(toTraceItems(receipt(method, params as Record<string, unknown>), 'codex'), method).toEqual([]);
  }
  const delta = receipt('item/agentMessage/delta', { threadId: 'child', turnId: 't', itemId: 'i', delta: 'partial words' });
  expect(toTraceItems(delta, 'codex')).toEqual([{
    kind: 'raw', label: 'Child notification · item/agentMessage/delta', text: JSON.stringify(delta),
  }]);
  const output = receipt('item/commandExecution/outputDelta', { threadId: 'child', turnId: 't', itemId: 'c', delta: 'ls output' });
  expect(toTraceItems(output, 'codex')[0]).toMatchObject({ kind: 'raw', label: 'Child notification · item/commandExecution/outputDelta' });
  const error = receipt('error', {
    error: { message: 'rate limited', codexErrorInfo: null, additionalDetails: null }, willRetry: true, threadId: 'child', turnId: 't',
  });
  expect(toTraceItems(error, 'codex')).toEqual([{ kind: 'raw', label: 'Child error · rate limited', text: JSON.stringify(error) }]);
  const future = receipt('thread/realtime/started', { threadId: 'child' });
  expect(toTraceItems(future, 'codex')[0]).toMatchObject({ kind: 'raw', label: 'Child notification · thread/realtime/started' });
  const row = traceRow(toTraceItems(delta, 'codex')[0]!, 1, CTX);
  expect(row.getAttribute('data-raw')).toBe('');
  expect((row as HTMLDetailsElement).open).toBe(false);
  expect(row.querySelector('summary')?.textContent).toContain('item/agentMessage/delta');
  expect(row.querySelector('pre')?.textContent).toContain('partial words');
});

test.each([
  ['thread/goal/updated', {
    threadId: 'child', turnId: 't', goal: {
      threadId: 'child', objective: 'child-only goal', status: 'blocked', tokenBudget: 5000,
      tokensUsed: 3500, timeUsedSeconds: 45, createdAt: 1791748370, updatedAt: 1791748415,
    },
  }],
  ['thread/tokenUsage/updated', {
    threadId: 'child', turnId: 't', tokenUsage: {
      total: { totalTokens: 1300, inputTokens: 1000, cachedInputTokens: 200, cacheWriteInputTokens: 50, outputTokens: 300, reasoningOutputTokens: 100 },
      last: { totalTokens: 150, inputTokens: 100, cachedInputTokens: 20, cacheWriteInputTokens: 5, outputTokens: 50, reasoningOutputTokens: 10 },
      modelContextWindow: 128000,
    },
  }],
] as const)('child %s keeps all installed-schema evidence in a closed labelled disclosure', (method, params) => {
  const body = receipt(method, params);
  const items = toTraceItems(body, 'codex');
  expect(items).toEqual([{ kind: 'raw', label: `Child notification · ${method}`, text: JSON.stringify(body) }]);
  const row = traceRow(items[0]!, 1, CTX);
  expect(row.tagName).toBe('DETAILS');
  expect((row as HTMLDetailsElement).open).toBe(false);
  expect(row.querySelector('summary')?.textContent).toBe(`Child notification · ${method}`);
  expect(row.querySelector('pre')?.textContent).toBe(JSON.stringify(body));
});

test.each([
  ['failed turn', { ...completedChildTurn, status: 'failed', error: {
    message: 'child-only failure', codexErrorInfo: 'contextWindowExceeded', additionalDetails: 'budget exhausted', misalignment: null,
  } }],
  ['interrupted turn', { ...completedChildTurn, status: 'interrupted' }],
  ['unknown turn status', { ...completedChildTurn, status: 'future-status' }],
  ['missing success evidence', { id: 't' }],
  ['completed turn with error', { ...completedChildTurn, error: { message: 'inconsistent success' } }],
  ['completed turn with items', { ...completedChildTurn, items: [{ type: 'agentMessage', id: 'i', text: 'child-only result' }] }],
  ['completed turn with extra detail', { ...completedChildTurn, detail: 'child-only extra evidence' }],
  ['completed turn with malformed timing', { ...completedChildTurn, durationMs: 'child-only timing detail' }],
] as const)('%s remains inspectable instead of disappearing', (_name, turn) => {
  const body = receipt('turn/completed', { threadId: 'child', turn });
  expect(toTraceItems(body, 'codex')).toEqual([{
    kind: 'raw', label: 'Child notification · turn/completed', text: JSON.stringify(body),
  }]);
});

test.each([
  ['failed', 'child-only startup failure', 'reauthenticationRequired'],
  ['cancelled', null, null],
  ['future-status', null, null],
  ['ready', 'contradictory error', null],
  ['ready', null, 'reauthenticationRequired'],
] as const)('MCP startup %s with error %s and reason %s remains inspectable', (status, error, failureReason) => {
  const body = receipt('mcpServer/startupStatus/updated', { threadId: 'child', name: 'tunel', status, error, failureReason });
  expect(toTraceItems(body, 'codex')).toEqual([{
    kind: 'raw', label: 'Child notification · mcpServer/startupStatus/updated', text: JSON.stringify(body),
  }]);
});

test('only positive empty success or startup bookkeeping is suppressed, never extra or missing evidence', () => {
  for (const status of ['starting', 'ready']) {
    const params = { threadId: 'child', name: 'tunel', status, error: null, failureReason: null };
    expect(toTraceItems(receipt('mcpServer/startupStatus/updated', params), 'codex')).toEqual([]);
    expect(toTraceItems(receipt('mcpServer/startupStatus/updated', { ...params, detail: 'child-only detail' }), 'codex')[0]?.kind).toBe('raw');
  }
  expect(toTraceItems(receipt('mcpServer/startupStatus/updated', { threadId: 'child', name: 'tunel', status: 'ready' }), 'codex')[0]?.kind).toBe('raw');
  expect(toTraceItems(receipt('turn/completed', { threadId: 'child', turn: completedChildTurn }), 'codex')).toEqual([]);
  expect(toTraceItems(receipt('turn/completed', { threadId: 'child', turn: completedChildTurn, detail: 'child-only outer detail' }), 'codex')[0]?.kind).toBe('raw');
});

test.each([
  ['system error', 'thread/status/changed', { threadId: 'child', status: { type: 'systemError' } }],
  ['unknown status', 'thread/status/changed', { threadId: 'child', status: { type: 'futureStatus' } }],
  ['status detail', 'thread/status/changed', { threadId: 'child', status: { type: 'idle', detail: 'child-only detail' } }],
  ['status outer error', 'thread/status/changed', { threadId: 'child', status: { type: 'idle' }, error: 'child-only error' }],
  ['goal-clear detail', 'thread/goal/cleared', { threadId: 'child', detail: 'child-only goal detail' }],
  ['turn start items', 'turn/started', { threadId: 'child', turn: { id: 't', items: [{ type: 'agentMessage', text: 'child-only words' }] } }],
  ['turn start error', 'turn/started', { threadId: 'child', turn: { id: 't', error: { message: 'child-only failure' } } }],
  ['turn start unknown detail', 'turn/started', { threadId: 'child', turn: { id: 't', detail: 'child-only detail' } }],
  ['turn start outer detail', 'turn/started', { threadId: 'child', turn: { id: 't' }, detail: 'child-only detail' }],
  ['thread start turns', 'thread/started', { thread: { id: 'child', turns: [{ id: 't', items: [{ text: 'child-only words' }] }] } }],
  ['thread start preview', 'thread/started', { thread: { id: 'child', preview: 'child-only preview' } }],
  ['thread start error', 'thread/started', { thread: { id: 'child', status: { type: 'systemError' } } }],
  ['thread start unknown detail', 'thread/started', { thread: { id: 'child', detail: 'child-only detail' } }],
  ['thread start outer detail', 'thread/started', { thread: { id: 'child' }, detail: 'child-only detail' }],
] as const)('child lifecycle %s remains in a closed disclosure', (_name, method, params) => {
  const body = receipt(method, params);
  const items = toTraceItems(body, 'codex');
  expect(items).toEqual([{ kind: 'raw', label: `Child notification · ${method}`, text: JSON.stringify(body) }]);
  const row = traceRow(items[0]!, 1, CTX) as HTMLDetailsElement;
  expect(row.tagName).toBe('DETAILS');
  expect(row.open).toBe(false);
  expect(row.querySelector('pre')?.textContent).toBe(JSON.stringify(body));
});

test('canonical empty child lifecycle shells remain folded', () => {
  for (const [method, params] of [
    ['thread/status/changed', { threadId: 'child', status: { type: 'idle' } }],
    ['thread/status/changed', { threadId: 'child', status: { type: 'notLoaded' } }],
    ['thread/goal/cleared', { threadId: 'child' }],
    ['turn/started', { threadId: 'child', turn: { id: 't' } }],
    ['turn/started', { threadId: 'child', turn: { ...completedChildTurn, status: 'inProgress', completedAt: null, durationMs: null } }],
    ['thread/started', { thread: { id: 'child' } }],
    ['thread/started', { threadId: 'child', thread: { id: 'child', status: { type: 'idle' }, preview: '', turns: [] } }],
  ] as const) {
    expect(toTraceItems(receipt(method, params), 'codex'), method).toEqual([]);
  }
});

// A turn the parent took because this child messaged it belongs to the
// child's conversation. The control plane delivers it as a
// `native/claude-peer-turn` receipt; the child's pane reads it as the parent
// answering, not as a raw record.
const peerTurn = (over: Record<string, unknown> = {}) => ({
  event_id: '["s","a11","[\\"s\\",\\"a11\\",\\"native/claude-peer-turn\\",null,\\"owner-reply-1\\"]"]',
  folds_fallback: false, diagnostic: null,
  raw: {
    method: 'native/claude-peer-turn',
    params: {
      sessionId: 's', agentId: 'a11', noticeUuid: 'meta-1',
      notice: {
        type: 'user', uuid: 'meta-1', isMeta: true, isSidechain: false, sessionId: 's',
        origin: { kind: 'peer', from: 'a11', body: 'counted to 1' },
        message: { role: 'user', content: 'Another Claude session sent a message:\n<agent-message from="a11">\ncounted to 1\n</agent-message>\n\nThat "other Claude session" is an agent' },
      },
      item: {
        type: 'assistant', uuid: 'owner-reply-1', parentUuid: 'meta-1', isSidechain: false, sessionId: 's',
        timestamp: '2026-10-12T04:07:52.005Z',
        message: { role: 'assistant', content: [{ type: 'text', text: 'Got it, 1 received.' }] },
      },
      ...over,
    },
  },
});

test('a peer-turn receipt reads as the parent answering this child, with the message it answered', () => {
  const items = toTraceItems(peerTurn());
  expect(items).toHaveLength(1);
  const item = items[0]!;
  expect(item.kind).toBe('nativePeerTurn');
  if (item.kind !== 'nativePeerTurn') throw new Error('unreachable');
  expect(item.answered).toBe('counted to 1');
  expect(item.items).toEqual([{ kind: 'text', role: 'assistant', text: 'Got it, 1 received.' }]);
  const row = traceRow(item, 1, { ...CTX, modelId: 'child' });
  expect(row.getAttribute('data-native-peer-turn')).toBe('owner-reply-1');
  expect(row.textContent).toContain('Got it, 1 received.');
  expect(row.textContent).toContain('counted to 1');
  expect(row.querySelector('.tline.is-assistant, .tline')).not.toBeNull();
  expect(row.querySelector('pre')?.textContent, 'the source stays behind a disclosure, not as the row').toContain('native/claude-peer-turn');
});

test('a peer-turn receipt whose item is not a root record of its session stays raw', () => {
  const sidechain = peerTurn({ item: { type: 'assistant', uuid: 'x', isSidechain: true, agentId: 'a11', message: { content: [{ type: 'text', text: 'no' }] } } });
  expect(toTraceItems(sidechain)[0]!.kind).toBe('raw');
  const noNotice = peerTurn({ notice: null });
  expect(toTraceItems(noNotice)[0]!.kind).toBe('raw');
});

test('a peer-turn result record draws as the turn ending, carrying its last words', () => {
  const ended = peerTurn({ item: { type: 'result', subtype: 'success', uuid: 'result-1', session_id: 's', result: 'done counting', is_error: false } });
  const items = toTraceItems(ended);
  expect(items[0]!.kind).toBe('nativePeerTurn');
  if (items[0]!.kind !== 'nativePeerTurn') throw new Error('unreachable');
  expect(items[0]!.items[0]).toEqual(expect.objectContaining({ kind: 'result' }));
});

// ---------- a sub-agent's own records, read in its own conversation ----------
//
// Shapes captured on 17 October 2026 (Claude
// Code 2.1.296, Codex 0.162.1), cut to the fields the reader looks at.

test('a Claude child\'s task is its first message, and its ending a note', () => {
  expect(toTraceItems({ type: 'system', subtype: 'task_started', task_id: 'a1', task_type: 'local_agent',
    description: 'seq-a', prompt: 'Reply with exactly: child seq-a done' }))
    .toEqual([{ kind: 'text', role: 'user', text: 'Reply with exactly: child seq-a done', author: 'Task from parent' }]);
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'a1', status: 'failed',
    summary: 'Agent terminated early' })).toEqual([{ kind: 'note', text: 'Sub-agent failed' }]);
});

// Claude sends task_notification for every task, not only a sub-agent's: a
// shell command it ran as a task ends the same way, and was drawn "Sub-agent
// completed" in a conversation that launched no sub-agent. Shapes measured on
// Claude Code 2.1.312 on 1 November 2026:
// a sub-agent's task id starts "a" and a completed one carries `usage` (a
// failed one does not); a shell's id starts "b" and never carries `usage`.
test('a shell task\'s ending is a background task, not a sub-agent', () => {
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'bnb1sg3cl',
    tool_use_id: 'toolu_01', status: 'completed', summary: 'Find recently active ledgers and directories' }))
    .toEqual([{ kind: 'note', text: 'Background task completed' }]);
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'b1', status: 'stopped' }))
    .toEqual([{ kind: 'note', text: 'Background task stopped' }]);
  // A sub-agent's, by either mark.
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'adb68b1efb4cfacfb',
    status: 'completed', usage: { total_tokens: 1 } })).toEqual([{ kind: 'note', text: 'Sub-agent completed' }]);
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'zz', status: 'completed',
    usage: { total_tokens: 1 } })).toEqual([{ kind: 'note', text: 'Sub-agent completed' }]);
});

test('sub-agent bookkeeping draws nothing rather than raw JSON', () => {
  for (const subtype of ['task_progress', 'task_updated', 'background_tasks_changed', 'hook_started', 'hook_response']) {
    expect(toTraceItems({ type: 'system', subtype, task_id: 'a1' })).toEqual([]);
  }
  // A background shell's own task is not a sub-agent's task.
  expect(toTraceItems({ type: 'system', subtype: 'task_started', task_type: 'local_bash', prompt: 'sleep' })).toEqual([]);
  // An unknown system record still shows as itself.
  expect(toTraceItems({ type: 'system', subtype: 'something_new' })[0]?.kind).toBe('raw');
});

test('a Codex inter-agent message reads as words, on the side its author is', () => {
  const message = (author: string, recipient: string) => ({
    method: 'rawResponseItem/completed',
    params: { threadId: 'owner', item: { type: 'agent_message', id: 'm', author, recipient,
      content: [{ type: 'input_text', text: '1\n2\n3' }] } },
  });
  expect(toTraceItems(message('/root/count', '/root'), 'codex'))
    .toEqual([{ kind: 'text', role: 'assistant', text: '1\n2\n3', author: '/root/count' }]);
  expect(toTraceItems(message('/root', '/root/count'), 'codex')[0]).toMatchObject({ role: 'user' });
});

test('an empty thinking block is a thinking signal, and real reasoning a closed disclosure', () => {
  const thinking = (text: string) => ({ type: 'assistant', message: { role: 'assistant',
    content: [{ type: 'thinking', thinking: text, signature: 'sig' }] } });
  const empty = { type: 'thinking', thinking: '', signature: 'sig' };
  expect(toTraceItems(thinking(''))).toEqual([{ kind: 'thinkingSignal', source: 'claude-block', raw: empty }]);
  expect(toTraceItems(thinking('weighing it\nfurther'))[0]).toMatchObject({ kind: 'tool', name: 'thinking', detail: 'weighing it\nfurther' });
  // Beside text, an empty thinking block is still named; the tail draws only
  // the text (`drawnItems`, session-tail.test.ts).
  expect(toTraceItems({ type: 'assistant', message: { role: 'assistant', content: [
    empty, { type: 'text', text: 'done' }] } }))
    .toEqual([{ kind: 'thinkingSignal', source: 'claude-block', raw: empty }, { kind: 'text', role: 'assistant', text: 'done' }]);
});

test('Codex start-up and moderation bookkeeping draws nothing, a warning a note, a failure stays visible', () => {
  expect(toTraceItems({ method: 'turn/moderationMetadata', params: { threadId: 't', metadata: {} } }, 'codex')).toEqual([]);
  expect(toTraceItems({ method: 'mcpServer/startupStatus/updated', params: { threadId: 't', name: 'x', status: 'ready', error: null } }, 'codex')).toEqual([]);
  expect(toTraceItems({ method: 'mcpServer/startupStatus/updated', params: { threadId: 't', name: 'x', status: 'failed', error: 'boom' } }, 'codex')[0]?.kind).toBe('raw');
  expect(toTraceItems({ method: 'warning', params: { threadId: 't', message: 'Your config file has an unknown key' } }, 'codex'))
    .toEqual([{ kind: 'note', text: 'Your config file has an unknown key' }]);
});

// Codex tells a client the folder is not yet trusted, and announces what it
// has deprecated, as notifications whose only content is a `summary`. The
// operator chose "A quiet grey line" over an unrecognised-record row.
test('a Codex configWarning or deprecationNotice is one grey note; one without a summary stays raw', () => {
  // Verbatim from a capture of 27 August 2026
  // (codex-cli 0.149.1), the params of the line it recorded.
  const measured = {
    summary: 'Project-local config, hooks, and exec policies are disabled in the following folders until the project is trusted, but skills still load.\n    1. /home/op/Programs/my_projects/tunel/.codex\n       To load project-local config, hooks, and exec policies, add /home/op/Programs/my_projects/tunel as a trusted project in /home/op/Programs/my_projects/tunel/notes/tmp/codex-refusal-probe-home/config.toml.\n',
    details: null,
  };
  expect(toTraceItems({ method: 'configWarning', params: measured }, 'codex'))
    .toEqual([{ kind: 'note', text: measured.summary }]);
  // The line the walkthrough's fake Codex sends on every initialize.
  const fake = { summary: 'Project-local config, hooks, and exec policies are disabled until the project is trusted.', details: null };
  expect(toTraceItems({ method: 'configWarning', params: fake }, 'codex'))
    .toEqual([{ kind: 'note', text: fake.summary }]);
  expect(toTraceItems({ method: 'deprecationNotice', params: { summary: 'Flag --x is deprecated', details: 'use --y' } }, 'codex'))
    .toEqual([{ kind: 'note', text: 'Flag --x is deprecated' }]);
  for (const method of ['configWarning', 'deprecationNotice']) {
    expect(toTraceItems({ method, params: { details: null } }, 'codex')[0]?.kind).toBe('raw');
    expect(toTraceItems({ method, params: { summary: 7 } }, 'codex')[0]?.kind).toBe('raw');
    expect(toTraceItems({ method, params: 'nope' }, 'codex')[0]?.kind).toBe('raw');
  }
});

// The sentence a running Codex resident stored on every thread before the
// resident began asking Codex not to send it, verbatim from a capture.
const UNSTABLE_FEATURES =
  'Under-development features enabled: default_mode_request_user_input. Under-development features are ' +
  'incomplete and may behave unpredictably. To suppress this warning, set ' +
  '`suppress_unstable_features_warning = true` in /home/op/.codex/config.toml.';

// Both places it is stored: on the owner's own trace as the app-server's
// notification, and on a child's trace inside the control plane's receipt.
// Nothing is drawn for either — no note, no placeholder.
test('the Codex unfinished-features warning draws nothing, on the owner or in a child pane', () => {
  expect(toTraceItems({ method: 'warning', params: { threadId: 't', message: UNSTABLE_FEATURES } }, 'codex'))
    .toEqual([]);
  expect(toTraceItems({
    event_id: 'e1', raw: { method: 'warning', params: { threadId: 'child', message: UNSTABLE_FEATURES } },
  }, 'codex')).toEqual([]);
  // Any other warning a child is sent stays visible.
  expect(toTraceItems({
    event_id: 'e2', raw: { method: 'warning', params: { threadId: 'child', message: 'something else' } },
  }, 'codex')).toHaveLength(1);
});

// Stored by residents that ran before the setting stopped being sent. The
// subtype stays in the vocabulary (the test above pins that); reading it draws
// nothing, on either harness.
test('an allowlist-ignored note already in the store draws nothing', () => {
  const rec = {
    type: 'tunel', subtype: 'allowed_tools_not_applied',
    detail: "this harness has no tool allowlist; what it may do without asking comes from its sandbox and the operator's own configuration",
  };
  expect(toTraceItems(rec, 'codex')).toEqual([]);
  expect(toTraceItems(rec)).toEqual([]);
});

test('a valid Codex turn boundary draws nothing and a malformed one stays visible', () => {
  expect(toTraceItems({
    type: 'tunel', subtype: 'codex_turn_completed', turn_id: 'turn-1',
  }, 'codex')).toEqual([]);
  expect(toTraceItems({
    type: 'tunel', subtype: 'codex_turn_completed',
  }, 'codex')).toEqual([{
    kind: 'raw', text: JSON.stringify({ type: 'tunel', subtype: 'codex_turn_completed' }),
  }]);
});

// ---------- records measured on codex-cli 0.163.0 (harness-2026-10-20) ----------

/** One stored body from the 2026-10-20 capture fixture, by its `_shape`, with
 *  the naming key taken off so the reader sees exactly what the shim stored. */
function measured(shape: string): Record<string, unknown> {
  const path = join(__dirname, 'fixtures/harness-2026-10-20/trace-records.jsonl');
  for (const line of readFileSync(path, 'utf8').split('\n')) {
    if (line.trim() === '') continue;
    const { _shape, ...body } = JSON.parse(line) as Record<string, unknown>;
    if (_shape === shape) return body;
  }
  throw new Error(`no fixture line for ${shape}`);
}

// The owner's own thread starting: a boundary across the conversation, as a
// lifecycle mark is drawn, with the harness's own time on it rather than the
// frame's.
test('an owner thread/started draws a "Session started" boundary at its own time', () => {
  const body = measured('codex thread/started');
  const items = toTraceItems(body, 'codex');
  expect(items).toEqual([{ kind: 'sessionStarted', at: 1792512410 * 1000 }]);
  const row = traceRow(items[0]!, 5, CTX);
  expect(row.className).toContain('lifemark');
  expect(row.querySelector('.lifemark-line .rule')).not.toBeNull();
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.querySelector('[data-raw]')).toBeNull();
  // No server subtype is claimed for it: the mark word belongs to the control plane.
  expect(row.getAttribute('data-lifecycle')).toBeNull();
  expect(row.querySelector('.eyebrow')?.textContent)
    .toBe(`Session started · ${clockTime(1792512410 * 1000)}`);
});

test('an owner thread/started without a usable createdAt falls back to the frame time', () => {
  const body = measured('codex thread/started');
  const thread = { ...(body.params as { thread: Record<string, unknown> }).thread };
  delete thread.createdAt;
  const items = toTraceItems({ ...body, params: { thread } }, 'codex');
  expect(items).toEqual([{ kind: 'sessionStarted' }]);
  const at = Date.UTC(2026, 9, 20, 7, 41);
  expect(traceRow(items[0]!, at, CTX).querySelector('.eyebrow')?.textContent)
    .toBe(`Session started · ${clockTime(at)}`);
  expect(toTraceItems({ ...body, params: { thread: { ...thread, createdAt: 'soon' } } }, 'codex'))
    .toEqual([{ kind: 'sessionStarted' }]);
});

// A child's start keeps today's reading: a plain record naming a parent thread
// is not this session starting, and a child's receipt is read in its own pane.
test('a child thread/started is not drawn as the session starting', () => {
  const body = measured('codex thread/started');
  const thread = { ...(body.params as { thread: Record<string, unknown> }).thread, parentThreadId: 'owner-thread' };
  const plain = toTraceItems({ ...body, params: { thread } }, 'codex');
  expect(plain).toHaveLength(1);
  expect(plain[0]!.kind).toBe('raw');
  const receipt = toTraceItems({ event_id: 'e1', raw: { method: 'thread/started', params: { thread } } }, 'codex');
  expect(receipt).toHaveLength(1);
  expect(receipt[0]).toMatchObject({ kind: 'raw', label: 'Child notification · thread/started' });
});

// A turn that changed a thread setting is followed by the new settings. One
// quiet grey line naming the model and the effort; a part the harness did not
// say is left out, and with neither there is nothing to say.
test('a thread/settings/updated draws one note naming the model and the effort', () => {
  const body = measured('codex thread/settings/updated');
  expect(toTraceItems(body, 'codex')).toEqual([{ kind: 'note', text: 'Model: gpt-6-luna · effort low' }]);
  const params = body.params as { threadId: string; threadSettings: Record<string, unknown> };
  const without = (key: string) => {
    const threadSettings = { ...params.threadSettings };
    delete threadSettings[key];
    return { ...body, params: { ...params, threadSettings } };
  };
  expect(toTraceItems(without('effort'), 'codex')).toEqual([{ kind: 'note', text: 'Model: gpt-6-luna' }]);
  expect(toTraceItems(without('model'), 'codex')).toEqual([{ kind: 'note', text: 'Effort: low' }]);
  const neither = { ...body, params: { ...params, threadSettings: { ...params.threadSettings, model: null, effort: null } } };
  expect(toTraceItems(neither, 'codex')).toEqual([]);
  const row = traceRow(toTraceItems(body, 'codex')[0]!, 0, CTX);
  expect(row.className).toContain('is-note');
  expect(row.querySelector('[data-raw]')).toBeNull();
});

test('an owner thread/started with no thread id is not drawn as the session starting', () => {
  for (const thread of [{}, { id: '' }, { id: 7, createdAt: 1792512410 }]) {
    const items = toTraceItems({ method: 'thread/started', params: { thread } }, 'codex');
    expect(items, JSON.stringify(thread)).toHaveLength(1);
    expect(items[0]!.kind, JSON.stringify(thread)).toBe('raw');
  }
});

// ---------- bookkeeping hidden, rate limits read ----------

const BOOKKEEPING = [
  'codex thread/readState/changed owner',
  'codex account/updated',
  'codex account/rateLimits/updated',
  'codex remoteControl/status/changed',
] as const;

test.each(BOOKKEEPING)('%s draws nothing', (shape) => {
  expect(toTraceItems(measured(shape), 'codex')).toEqual([]);
});

test.each(BOOKKEEPING)('%s with one unexpected param key is still drawn raw', (shape) => {
  const body = measured(shape);
  const changed = { ...body, params: { ...(body.params as object), surprise: 1 } };
  const items = toTraceItems(changed, 'codex');
  expect(items.length).toBe(1);
  expect(items[0]!.kind).toBe('raw');
});

// The harness never put this notification on a child thread in the measured
// runs, so this line is the owner's with its thread id swapped for the
// child's: it checks the child path folds the shape, not that a child sent it.
test('a thread/readState/changed on the child path draws nothing', () => {
  const body = measured('codex thread/readState/changed child');
  expect(toTraceItems(body, 'codex')).toEqual([]);
});

test('a thread/readState/changed on the child path with an extra key is not folded', () => {
  const body = measured('codex thread/readState/changed child');
  const changed = { ...body, params: { ...(body.params as object), surprise: 1 } };
  expect(toTraceItems(changed, 'codex')).not.toEqual([]);
});

test.each(['claude rate_limit_event allowed', 'claude rate_limit_event allowed_warning'])(
  '%s draws nothing', (shape) => {
    expect(toTraceItems(measured(shape))).toEqual([]);
  });

// The fixture line with its status edited: no rejected event was captured.
test('a rate_limit_event whose status is rejected is drawn raw', () => {
  const body = measured('claude rate_limit_event allowed');
  const info = { ...(body.rate_limit_info as object), status: 'rejected' };
  const items = toTraceItems({ ...body, rate_limit_info: info });
  expect(items.length).toBe(1);
  expect(items[0]!.kind).toBe('raw');
});

// ---------- the thinking signal (measured lines, harness-2026-10-20) ----------
//
// Operator, verbatim: "change those messages to a little animation of two
// engines rotating in just above the text-box on the right. This does not
// apply to the messages that say 'thinking' but that one can actually read the
// content and see the model's thoughts, only to those that say 'unrecognised
// message' and that actually represent the model thinking."
//
// The reader names these records and decides nothing about them: whether a
// signal draws a row or turns the gears is the tail's question (`drawnItems`).

test('Claude thinking_tokens is a thinking signal', () => {
  const body = measured('claude system/thinking_tokens');
  expect(toTraceItems(body)).toEqual([{ kind: 'thinkingSignal', source: 'claude-tokens', raw: body }]);
});

test('a Claude assistant record holding only empty thinking is a thinking signal', () => {
  const body = measured('claude assistant empty thinking');
  const items = toTraceItems(body);
  expect(items).toHaveLength(1);
  expect(items[0]).toMatchObject({ kind: 'thinkingSignal', source: 'claude-block' });
});

test('a thinking block with words is still the readable disclosure', () => {
  const body = measured('claude assistant empty thinking');
  const message = body.message as Record<string, unknown>;
  const content = (message.content as Record<string, unknown>[]).map((b) => ({ ...b, thinking: 'weighing it' }));
  const items = toTraceItems({ ...body, message: { ...message, content } });
  expect(items[0]).toMatchObject({ kind: 'tool', name: 'thinking', detail: 'weighing it' });
});

test.each([
  ['codex reasoning item/started', 'started'],
  ['codex reasoning item/completed', 'completed'],
] as const)('an empty Codex %s is a thinking signal, phase %s', (shape, phase) => {
  const body = measured(shape);
  expect(toTraceItems(body, 'codex')).toEqual([{ kind: 'thinkingSignal', source: 'codex-reasoning', phase, raw: body }]);
});

test('a Codex reasoning item with summary words is still a note', () => {
  expect(toTraceItems(measured('codex reasoning with summary text'), 'codex')).toEqual([{
    kind: 'note', text: '**Listing the files**\n\nI will run `ls -1` once and tabulate what it prints.',
  }]);
});

test('a thinking signal reaching traceRow directly draws the raw row it drew before', () => {
  const body = measured('codex reasoning item/completed');
  const row = traceRow(toTraceItems(body, 'codex')[0]!, 1, CTX);
  expect(row.hasAttribute('data-raw')).toBe(true);
  expect(row.querySelector('pre')?.textContent).toBe(JSON.stringify(body));
});

// ---------- formatted model bubbles ----------
//
// Operator, verbatim: "the messages that the agents send tend to be in
// markdown. However, tunel displays them plainly and reading the tables the
// agents make is difficult."

const TABLE_REPLY = '| File | Kind |\n|---|---|\n| data.csv | CSV data file |\n\n**There is 1 file.**';
const PLAIN = { formatMessages: false, thinkingAnimation: true };

test('a model bubble is drawn from markdown: a table is a table', () => {
  const row = traceRow({ kind: 'text', role: 'assistant', text: TABLE_REPLY }, 1, CTX);
  const bubble = row.querySelector('.tbubble')!;
  expect(bubble.classList.contains('is-md')).toBe(true);
  expect(bubble.querySelector('table')).not.toBeNull();
  expect(bubble.querySelector('strong')?.textContent).toBe('There is 1 file.');
  expect(bubble.textContent).not.toContain('|---|');
});

test('with Format messages off a model bubble is its words exactly', () => {
  const row = traceRow({ kind: 'text', role: 'assistant', text: TABLE_REPLY }, 1, { ...CTX, display: PLAIN });
  const bubble = row.querySelector('.tbubble')!;
  expect(bubble.classList.contains('is-md')).toBe(false);
  expect(bubble.querySelector('table')).toBeNull();
  expect(bubble.textContent).toBe(TABLE_REPLY);
});

test("the operator's own words are never formatted", () => {
  const row = traceRow({ kind: 'text', role: 'user', text: TABLE_REPLY }, 1, CTX);
  const bubble = row.querySelector('.tbubble')!;
  expect(bubble.classList.contains('is-md')).toBe(false);
  expect(bubble.textContent).toBe(TABLE_REPLY);
});

test("a sub-agent's message to its parent is formatted like any model bubble", () => {
  const row = traceRow({ kind: 'text', role: 'assistant', text: TABLE_REPLY, author: '/root/child' }, 1, CTX);
  expect(row.querySelector('.tbubble.is-md table')).not.toBeNull();
});

test('the measured Codex table reply draws a table', () => {
  const items = toTraceItems(measured('codex agentMessage table'), 'codex');
  const row = traceRow(items[0]!, 1, CTX);
  expect(row.querySelectorAll('.tbubble table tr')).toHaveLength(4);
});
