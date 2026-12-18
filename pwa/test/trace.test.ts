// @vitest-environment jsdom
// Use jsdom to test rendering as well as parsing. Keep subtype, wording and
// row assertions together so a parsed subtype cannot lack a rendered form.
// The parser-only tests also run here, although they require no DOM.
import { test, expect, vi } from 'vitest';
import {
  toTraceItems, suggestionLabel, RECORD_TYPES, TUNEL_SUBTYPES, APPROVAL_OUTCOMES,
  type TraceItem,
} from '../src/model/trace-rows.js';
import { traceRow, type TraceContext } from '../src/views/session-parts.js';
import { type SessionState } from '../src/views/session.js';
import { renderSessionFixture as renderSession } from './helpers/session-fixture.js';
import type { Frame } from '../src/wire.js';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { clockTime } from '../src/views/parts.js';
import { failureLead } from '../src/model/trace-rows.js';
import { GRANT_OUTCOME_PREVIEW, GRANT_PHASE_PREVIEW, GRANT_REASON_SENTENCE, NOTE_TITLE, RECORD_TITLE, STARTED_TITLE, recordPreview } from '../src/model/trace-words.js';

const titleOf = (row: Element) => row.querySelector('[data-record-title]')?.textContent;
const previewOf = (row: Element) => row.querySelector('[data-record-preview]')?.textContent;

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
    const said = GRANT_PHASE_PREVIEW[phase as keyof typeof GRANT_PHASE_PREVIEW];
    // The thing restarted is a resident, never a session.
    expect(previewOf(row)).not.toMatch(/session/i);
    if (phase === 'awaiting-registration') {
      expect(previewOf(row)).toBe(said);
      expect(row.textContent).not.toContain('old revision remains in force');
    }
    if (phase === 'rolling-back') {
      // A reason with a sentence follows the phase's own words.
      expect(row.hasAttribute('data-grant-reason')).toBe(true);
      expect(previewOf(row)).toBe(`${said} ${GRANT_REASON_SENTENCE['harness-configuration-changed']}`);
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
  expect(row.querySelector('[data-unfold-text]')?.textContent).toContain(JSON.stringify(record, null, 2));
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
  expect(row.getAttribute('data-grant-effective-revision')).toBe('desired-r5');
  expect(previewOf(row)).toBe(GRANT_OUTCOME_PREVIEW.effective);
  expect(previewOf(row)).not.toContain('desired-r5');
  expect(row.querySelector('[data-unfold-text]')?.textContent).toContain('desired-r5');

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
  expect(expired.textContent).toContain('Expired. Nothing changed. The model was told you were away.');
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
  // One real harness process fed two messages emitted two init records with
  // the same session id. Treat init as per-turn context, or the conversation
  // would falsely announce a session restart after every message.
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
  // The server's own text names a byte count, so it is not drawn.
  const items = toTraceItems({ text: 'too large (204830 bytes)', omitted_bytes: 204830 });
  expect(items).toEqual([{ kind: 'note', text: 'Too large to show.', omittedBytes: 204830 }]);
});

test('a withheld record with no text still explains itself', () => {
  const items = toTraceItems({ omitted_bytes: 99000 });
  expect(items[0]).toMatchObject({ kind: 'note', omittedBytes: 99000 });
  expect((items[0] as { text: string }).text).toBe('Too large to show.');
});

// Preserve unrecognised records as raw JSON so new shapes remain visible.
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
  // Skill content and operator text share the same user-record shape. Only
  // the control plane's `tunel_origin: operator` marker distinguishes typed
  // input, so an unmarked user record must not be attributed to the operator.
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
      // Stored ordinary questions omit `is_secret` because the control plane
      // skips false values. Absence must still mean a visible answer.
      isSecret: false,
      options: [
        { label: 'Tabs', description: 'Tab characters' },
        { label: 'Spaces', description: 'Space characters' },
      ],
    }],
  });
});

// Preserve `is_secret` through card validation so the renderer can hide
// the answer. Rendering behaviour is tested in `views/approval.test.ts`.
test('a question marked secret keeps that fact through validation', () => {
  const items = toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r3s', tool_name: 'requestUserInput',
    display_name: 'Question', description: null, reason: null,
    card: {
      card: 'question',
      // Wire options are a `Vec`, so no options means `[]`, not null. Older
      // stored cards also lack `header` and `multi_select`.
      questions: [{ question: 'Paste the deploy token', is_secret: true, options: [] }],
    },
    suggestions: [],
  });
  expect(items[0]).toMatchObject({
    kind: 'approval',
    card: { card: 'question', questions: [{ question: 'Paste the deploy token', isSecret: true, options: [] }] },
  });
});

// A nonboolean `is_secret` provides no valid secrecy setting. Defaulting
// it to false could expose an answer intended to be hidden. Keep the entire
// record raw instead of constructing an interactive question with guessed policy.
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
    card: { card: 'permission' },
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

// Preserve `answer_withheld` from the stored resolution. Otherwise a hidden
// answer renders indistinguishably from an empty answer.
test('a resolved record says when the answer was kept out of the trace', () => {
  const withheld = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered',
    answer_withheld: true,
  });
  expect(withheld).toEqual([
    { kind: 'approvalResolved', requestId: 'r1', outcome: 'answered', answerWithheld: true },
  ]);
});

// Ignore a malformed optional flag without discarding the resolution, as
// for `suggestion_applied`. A nonboolean cannot establish whether an answer
// was withheld.
test('a withheld flag that is not a boolean costs the footnote and not the record', () => {
  expect(toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered',
    answer_withheld: 'yes',
  })).toEqual([{ kind: 'approvalResolved', requestId: 'r1', outcome: 'answered' }]);
});

// A voluntary note applies to the card, not to a secret question. Preserve
// the note separately from withheld answers so it can render on resolution.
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
  expect(item.suggestions[0]!.label).toMatch(/edits.*until it restarts/i);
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

// Lifecycle records come from the control plane. Match subtype semantics
// from `MarkKind::as_subtype` and the marks table in
// `crates/tunel-cp/src/lifecycle.rs`. The walkthrough checks delivery to a
// screen. Unit tests also cover wording for transitions it cannot cheaply
// produce.

/** The expected marks match state-pill shapes: filled for live, hollow for ended, and halt
 *  colour for unreachable. Keep expected wording independent of the source
 *  table so an implementation wording change cannot also change the oracle. */
const MARKS: [string, { tone: string; label: string; detail?: string }][] = [
  ['handed_off', {
    tone: 'ended',
    label: 'Handed off',
    detail: 'Anything said there is not recorded here until it is picked back up.',
  }],
  ['picked_up', { tone: 'live', label: 'Picked up' }],
  ['resumed', { tone: 'live', label: 'Resumed' }],
  ['interrupted', { tone: 'live', label: 'Relaunched' }],
  ['stopped', { tone: 'ended', label: 'Stopped' }],
  ['exited', { tone: 'ended', label: 'Ended' }],
  ['unreachable', { tone: 'lost', label: 'Lost contact' }],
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

// Older stored `handed_off` and `picked_up` records contain only a subtype.
// Keep reading them after adding timestamped entries to `marks_owed`, or
// historical conversations would lose their handoff boundaries.
test.each(['handed_off', 'picked_up'])(
  'a stored %s record from before the transition carried its own time still reads',
  (subtype) => {
    const items = toTraceItems({ type: 'tunel', subtype });
    const item = items[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
    expect(item.kind).toBe('lifecycle');
    expect(item.mark).toBe(subtype);
    // Legacy records lack `state_since`. Use the frame timestamp.
    expect(item.at).toBeUndefined();
  },
);

// The stop mark reads the same reason sentences as the resident's row on the
// landing. A reason this build has no sentence for never reaches the line: it
// is kept as `unmapped` prose, for the disclosure on the mark's label.
test('a stop mark carries the row\'s reason as a sentence, and an unknown reason only as unmapped prose', () => {
  const known = toTraceItems({
    type: 'tunel', subtype: 'unreachable', state_since: 42,
    reason: 'Lost contact — may still be running',
  })[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
  expect(known.reason).toBe('Lost contact. It may still be running.');
  expect(known.unmapped).toBeUndefined();
  const memory = toTraceItems({
    type: 'tunel', subtype: 'stopped', state_since: 42, reason: 'stopped at a memory limit',
  })[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
  expect(memory.reason).toBe('Stopped at its memory limit.');
  const unknown = toTraceItems({
    type: 'tunel', subtype: 'unreachable', state_since: 42,
    reason: "this resident's connection ended and its process could not be confirmed gone",
  })[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
  expect(unknown.reason).toBeUndefined();
  expect(unknown.unmapped).toBe(
    "this resident's connection ended and its process could not be confirmed gone",
  );
});

test('lost contact is Lost contact', () => {
  const item = toTraceItems({ type: 'tunel', subtype: 'unreachable', state_since: 1 })[0] as
    Extract<TraceItem, { kind: 'lifecycle' }>;
  expect(item.label).toBe('Lost contact');
});

// Lifecycle and approval records share the `tunel` subtype namespace.
// Lifecycle dispatch must leave approval requests and resolutions reachable.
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

// Later servers can add subtypes. Preserve them as visible raw records
// rather than omit them from the conversation.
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
  const raw = row.querySelector('[data-spawn-envelope]') as HTMLElement | null;
  expect(raw?.textContent).toBe(`A sub-agent launch ended with this record.\n\n${JSON.stringify(body, null, 2)}`);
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
    expect(row.querySelector('[data-unfold-text]')?.textContent).toContain('child-only words');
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
  expect(row.querySelector('[data-unfold-text]')?.textContent).toContain('child report');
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
  expect(titleOf(row)).toBe('context');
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

// A malformed timestamp does not invalidate the lifecycle subtype. Preserve
// the boundary and fall back to frame time instead of losing its typed meaning.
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

// A lifecycle transition is something the computer says: a record bubble,
// never a participant's message bubble.
test('a lifecycle mark is drawn as a record bubble, not as a message', () => {
  const row = lifecycleRow({ type: 'tunel', subtype: 'stopped', state_since: 0 });
  expect(row.classList.contains('record-bubble')).toBe(true);
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.getAttribute('data-role')).toBeNull();
});

test('the row names its subtype, so what it is can be read without parsing the prose', () => {
  const row = lifecycleRow({ type: 'tunel', subtype: 'exited', state_since: 0 });
  expect(row.getAttribute('data-lifecycle')).toBe('exited');
  expect(row.getAttribute('data-line')).toBe('');
});

// A one-shot process can enqueue a marker in `marks_owed` that is appended
// only after daemon restart. Show `state_since`, not frame append time, so
// delayed writes do not misdate the transition.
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

// Reasons explain transitions the operator did not request.
test('the reason is on the row, not only in the record', () => {
  const row = lifecycleRow({
    type: 'tunel', subtype: 'stopped', state_since: 0, reason: 'Never started',
  });
  expect(row.hasAttribute('data-lifecycle-reason')).toBe(true);
  expect(previewOf(row)).toBe('Never started.');
});

test('a reason with no sentence in this build is not drawn as a line', () => {
  const row = lifecycleRow({
    type: 'tunel', subtype: 'stopped', state_since: 0,
    reason: 'this resident was launched but never connected, and its process is gone',
  });
  expect(row.hasAttribute('data-lifecycle-reason')).toBe(false);
  expect(row.querySelector('summary')?.textContent).not.toContain('never connected');
  expect(row.querySelector('[data-unfold-text]')?.textContent).toContain('never connected');
});

test('a mark nobody explained draws no empty explanation', () => {
  const row = lifecycleRow({ type: 'tunel', subtype: 'stopped', state_since: 0 });
  expect(row.hasAttribute('data-lifecycle-reason')).toBe(false);
  expect(row.querySelector('[data-record-preview]')).toBeNull();
});

// The bubble carries the mark's tone, so live, ended and lost can be told
// apart without parsing the words.
test.each([
  ['resumed', 'live'],
  ['stopped', 'ended'],
  ['unreachable', 'lost'],
])('the %s mark carries its tone', (subtype, tone) => {
  const row = lifecycleRow({ type: 'tunel', subtype, state_since: 0 });
  expect(row.getAttribute('data-tone')).toBe(tone);
});

// The `unreachable` state does not confirm termination. Distinguish it from
// `stopped` so the operator can identify a resident that needs investigation.
test('a resident nobody could confirm down is drawn apart from one that stopped', () => {
  const lost = lifecycleRow({ type: 'tunel', subtype: 'unreachable', state_since: 0 });
  const ended = lifecycleRow({ type: 'tunel', subtype: 'stopped', state_since: 0 });
  expect(lost.getAttribute('data-tone')).toBe('lost');
  expect(ended.getAttribute('data-tone')).not.toBe('lost');
});

// A `refused` marker records no lifecycle transition. It carries command
// and reason vocabulary instead of parser error prose: an unknown field
// error could include sender-controlled bytes. Compose displayed text from
// app tables. Match `marker_body` in
// `crates/tunel-cp/src/daemon/held_import.rs`.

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
    label: 'Stop refused',
    detail: 'Stop was refused. It was not understood.',
    at: 1_755_000_000_000,
  }]);
});

/** The literal display expectations are independent of the source table so
 *  changing implementation wording alone fails. */
const COMMANDS: [string, string][] = [
  ['dictate_begin', 'Dictate'],
  ['stop', 'Stop'],
  ['launch', 'Launch'],
  ['resume', 'Pick up'],
  ['forget', 'Remove'],
  ['approval_response', 'Answer'],
  ['chat', 'Message'],
  ['notify', 'Alerts'],
  // Deploy frames have no session, but the refusal boundary can resolve
  // `model_id` generically from an envelope. These commands can therefore
  // reach a session trace, not only the control-channel refusal list.
  ['deploy_response', 'Answer deploy'],
  ['deploy_enroll', 'Enroll deploy key'],
  ['preview', 'Preview'],
  ['compact', 'Compact'],
  ['set_harness_model', 'Switch model'],
  // Distinguish removing a phone from `forget`, which removes a session.
  ['revoke_device', 'Remove device'],
  ['cancel_native', 'Cancel'],
];

test.each(COMMANDS)('a refused %s says which command it was, in the phone’s own words', (command, word) => {
  const row = refusedRow(refused({ command }));
  expect(titleOf(row)).toBe(`${word} refused`);
  // "<Command> was refused." only restates the title, so the preview is the reason.
  expect(previewOf(row)).toBe('It was not understood.');
  // Render the display vocabulary rather than raw protocol command names.
  expect(row.textContent).not.toContain(command);
});

const REASONS: [string, string][] = [
  ['missing_field', 'It was not understood.'],
  ['wrong_type', 'It was not understood.'],
  ['unknown_field', 'It was not understood.'],
  ['unknown_action', 'It was not understood.'],
  ['malformed', 'It was not understood.'],
  // These reasons are not malformed-request errors. Keep their approved
  // wording independent of the source table so rewording fails the test.
  ['unknown_model', 'It named a resident this computer is not running. Start it again.'],
  ['stale', 'It was signed too long ago. Send it again.'],
  ['replayed', 'It had already been carried out once.'],
];

test.each(REASONS)('a refused command reads "<Command> refused" over "<Command> was refused. <Sentence>" (%s)', (because, sentence) => {
  const item = toTraceItems(refused({ because }))[0] as Extract<TraceItem, { kind: 'lifecycle' }>;
  expect(item.label).toBe('Stop refused');
  expect(item.detail).toBe(`Stop was refused. ${sentence}`);
  const row = refusedRow(refused({ because }));
  expect(previewOf(row)).toBe(sentence);
  expect(row.textContent).not.toContain(because);
});

// Describe unknown command/reason vocabulary generically. Quoting an unknown
// word could expose sender-controlled bytes, as with an unknown field name.
test('a command word this build does not know is described, never quoted', () => {
  const row = refusedRow(refused({ command: 'reboot' }));
  expect(row.textContent).not.toContain('reboot');
  expect(titleOf(row)).toContain('Refused');
  expect(previewOf(row)).toBe('A command was refused. It was not understood.');
});

test('a reason this build does not know is described, never quoted', () => {
  const row = refusedRow(refused({ because: 'cosmic_ray' }));
  expect(row.textContent).not.toContain('cosmic_ray');
  expect(previewOf(row)).toBe('It was not understood.');
});

// Treat `Object.prototype` names as unknown words, never lookup results
// inherited from the prototype chain.
test('a word that names something on the prototype chain is still just an unknown word', () => {
  const row = refusedRow(refused({ command: 'constructor', because: 'toString' }));
  expect(previewOf(row)).toBe('A command was refused. It was not understood.');
});

// Lifecycle meaning comes from subtype, so a bad time can be omitted.
// Refusal meaning requires command and reason: without valid strings, keep
// the whole record raw instead of rendering an empty typed refusal.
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

// A refusal is something the computer says, distinct from a participant's
// message bubble.
test('a refusal is drawn as a record bubble, not as a message', () => {
  const row = refusedRow(refused());
  expect(row.classList.contains('record-bubble')).toBe(true);
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.getAttribute('data-role')).toBeNull();
});

test('the refusal row names its subtype, and the rule says which command was refused', () => {
  const row = refusedRow(refused());
  expect(row.getAttribute('data-lifecycle')).toBe('refused');
  expect(titleOf(row)).toBe('Stop refused');
});

// Refusal establishes neither liveness nor lost contact. Its classes must
// not claim either lifecycle outcome.
test('a refusal claims nothing about whether the session is still up', () => {
  const row = refusedRow(refused());
  // Even if ended and unchanged look alike, keep their distinct tones so a
  // future stylesheet cannot imply termination.
  expect(row.getAttribute('data-tone')).toBe('unchanged');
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

// During terminal use, the harness writes its own transcript outside the
// tunnel. Pick-up imports it via `daemon/transcript.rs`. Keep those records
// distinct on screen from records received live so imported history cannot
// be mistaken for contemporaneous observation.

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
  // Identical content received live must have a different item kind, not
  // just a metadata flag that rendering could overlook.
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

// Only operator-marked imported input may be attributed to the operator.
// Harness-injected context must remain distinct even inside imported history.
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

// If stopping interrupted the turn before a reply was persisted, mark its
// last input unanswered so the operator does not infer the model ignored it.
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
  expect(row.querySelector('.tbubble')?.textContent).toBe('said at a keyboard');
});

test('an imported row says where the words came from, where a person reads it', () => {
  const row = importedRow(importedSaid());
  expect(row.querySelector('.tlabel')?.textContent).toMatch(/ · terminal$/);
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
  // A record of the conversation: grey, with no icon and no dismissal.
  const mark = row.querySelector('[data-unanswered]') as HTMLElement;
  expect(mark.classList.contains('chat-record')).toBe(true);
  expect(mark.classList.contains('chat-fail')).toBe(false);
  expect(mark.querySelector('svg, [data-dismiss]')).toBeNull();
});

test('an ordinary imported message carries no unanswered mark', () => {
  expect(importedRow(importedSaid()).querySelector('[data-unanswered]')).toBeNull();
});

// Codex history imports app-server `ThreadItem` records as `item`. Claude
// imports `role` and `message` (`daemon/transcript.rs`). Use the live Codex
// mapper, then wrap its result as imported so tool and message presentation
// stays consistent while source provenance remains visible.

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

// In measured stopped turns, import contained only the operator's input.
// Codex thread input is what the shim sent, so imported `userMessage` uses
// the same operator attribution as a live one.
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
  // Use the same mapping as live commands to prevent imported and live
  // representations of the same operation from diverging.
  expect(wrapper.item).toEqual(toTraceItems({ item: ran }, 'codex')[0]);
});

// Codex record shapes can change. An unknown imported item must remain
// visible as raw data instead of disappearing from the conversation.
test('an imported Codex item this build has never seen stays visible', () => {
  const wrapper = wrapperOf(importedItem({ type: 'somethingNewEntirely', id: 'item-3' }));
  expect(wrapper.item.kind).toBe('raw');
  expect((wrapper.item as Extract<TraceItem, { kind: 'raw' }>).text).toContain(
    'somethingNewEntirely',
  );
});

// Codex items have no individual timestamps, only turn time. The imported
// envelope's `at` supplies it. Frame time can date the import hours later.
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

// Adding the Codex import form must preserve the Claude form. A shared
// branch that conflates their structures must fail these expectations.
test('an imported Claude record is read exactly as it was', () => {
  expect(toTraceItems(importedSaid())).toEqual([
    {
      kind: 'imported',
      item: { kind: 'text', role: 'assistant', text: 'said at a keyboard' },
      at: 0,
    },
  ]);
  // Invalid Claude roles remain raw, rather than being inferred as Codex.
  expect(toTraceItems(importedSaid({ role: 'narrator' }))[0]!.kind).toBe('raw');
});

// Transcript timestamps reconstruct this boundary. It must not be classified
// as a lifecycle transition observed by the control plane.
test('the reconstructed boundary is a record bubble but is not a lifecycle mark', () => {
  const row = importedRow({ type: 'imported', subtype: 'keyboard_resume', at: 0 });
  expect(row.classList.contains('record-bubble')).toBe(true);
  expect(row.getAttribute('data-imported-boundary')).toBe('keyboard_resume');
  expect(row.getAttribute('data-lifecycle')).toBeNull();
});

// The server's closed `cause` word chooses the line. Its prose `reason` stays
// on the record and in the log, and is never drawn: it names paths and sizes
// the operator cannot act on.
const unreadableBoundary = (over: Record<string, unknown> = {}): Record<string, unknown> => ({
  type: 'imported', source: 'terminal', subtype: 'unreadable', at: 0,
  reason: 'the transcript at /nowhere.jsonl could not be read (No such file or directory)',
  ...over,
});

test('an unreadable imported boundary says the terminal part was too long, or could not be shown, and never draws its reason', () => {
  const cases: [Record<string, unknown>, string][] = [
    [{ cause: 'too_large' }, 'The terminal part is too long to show.'],
    [{ cause: 'unreadable' }, 'The terminal part could not be shown.'],
    // A record from an older control plane carries no cause.
    [{}, 'The terminal part could not be shown.'],
    // A word from a later server, an empty word, or a value that is not a
    // word at all reads as the generic line.
    [{ cause: 'a_later_word' }, 'The terminal part could not be shown.'],
    [{ cause: '' }, 'The terminal part could not be shown.'],
    [{ cause: 7 }, 'The terminal part could not be shown.'],
    [{ cause: 'toString' }, 'The terminal part could not be shown.'],
  ];
  for (const [over, line] of cases) {
    const items = toTraceItems(unreadableBoundary(over));
    expect(items, JSON.stringify(over)).toEqual([{
      kind: 'importedBoundary', boundary: 'unreadable', label: 'Picked up', detail: line, at: 0,
    }]);
    const row = importedRow(unreadableBoundary(over));
    expect(row.getAttribute('data-imported-boundary')).toBe('unreadable');
    expect(row.textContent).toContain(line);
    expect(row.textContent).not.toContain('/nowhere.jsonl');
    expect(row.querySelector('[data-imported-reason]')).toBeNull();
  }
});

test('a resume from the terminal reads Continued in the terminal, with a count only when lines were lost', () => {
  expect(toTraceItems({ type: 'imported', source: 'terminal', subtype: 'keyboard_resume', at: 0 }))
    .toEqual([{ kind: 'importedBoundary', boundary: 'keyboard_resume', label: 'Continued in the terminal', at: 0 }]);
  expect(toTraceItems({ type: 'imported', subtype: 'keyboard_resume', at: 0, unreadable_lines: 1 })[0])
    .toEqual({
      kind: 'importedBoundary', boundary: 'keyboard_resume', label: 'Continued in the terminal',
      reason: '1 line could not be shown.', at: 0,
    });
  expect(toTraceItems({ type: 'imported', subtype: 'keyboard_resume', at: 0, unreadable_lines: 3 })[0])
    .toMatchObject({ reason: '3 lines could not be shown.' });
  // A stray prose reason on a resume boundary is not drawn either.
  expect(toTraceItems({ type: 'imported', subtype: 'keyboard_resume', at: 0, reason: 'whatever' })[0])
    .not.toHaveProperty('reason');
});

// These independent lists check dispatch against vocabulary transcribed
// from the named Rust producers. They detect words added to or removed from
// app dispatch, but cannot detect additions omitted from both lists.
// Conformance vectors provide that Rust-to-TypeScript coverage.

const RECORD_TYPES_MINTED = [
  // The shim forwards these harness record types (`bin/tunel-resident.rs`).
  'system',
  'assistant',
  'user',
  'result',
  'rate_limit_event',
  // Claude emits `tool_progress` heartbeats during Bash commands.
  'tool_progress',
  // Emitted as `TUNEL` by `daemon/approvals.rs` and `marker_body` by
  // `daemon/held_import.rs`.
  'tunel',
  // Emitted as `IMPORTED` by `daemon/transcript.rs`.
  'imported',
  // Emitted by `daemon/shims.rs` when refusing a native adapter record.
  'native_adapter_refused',
];

test('every record type the wire carries has a reader here, and no reader has no type', () => {
  expect([...RECORD_TYPES].sort()).toEqual([...RECORD_TYPES_MINTED].sort());
});

test('an oversized native record is Too large to show.', () => {
  const note = [{ kind: 'note', text: 'Too large to show.' }];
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

// Operator, on what the owner's conversation shows for a Bash heartbeat: "Nothing"
test('a tool_progress heartbeat draws nothing', () => {
  expect(toTraceItems({ type: 'tool_progress', tool_name: 'Bash', heartbeat: true,
    elapsed_time_seconds: 30, parent_tool_use_id: 'toolu_x', tool_use_id: 'toolu_x-heartbeat-0' })).toEqual([]);
});

const TUNEL_SUBTYPES_MINTED = [
  'native_delegation',
  // Match flat `MarkDetail::SUBTYPES` in `crates/tunel-cp/src/lifecycle.rs`.
  // Registry `MarkKind` nests refusal fields and is not the wire shape.
  'picked_up',
  'resumed',
  'interrupted',
  'handed_off',
  'stopped',
  'exited',
  'unreachable',
  'refused',
  // Emitted by `request_record` and `resolved_record` in `daemon/approvals.rs`.
  'approval_request',
  'approval_resolved',
  'coordinator_message',
  // Emitted from the Codex shim's ordered `TurnCompleted` event. This
  // projection boundary draws no row.
  'codex_turn_completed',
  'write-grant-phase',
  'write-grant-outcome',
  // Emitted by the resident shim (`bin/tunel-resident.rs` and
  // `bin/harness/claude.rs`) to report harness and spool failures.
  'spool_overflow',
  'unknown_control_request',
  'harness_failed',
  'no_approval_channel',
  // Emitted by `bin/harness/codex/session.rs` when app-server communication
  // fails. Render these even while the resident process remains alive so an
  // apparently open session cannot conceal failed work.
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
  // Emitted by `bin/harness/codex/approvals.rs`. The not-delivered subtype
  // describes the same failure as `approval_answer_undeliverable` on another
  // path. Both spellings are stored in shipped traces, so the app must read
  // each or the operator loses messages already recorded.
  'approval_answer_not_addressable',
  'approval_answer_not_delivered',
  'steer_fell_back_to_turn_start',
  'unknown_server_request',
  'allowed_tools_not_applied',
  // Emitted by `bin/harness/codex/session.rs` for native-agent diagnostics.
  'harness_version_unmeasured',
  'harness_events_dropped',
  // Emitted by `bin/harness/codex/session.rs` (model list, resumed history,
  // coordinator messages), `bin/harness/codex/approvals.rs` (tool approval
  // answers), and `bin/harness/claude.rs` (the context poll).
  'harness_model_list_unreadable',
  'harness_history_items_unreadable',
  'coordinator_message_refused',
  'mcp_call_approval_not_delivered',
  'context_usage_unreadable',
  // Mapped by `bin/harness/child_group.rs` from every way a harness's output
  // can end the resident.
  'harness_invalid_text',
  'harness_input_unavailable',
  'harness_line_too_large',
  // Written by `bin/harness/codex/approvals.rs` on every expired Codex
  // approval. They are bookkeeping and draw no row.
  'expiry_decline_delivered_to_codex',
  'expiry_correction_sent',
  // Emitted by `resident_ops.rs` and rendered in the parent conversation
  // as a compact link to the child.
  'spawn_outcome',
];

test('every subtype the tunel namespace holds is declared here, and no more', () => {
  expect([...TUNEL_SUBTYPES].sort()).toEqual([...TUNEL_SUBTYPES_MINTED].sort());
});

// Spool loss, harness start failure, unknown control requests and absence
// of an approval channel require readable explanations, not only raw JSON.
// Match the fields and detail strings constructed in `bin/tunel-resident.rs`
// so these tests cannot pass against invented record shapes.
const SHIM_RECORDS: Record<string, unknown>[] = [
  // Emitted by `report_drops`.
  {
    type: 'tunel',
    subtype: 'spool_overflow',
    dropped_records: 12,
    dropped_bytes: 4096,
    spool_max_bytes: 1024,
  },
  // Emitted by `classify_line`.
  {
    type: 'tunel',
    subtype: 'unknown_control_request',
    request_id: 'req-1',
    request_subtype: 'request_user_dialog',
    detail:
      "the harness asked something this resident's adapter does not understand; it was " +
      'refused so the harness is not left waiting, and nothing was put to the operator',
  },
  // Emitted on spawn failure in `main`.
  {
    type: 'tunel',
    subtype: 'harness_failed',
    harness_bin: '/usr/local/bin/claude',
    error: 'No such file or directory (os error 2)',
  },
  // Emitted when the harness probe rejects the permission-prompt flag.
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

/** The expected wording is independent of the implementation table so
 *  changing or removing its wording fails these tests. */
const SHIM_WORDS: Record<string, { label: string; detail: string }> = {
  spool_overflow: {
    label: 'Records lost',
    detail: 'Some messages were lost.',
  },
  unknown_control_request: {
    label: 'Not understood',
    detail: 'Request not understood.',
  },
  harness_failed: {
    label: 'Did not start',
    detail: 'Couldn’t start. Try again.',
  },
  no_approval_channel: {
    label: 'Cannot ask you',
    detail: 'Questions are off. Tools that need approval are refused.',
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

// Draw failures across the conversation, separate from participant bubbles.
// Do not classify shim failures as lifecycle transitions: a spool report
// does not establish any change in resident state.
test.each(SHIM_RECORDS.map((r) => [r.subtype, r] as const))(
  'a %s record is a record bubble, and does not claim to be a lifecycle mark',
  (subtype, record) => {
    const row = failureRow(record);
    expect(row.classList.contains('record-bubble')).toBe(true);
    expect(row.querySelector('.tbubble')).toBeNull();
    expect(row.getAttribute('data-failure')).toBe(subtype);
    expect(row.getAttribute('data-lifecycle')).toBeNull();
    expect(row.getAttribute('data-line')).toBe('');
    const words = SHIM_WORDS[subtype as string]!;
    expect(titleOf(row)).toBe(words.label);
    expect(previewOf(row)).toBe(recordPreview(words.label, words.detail));
  },
);

// Without an approval channel, every gated call is refused for the
// resident's lifetime. Explain that condition explicitly or repeated
// refusals would provide no reason the operator can act on.
test('a resident that can never ask says exactly that', () => {
  const row = failureRow(shimRecord('no_approval_channel'));
  expect(row.textContent).toContain('Cannot ask you');
  expect(row.textContent).toContain(
    'Questions are off. Tools that need approval are refused.',
  );
});

/** The record's own detail behind a failure's disclosure, after its lead and
 *  the blank line. */
function failureReasonOf(row: Element): string | undefined {
  const text = row.querySelector('[data-unfold-text]')?.textContent;
  return text?.slice(text.indexOf('\n\n') + 2);
}

test('a start that never finished and an unreadable line read in the approved words', () => {
  const hello = failureRow({ type: 'tunel', subtype: 'harness_handshake_timeout', detail: 'no initialize answer' });
  expect(titleOf(hello)).toBe('Did not start');
  // "Didn’t start." restates the title, so only what to do remains.
  expect(previewOf(hello)).toBe('Try again.');
  const line = failureRow({ type: 'tunel', subtype: 'harness_line_unreadable', raw: '{not json' });
  expect(previewOf(line)).toBe('A message could not be read.');
  expect(failureReasonOf(line)).toBe('{not json');
});

// Keep per-occurrence diagnostic detail beneath the fixed explanation:
// binary errors and request subtypes explain failures that the general
// sentence alone cannot distinguish.
test('the reason the record carries reaches the screen with it', () => {
  const failed = failureRow(shimRecord('harness_failed'));
  expect(failureReasonOf(failed)).toBe(
    'No such file or directory (os error 2)',
  );

  const unknown = failureRow(shimRecord('unknown_control_request'));
  expect(failureReasonOf(unknown)).toContain(
    'does not understand',
  );

  const noChannel = failureRow(shimRecord('no_approval_channel'));
  expect(failureReasonOf(noChannel)).toContain(
    '--permission-prompt-tool',
  );
});

// If a question lacks a protocol id, the shim cannot address its answer.
// Render `approval_answer_not_addressable` so a dropped operator choice
// cannot remain invisible despite being stored in the trace.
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
  expect(row.textContent).toContain('Part not delivered');
  expect(row.textContent).toContain(
    'One of your answers had nowhere to go.',
  );
  expect(failureReasonOf(row))
    .toContain('keys answers by question id');
});

// Match the wording for `approval_answer_undeliverable`: both subtypes
// mean the reply could not be written to the harness, not separate failures.
test('an answer the Codex shim could not write back is drawn as one that did not arrive', () => {
  const row = failureRow({
    type: 'tunel',
    subtype: 'approval_answer_not_delivered',
    request_id: 'r1',
    method: 'item/tool/requestUserInput',
    error: 'broken pipe',
  });
  expect(row.getAttribute('data-failure')).toBe('approval_answer_not_delivered');
  expect(row.textContent).toContain('Answer not delivered');
  expect(row.textContent).toContain('Your choice didn’t reach the question.');
  expect(failureReasonOf(row)).toBe('broken pipe');
});

// Preserve `dropped_records`, `dropped_bytes` and `spool_max_bytes` beneath
// the fixed loss sentence. They quantify the loss. Replacing raw JSON with
// prose must not remove those counts.
test('the spool says how much was lost, in the numbers only it carries', () => {
  const row = failureRow(shimRecord('spool_overflow'));
  expect(row.textContent).toContain('Records lost');
  expect(row.textContent).toContain('Some messages were lost.');
  expect(failureReasonOf(row)).toBe(
    '12 records and 4096 bytes lost. At most 1024 bytes can wait.',
  );
});

// The spool can report its first dropped record or byte.
test('the spool counts one record and one byte in the singular', () => {
  const row = failureRow({
    type: 'tunel',
    subtype: 'spool_overflow',
    dropped_records: 1,
    dropped_bytes: 1,
    spool_max_bytes: 1024,
  });
  expect(failureReasonOf(row)).toBe(
    '1 record and 1 byte lost. At most 1024 bytes can wait.',
  );
});

// Mutation: print `bytes` unconditionally for the capacity; one byte of
// capacity reads in the plural.
test('the spool capacity of one byte is singular', () => {
  const row = failureRow({
    type: 'tunel', subtype: 'spool_overflow', dropped_records: 2, dropped_bytes: 2, spool_max_bytes: 1,
  });
  const one = failureReasonOf(row);
  const many = failureReasonOf(failureRow({
    type: 'tunel', subtype: 'spool_overflow', dropped_records: 2, dropped_bytes: 2, spool_max_bytes: 9,
  }));
  expect(one).toBe(many!.replace('At most 9 bytes', 'At most 1 byte'));
});

// Missing or nonnumeric spool counts cannot quantify the loss. Preserve
// the failure explanation without inventing figures.
test('a spool record without its counts says what happened and claims no figures', () => {
  for (const over of [
    {},
    { dropped_records: 12 },
    { dropped_records: 12, dropped_bytes: 4096 },
    { dropped_records: 'lots', dropped_bytes: 4096, spool_max_bytes: 1024 },
    { dropped_records: 12, dropped_bytes: 4096, spool_max_bytes: null },
  ]) {
    const row = failureRow({ type: 'tunel', subtype: 'spool_overflow', ...over });
    expect(row.textContent).toContain('Records lost');
    expect(row.querySelector('[data-unfold]'), JSON.stringify(over)).toBeNull();
  }
});

// The subtype establishes the failure even without optional detail. Missing
// diagnostics must not prevent the operator receiving the failure notice.
test('a shim record stripped of everything but its subtype still says what happened', () => {
  const row = failureRow({ type: 'tunel', subtype: 'harness_failed' });
  expect(row.textContent).toContain('Did not start');
  expect(row.textContent).toContain('Couldn’t start. Try again.');
  expect(row.querySelector('[data-unfold]')).toBeNull();
});

// Ignore a malformed optional reason without discarding the failure notice.
test('a shim record whose reason is not a string still says what happened', () => {
  const row = failureRow({ type: 'tunel', subtype: 'harness_failed', error: { code: 2 } });
  expect(row.textContent).toContain('Did not start');
  expect(row.querySelector('[data-unfold]')).toBeNull();
});

// Shim records have no timestamp of their own. Use the frame timestamp.
test('a shim record is stamped with the frame that carried it', () => {
  const written = new Date(2026, 7, 15, 21, 12).getTime();
  expect(failureRow(shimRecord('spool_overflow'), written).textContent).toContain('21:12');
});

// Dispatch must use own properties for type/subtype vocabulary. Prototype
// names must remain unknown rather than invoke inherited functions or
// select another record reader.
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

// Tool names also require own-property lookup. A prototype name is an
// unlisted tool and must use ordinary fallback summarisation.
test('a tool whose name is on the prototype chain summarises like any unlisted tool', () => {
  for (const name of ['constructor', 'toString', 'valueOf']) {
    const items = toTraceItems({
      type: 'assistant',
      message: { content: [{ type: 'tool_use', name, input: { why: 'because' } }] },
    });
    expect(items[0]).toMatchObject({ kind: 'tool', name, summary: `${name}: because` });
  }
});

// Assert ignored fields explicitly so starting to display them requires
// changing an expectation, rather than silently invalidating a prose claim.

test('where an imported record came from is carried and not read', () => {
  // The server writes `source: terminal` in `record_body` and `boundary_body`
  // (`daemon/transcript.rs`). This renderer ignores the field and labels
  // imports as terminal history regardless of its value.
  const elsewhere = toTraceItems(importedSaid({ source: 'somewhere-nobody-has-built-yet' }));
  expect(elsewhere).toEqual(toTraceItems(importedSaid()));
});

// Import boundaries must report partially unreadable transcripts. Preserve
// `boundary_body`'s unreadable-line count beneath the boundary explanation
// so incomplete imports cannot appear complete.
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
  expect(row.hasAttribute('data-imported-reason')).toBe(true);
  expect(previewOf(row)).toBe('7 lines could not be shown.');
});

// A single truncated transcript write can leave one unreadable line. Test
// the singular form as well as multiple lines.
test('a transcript missing a single line counts it in the singular', () => {
  const row = importedRow(keyboardResume({ unreadable_lines: 1 }));
  expect(previewOf(row)).toBe('1 line could not be shown.');
});

// The server omits zero unreadable lines. Do not invent a count for absent,
// zero or malformed values, which would make an unsupported completeness claim.
test('a transcript read whole claims nothing about lines it could not read', () => {
  const whole = importedRow(keyboardResume());
  expect(whole.querySelector('[data-imported-reason]')).toBeNull();
  const zero = importedRow(keyboardResume({ unreadable_lines: 0 }));
  expect(zero.querySelector('[data-imported-reason]')).toBeNull();
  const nonsense = importedRow(keyboardResume({ unreadable_lines: 'lots' }));
  expect(nonsense.querySelector('[data-imported-reason]')).toBeNull();
  expect(whole.textContent).toContain('Continued in the terminal');
  expect(nonsense.textContent).toContain('Continued in the terminal');
});

// Preserve `resolved_record`'s `suggestion_applied` so the phone can explain
// when an offered rule was not saved (`daemon/approvals.rs`). Rendering is
// tested in `views/approval.test.ts`.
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

// Outcomes other than allow omit `suggestion_applied`. Defaulting absence
// to false would incorrectly report a failed rule save on decline or expiry.
test('an outcome that offers no rule says nothing about one', () => {
  const declined = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'declined',
  });
  expect(declined).toEqual([{ kind: 'approvalResolved', requestId: 'r1', outcome: 'declined' }]);
  // A malformed optional flag provides no rule result. Keep the approval
  // outcome without interpreting it as false.
  const nonsense = toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'allowed',
    suggestion_applied: 'no',
  });
  expect(nonsense).toEqual([{ kind: 'approvalResolved', requestId: 'r1', outcome: 'allowed' }]);
});

// Codex item notifications use an `{item: {type, …}}` envelope. Select the
// parser from the session's harness, not its bytes: Claude's record types and
// Codex's item types overlap and cannot reliably identify the harness.

test('draws a Codex message as a message', () => {
  expect(toTraceItems({ item: { type: 'agentMessage', id: 'i1', text: 'done' } }, 'codex'))
    .toEqual([{ kind: 'text', role: 'assistant', text: 'done' }]);
});

// Codex 0.172 marks an answer moderation withheld with
// `moderation.display.mode`. Only `hide` and `block` withhold it; the words
// in `text` must not reach the phone at all.
const DISPLAY = {
  hide: { version: 1, mode: 'hide', replacement: { kind: 'wellbeingPromptHelpline' } },
  block: { version: 1, mode: 'block', reason: { kind: 'protection', protectionType: 'p' } },
} as const;
const moderatedMessage = (moderation: unknown) =>
  ({ type: 'agentMessage', id: 'i1', text: 'SECRET', moderation });

for (const mode of ['hide', 'block'] as const) {
  test(`a Codex answer moderation marked ${mode} is withheld, live, from history and imported`, () => {
    const item = moderatedMessage({ moderated: true, display: DISPLAY[mode] });
    const live = toTraceItems({ item }, 'codex');
    expect(live).toEqual([{ kind: 'moderatedAnswer', mode }]);
    expect(JSON.stringify(live)).not.toContain('SECRET');

    const history = toTraceItems({ event_id: 'receipt-1', raw: { method: 'native/history', params: {
      threadId: 'child', turnId: 'turn', item,
    } } }, 'codex');
    expect(history).toEqual([{ kind: 'moderatedAnswer', mode }]);

    const imported = wrapperOf(importedItem(item));
    expect(imported.item).toEqual({ kind: 'moderatedAnswer', mode });
    expect(JSON.stringify(imported)).not.toContain('SECRET');
  });
}

test('a Codex answer moderation did not withhold stays a message', () => {
  for (const moderation of [
    null,
    { moderated: true, display: { version: 1, mode: 'show', trustedContacts: {} } },
    { moderated: true, display: null },
  ]) {
    expect(toTraceItems({ item: moderatedMessage(moderation) }, 'codex'), JSON.stringify(moderation))
      .toEqual([{ kind: 'text', role: 'assistant', text: 'SECRET' }]);
  }
});

test('draws a Codex command as a tool call naming what it ran', () => {
  const [item] = toTraceItems({ item: { type: 'commandExecution', id: 'i2',
    command: 'cargo test', cwd: '/srv/p', status: 'completed', exitCode: 0 } }, 'codex');
  expect(item!.kind).toBe('tool');
  expect((item as Extract<TraceItem, { kind: 'tool' }>).summary).toContain('cargo test');
});

// Command start and completion produce separate rows, as Claude tool calls
// do. Include status in the summary so the two records do not appear to be
// duplicate commands.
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
  // Preserve new Codex shapes as raw records so schema changes cannot hide
  // conversation content.
  const [item] = toTraceItems({ item: { type: 'somethingNewEntirely', id: 'i3' } }, 'codex');
  expect(item!.kind).toBe('raw');
  expect((item as Extract<TraceItem, { kind: 'raw' }>).text).toContain('somethingNewEntirely');
});

test('a Codex reasoning summary reads as a note and not as something said', () => {
  expect(toTraceItems({ item: { type: 'reasoning', id: 'i4',
    summary: ['weighing two options'], content: [] } }, 'codex'))
    .toEqual([{ kind: 'note', text: 'weighing two options', title: 'thinking', quoted: true }]);
});

test("leaves a Claude record read exactly as it did before", () => {
  const record = { type: 'assistant', message: { role: 'assistant',
    content: [{ type: 'text', text: 'hi' }] } };
  expect(toTraceItems(record, 'claude-code'))
    .toEqual([{ kind: 'text', role: 'assistant', text: 'hi' }]);
});

// The registry determines a session's harness. Reading a Codex-shaped
// record as Codex on a Claude session would infer identity from record bytes.
test('a Codex-shaped record on a Claude session is drawn raw rather than guessed at', () => {
  const body = { item: { type: 'agentMessage', id: 'i1', text: 'done' } };
  expect(toTraceItems(body, 'claude-code')).toEqual([{ kind: 'raw', text: JSON.stringify(body) }]);
});

test('a resolved approval is drawn the same way for either harness', () => {
  // Approval resolutions are control-plane records independent of harness.
  const record = { type: 'tunel', subtype: 'approval_resolved',
    request_id: 'r1', outcome: 'allowed' };
  expect(toTraceItems(record, 'codex')).toEqual(toTraceItems(record, 'claude-code'));
});

test('a withdrawn approval is understood rather than refused', () => {
  // If withdrawal parses as raw data, the interactive card keeps its
  // buttons even though the harness no longer accepts an answer.
  const [item] = toTraceItems({ type: 'tunel', subtype: 'approval_resolved',
    request_id: 'r1', outcome: 'withdrawn' }, 'codex');
  expect(item!.kind).toBe('approvalResolved');
  expect((item as Extract<TraceItem, { kind: 'approvalResolved' }>).outcome).toBe('withdrawn');
});

// Withdrawal means the harness cancelled the question. Calling it expired
// would incorrectly blame an unanswered question on the operator.
test('a withdrawal reads as the harness taking the question back', () => {
  const row = traceRow(
    toTraceItems({ type: 'tunel', subtype: 'approval_resolved',
      request_id: 'r1', outcome: 'withdrawn' }, 'codex')[0]!,
    0, CTX,
  );
  expect(row.getAttribute('data-approval-outcome')).toBe('withdrawn');
  expect(row.textContent).toContain('Withdrawn.');
  expect(row.textContent).not.toContain('expired');
});

test('the session-scope offer says what it actually does', () => {
  expect(suggestionLabel('acceptForSession')).toContain('until it restarts');
});

// Type coverage cannot prevent empty display strings. Render every parsed
// outcome and assert words so an empty outcome row cannot pass.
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

// Exercise the real session view: a correct mapper can remain unused while
// its unit tests pass and Codex records render as unrecognised. Both full
// rebuild and incremental tail insertion must pass the harness to the mapper.
const noop = {
  onOpenModel: vi.fn(), onBack: vi.fn(), onSend: vi.fn(), onStop: vi.fn(),
  onSetNotify: vi.fn(),
  onOpenBrowser: vi.fn(), onBrowse: vi.fn(), onLaunch: vi.fn(), onCloseBrowser: vi.fn(),
  onResume: vi.fn(), onToggleEdit: vi.fn(), onConfirmForget: vi.fn(), onForget: vi.fn(),
  onApproval: vi.fn(), onDraftChanged: vi.fn(),
};

const codexFrame = (seq: number, body: unknown): Frame => ({
  v: 1, channel: 'trace/m1', seq, ts: seq, type: 'trace',
  content_type: 'application/json', body,
});

const sessionOf = (over: Partial<SessionState> = {}): SessionState => ({
  mode: 'running', stateWord: 'running', frames: [], stop: null,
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

// Use identical frames through the view with another harness to verify
// harness selection reaches the mapper.
test('the session tail reads a Claude resident with the Claude mapper', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames = [codexFrame(1, { item: { type: 'agentMessage', id: 'i1', text: 'done' } })];

  renderSession(root, 'm1', sessionOf({ frames, harness: 'claude-code' }), noop);
  expect(root.querySelector('.trace-tail [data-role="assistant"]')).toBeNull();
  expect(root.querySelector('.trace-tail [data-raw]')).not.toBeNull();
});

// Incremental insertion is a separate mapper call from full rebuild. If it
// omits the harness, Codex renders correctly on open but fails on new records.
test('a record arriving on a Codex session is spliced in as Codex', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const first = codexFrame(1, { item: { type: 'agentMessage', id: 'i1', text: 'first' } });
  renderSession(root, 'm1', sessionOf({ frames: [first], harness: 'codex' }), noop);
  const tail = root.querySelector('.trace-tail') as HTMLElement;
  const before = Array.from(tail.children);

  const second = codexFrame(2, { item: { type: 'agentMessage', id: 'i2', text: 'second' } });
  renderSession(root, 'm1', sessionOf({ frames: [first, second], harness: 'codex' }), noop);

  // Check node identity to prove insertion, since content assertions alone
  // would also pass after a full rebuild and miss the insertion call site.
  expect(Array.from(tail.children)[0]).toBe(before[0]);
  const rows = Array.from(tail.querySelectorAll('[data-role="assistant"]'));
  expect(rows).toHaveLength(2);
  expect(rows[1]!.textContent).toContain('second');
});

// Trace frames can precede their activity-map row. Including harness in
// redraw comparisons ensures those same frames are re-parsed once the map
// identifies the harness, rather than remaining raw until the session closes.
test('records drawn before the map arrived are redrawn once the harness is known', () => {
  const root = document.createElement('div');
  document.body.appendChild(root);
  const frames = [codexFrame(1, { item: { type: 'agentMessage', id: 'i1', text: 'done' } })];

  renderSession(root, 'm1', sessionOf({ frames }), noop);
  expect(root.querySelector('.trace-tail [data-raw]')).not.toBeNull();

  // Change only harness information, preserving the same frame objects.
  renderSession(root, 'm1', sessionOf({ frames, harness: 'codex' }), noop);
  expect(root.querySelector('.trace-tail [data-raw]')).toBeNull();
  expect(root.querySelector('.trace-tail [data-role="assistant"]')!.textContent).toContain('done');
});

// Native-child channel receipts use `event_id` and `raw: { method, params }`.
// Match the envelopes written by `daemon/native_events.rs`.

const receipt = (method: string, params: Record<string, unknown>, eventId = 'receipt-1') => ({
  event_id: eventId, raw: { method, params }, folds_fallback: false, diagnostic: null,
});

// Match the installed app-server v2 Turn shape, including explicit success.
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
  // Disable formatting to compare received text exactly. Separate tests
  // check formatting model-authored messages.
  const row = traceRow(toTraceItems(fromChild, 'codex')[0]!, 1,
    { ...CTX, display: { formatMessages: false, thinkingAnimation: true } });
  expect(row.querySelector('.tlabel')?.textContent).toContain('/root/count_to_ten');
  expect(row.querySelector('.tbubble')?.textContent).toBe('1 2 3\n4 5');
  expect(row.querySelector('[data-raw]')).toBeNull();
  // Without author evidence, retain raw data rather than attribute a message.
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
  expect(row.querySelector('[data-unfold-text]')?.textContent).toContain('state answer');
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


// A sub-agent's notice the app does not show: its method and the record go
// behind the disclosure, under a label that names no method.
const notice = (method: string, body: unknown) => ({
  kind: 'raw', label: 'Sub-agent notice', lead: 'A sub-agent sent a notice this app does not show.',
  detail: `method: ${method}\n${JSON.stringify(body, null, 2)}`, text: JSON.stringify(body),
});

test('only recognised bookkeeping notifications fold away; evidence keeps a compact labelled disclosure', () => {
  // Match installed app-server v2 notification schemas.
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
  expect(toTraceItems(delta, 'codex')).toEqual([notice('item/agentMessage/delta', delta)]);
  const output = receipt('item/commandExecution/outputDelta', { threadId: 'child', turnId: 't', itemId: 'c', delta: 'ls output' });
  expect(toTraceItems(output, 'codex')[0]).toEqual(notice('item/commandExecution/outputDelta', output));
  const error = receipt('error', {
    error: { message: 'rate limited', codexErrorInfo: null, additionalDetails: null }, willRetry: true, threadId: 'child', turnId: 't',
  });
  expect(toTraceItems(error, 'codex')).toEqual([{
    kind: 'raw', label: 'Sub-agent error', lead: 'A sub-agent reported an error.',
    detail: JSON.stringify(error, null, 2), text: JSON.stringify(error),
  }]);
  const future = receipt('thread/realtime/started', { threadId: 'child' });
  expect(toTraceItems(future, 'codex')[0]).toEqual(notice('thread/realtime/started', future));
  const row = traceRow(toTraceItems(delta, 'codex')[0]!, 1, CTX);
  expect(row.getAttribute('data-raw')).toBe('');
  expect((row as HTMLDetailsElement).open).toBe(false);
  expect(row.querySelector('summary')?.textContent).toBe('Sub-agent notice');
  expect(row.querySelector('.unfold-text')?.textContent).toContain('method: item/agentMessage/delta');
  expect(row.querySelector('.unfold-text')?.textContent).toContain('partial words');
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
  expect(items).toEqual([notice(method, body)]);
  const row = traceRow(items[0]!, 1, CTX);
  expect(row.tagName).toBe('DETAILS');
  expect((row as HTMLDetailsElement).open).toBe(false);
  expect(row.querySelector('summary')?.textContent).toBe('Sub-agent notice');
  expect(row.querySelector('.unfold-text')?.textContent).toContain(`method: ${method}`);
  expect(row.querySelector('.unfold-text')?.textContent).toContain(JSON.stringify(body, null, 2));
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
  expect(toTraceItems(body, 'codex')).toEqual([notice('turn/completed', body)]);
});

test.each([
  ['failed', 'child-only startup failure', 'reauthenticationRequired'],
  ['cancelled', null, null],
  ['future-status', null, null],
  ['ready', 'contradictory error', null],
  ['ready', null, 'reauthenticationRequired'],
] as const)('MCP startup %s with error %s and reason %s remains inspectable', (status, error, failureReason) => {
  const body = receipt('mcpServer/startupStatus/updated', { threadId: 'child', name: 'tunel', status, error, failureReason });
  expect(toTraceItems(body, 'codex')).toEqual([notice('mcpServer/startupStatus/updated', body)]);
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
  expect(items).toEqual([notice(method, body)]);
  const row = traceRow(items[0]!, 1, CTX) as HTMLDetailsElement;
  expect(row.tagName).toBe('DETAILS');
  expect(row.open).toBe(false);
  expect(row.querySelector('.unfold-text')?.textContent).toContain(JSON.stringify(body, null, 2));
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

// Route the parent's reply to a child-initiated message into that child's
// conversation via `native/claude-peer-turn`, rendered as the parent's answer.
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

// Shapes captured on 17 October 2026 with Claude Code 2.1.296 and
// Codex 0.162.1, reduced to fields the reader uses.

test('a Claude child\'s task is its first message, and its ending a note', () => {
  expect(toTraceItems({ type: 'system', subtype: 'task_started', task_id: 'a1', task_type: 'local_agent',
    description: 'seq-a', prompt: 'Reply with exactly: child seq-a done' }))
    .toEqual([{ kind: 'text', role: 'user', text: 'Reply with exactly: child seq-a done', author: 'Task from parent' }]);
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'a1', status: 'failed',
    summary: 'Agent terminated early' })).toEqual([{ kind: 'note', text: 'Sub-agent failed.' }]);
});

// Claude uses `task_notification` for shell tasks as well as sub-agents.
// On Claude Code 2.1.312, measured 1 November 2026, sub-agent task ids began
// with "a" and completed ones included `usage` (failed ones did not). Shell
// task ids began with "b" and never included `usage`. Distinguish them so a
// shell completion cannot falsely announce a completed sub-agent.
test('a shell task\'s ending is a background task, not a sub-agent', () => {
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'bnb1sg3cl',
    tool_use_id: 'toolu_01', status: 'completed', summary: 'Find recently active ledgers and directories' }))
    .toEqual([{ kind: 'note', text: 'Background task finished.' }]);
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'b1', status: 'stopped' }))
    .toEqual([{ kind: 'note', text: 'Background task stopped.' }]);
  // Recognise a sub-agent from either its task id or usage evidence.
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'adb68b1efb4cfacfb',
    status: 'completed', usage: { total_tokens: 1 } })).toEqual([{ kind: 'note', text: 'Sub-agent finished.' }]);
  expect(toTraceItems({ type: 'system', subtype: 'task_notification', task_id: 'zz', status: 'completed',
    usage: { total_tokens: 1 } })).toEqual([{ kind: 'note', text: 'Sub-agent finished.' }]);
});

test('sub-agent bookkeeping draws nothing rather than raw JSON', () => {
  for (const subtype of ['task_progress', 'task_updated', 'background_tasks_changed', 'hook_started', 'hook_response']) {
    expect(toTraceItems({ type: 'system', subtype, task_id: 'a1' })).toEqual([]);
  }
  expect(toTraceItems({ type: 'system', subtype: 'task_started', task_type: 'local_bash', prompt: 'sleep' })).toEqual([]);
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
  // Keep the signal beside text in parsed items. The `drawnItems` function
  // selects only text for the tail (`session-tail.test.ts`).
  expect(toTraceItems({ type: 'assistant', message: { role: 'assistant', content: [
    empty, { type: 'text', text: 'done' }] } }))
    .toEqual([{ kind: 'thinkingSignal', source: 'claude-block', raw: empty }, { kind: 'text', role: 'assistant', text: 'done' }]);
});

test('Codex start-up and moderation bookkeeping draws nothing, a warning a note, a failure stays visible', () => {
  expect(toTraceItems({ method: 'turn/moderationMetadata', params: { threadId: 't', metadata: {} } }, 'codex')).toEqual([]);
  expect(toTraceItems({ method: 'mcpServer/startupStatus/updated', params: { threadId: 't', name: 'x', status: 'ready', error: null } }, 'codex')).toEqual([]);
  expect(toTraceItems({ method: 'mcpServer/startupStatus/updated', params: { threadId: 't', name: 'x', status: 'failed', error: 'boom' } }, 'codex')[0]?.kind).toBe('raw');
  expect(toTraceItems({ method: 'warning', params: { threadId: 't', message: 'Your config file has an unknown key' } }, 'codex'))
    .toEqual([{ kind: 'note', text: 'Your config file has an unknown key', quoted: true }]);
});

// Display trust warnings and deprecations as a quiet grey line.
// Trust warnings and deprecations carry summary text. Render a quiet grey
// note rather than raw JSON, retaining raw data when no summary is usable.
test('a Codex configWarning or deprecationNotice is one grey note; one without a summary stays raw', () => {
  // Verbatim notification params captured on 27 August 2026 with codex-cli 0.149.1.
  const measured = {
    summary: 'Project-local config, hooks, and exec policies are disabled in the following folders until the project is trusted, but skills still load.\n    1. /home/op/Programs/my_projects/tunel/.codex\n       To load project-local config, hooks, and exec policies, add /home/op/Programs/my_projects/tunel as a trusted project in /home/op/Programs/my_projects/tunel/notes/tmp/codex-refusal-probe-home/config.toml.\n',
    details: null,
  };
  expect(toTraceItems({ method: 'configWarning', params: measured }, 'codex'))
    .toEqual([{ kind: 'note', text: measured.summary, quoted: true }]);
  // Match the fake Codex warning emitted on initialize in the walkthrough.
  const fake = { summary: 'Project-local config, hooks, and exec policies are disabled until the project is trusted.', details: null };
  expect(toTraceItems({ method: 'configWarning', params: fake }, 'codex'))
    .toEqual([{ kind: 'note', text: fake.summary, quoted: true }]);
  expect(toTraceItems({ method: 'deprecationNotice', params: { summary: 'Flag --x is deprecated', details: 'use --y' } }, 'codex'))
    .toEqual([{ kind: 'note', text: 'Flag --x is deprecated', quoted: true }]);
  for (const method of ['configWarning', 'deprecationNotice']) {
    expect(toTraceItems({ method, params: { details: null } }, 'codex')[0]?.kind).toBe('raw');
    expect(toTraceItems({ method, params: { summary: 7 } }, 'codex')[0]?.kind).toBe('raw');
    expect(toTraceItems({ method, params: 'nope' }, 'codex')[0]?.kind).toBe('raw');
  }
});

// This warning is verbatim from a capture. Stored warnings from older
// residents remain in traces even though the resident now suppresses this
// experimental-feature warning at startup.
const UNSTABLE_FEATURES =
  'Under-development features enabled: default_mode_request_user_input. Under-development features are ' +
  'incomplete and may behave unpredictably. To suppress this warning, set ' +
  '`suppress_unstable_features_warning = true` in /home/op/.codex/config.toml.';

// Suppress the same stored warning on owner traces and inside child receipts,
// without a note or placeholder.
test('the Codex unfinished-features warning draws nothing, on the owner or in a child pane', () => {
  expect(toTraceItems({ method: 'warning', params: { threadId: 't', message: UNSTABLE_FEATURES } }, 'codex'))
    .toEqual([]);
  expect(toTraceItems({
    event_id: 'e1', raw: { method: 'warning', params: { threadId: 'child', message: UNSTABLE_FEATURES } },
  }, 'codex')).toEqual([]);
  expect(toTraceItems({
    event_id: 'e2', raw: { method: 'warning', params: { threadId: 'child', message: 'something else' } },
  }, 'codex')).toHaveLength(1);
});

// Older traces retain `allowed_tools_not_applied`, so keep its vocabulary
// entry while suppressing its display for either harness.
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

// Records measured on 20 October 2026 with codex-cli 0.163.0.

/** Strip the fixture-only `_shape` label so the body matches the record
 *  stored by the shim in the 2026-10-20 capture. */
function measured(shape: string): Record<string, unknown> {
  const path = join(__dirname, 'fixtures/harness-2026-10-20/trace-records.jsonl');
  for (const line of readFileSync(path, 'utf8').split('\n')) {
    if (line.trim() === '') continue;
    const { _shape, ...body } = JSON.parse(line) as Record<string, unknown>;
    if (_shape === shape) return body;
  }
  throw new Error(`no fixture line for ${shape}`);
}

// Owner-thread startup uses the harness timestamp, not frame time, and
// renders as a boundary distinct from conversation messages.
test('an owner thread/started draws a "Started" bubble at its own time', () => {
  const body = measured('codex thread/started');
  const items = toTraceItems(body, 'codex');
  expect(items).toEqual([{ kind: 'sessionStarted', at: 1792512410 * 1000 }]);
  const row = traceRow(items[0]!, 5, CTX);
  expect(row.classList.contains('record-bubble')).toBe(true);
  expect(row.querySelector('.tbubble')).toBeNull();
  expect(row.querySelector('[data-raw]')).toBeNull();
  // This harness event is not a control-plane lifecycle transition.
  expect(row.getAttribute('data-lifecycle')).toBeNull();
  expect(titleOf(row)).toBe(STARTED_TITLE);
  expect(previewOf(row)).toBe(clockTime(1792512410 * 1000));
});

test('an owner thread/started without a usable createdAt falls back to the frame time', () => {
  const body = measured('codex thread/started');
  const thread = { ...(body.params as { thread: Record<string, unknown> }).thread };
  delete thread.createdAt;
  const items = toTraceItems({ ...body, params: { thread } }, 'codex');
  expect(items).toEqual([{ kind: 'sessionStarted' }]);
  const at = Date.UTC(2026, 9, 20, 7, 41);
  expect(previewOf(traceRow(items[0]!, at, CTX))).toBe(clockTime(at));
  expect(toTraceItems({ ...body, params: { thread: { ...thread, createdAt: 'soon' } } }, 'codex'))
    .toEqual([{ kind: 'sessionStarted' }]);
});

// A record naming a parent thread is not owner-session startup. Child
// receipts must be interpreted in their child pane without a false start mark.
test('a child thread/started is not drawn as the session starting', () => {
  const body = measured('codex thread/started');
  const thread = { ...(body.params as { thread: Record<string, unknown> }).thread, parentThreadId: 'owner-thread' };
  const plain = toTraceItems({ ...body, params: { thread } }, 'codex');
  expect(plain).toHaveLength(1);
  expect(plain[0]!.kind).toBe('raw');
  const receipt = toTraceItems({ event_id: 'e1', raw: { method: 'thread/started', params: { thread } } }, 'codex');
  expect(receipt).toHaveLength(1);
  expect(receipt[0]).toMatchObject({ kind: 'raw', label: 'Sub-agent notice' });
});

// Thread setting updates follow turns that change settings. Display only
// reported model/effort values, without inventing missing ones.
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
  expect(titleOf(row)).toBe(RECORD_TITLE);
  expect(previewOf(row)).toBe('Model: gpt-6-luna · effort low');
  expect(row.querySelector('[data-raw]')).toBeNull();
});

test('an owner thread/started with no thread id is not drawn as the session starting', () => {
  for (const thread of [{}, { id: '' }, { id: 7, createdAt: 1792512410 }]) {
    const items = toTraceItems({ method: 'thread/started', params: { thread } }, 'codex');
    expect(items, JSON.stringify(thread)).toHaveLength(1);
    expect(items[0]!.kind, JSON.stringify(thread)).toBe('raw');
  }
});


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

// Codex 0.172.0 adds a reason to account/updated.
test('an account/updated with a reason draws nothing, and with another unexpected key is drawn raw', () => {
  const params = { authMode: 'chatgpt', planType: 'prolite', reason: 'workspaceRoutingReady' };
  expect(toTraceItems({ method: 'account/updated', params }, 'codex')).toEqual([]);
  const items = toTraceItems({ method: 'account/updated', params: { ...params, surprise: 1 } }, 'codex');
  expect(items.length).toBe(1);
  expect(items[0]!.kind).toBe('raw');
});

// In the 20 October 2026 captures, no child emitted this notification.
// The fixture replaces an owner record's thread id with a child id. This
// checks parsing on the child path, not observed child emission.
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

// No rejected event was captured on 20 October 2026. Edit only the captured
// allowed event's status to test this branch. A rejection names its reset
// time and is the usage limit; one that does not stays raw.
// Mutation: drop the `resetsAt` check from the usage limit's reader. The
// second expectation becomes a usage limit with no time and fails.
test('a rejected rate_limit_event is the usage limit, and one with no reset time is drawn raw', () => {
  const body = measured('claude rate_limit_event allowed');
  const info = { ...(body.rate_limit_info as object), status: 'rejected' };
  const items = toTraceItems({ ...body, rate_limit_info: info });
  expect(items).toEqual([{ kind: 'usageLimit', resetsAt: 1792429200 * 1000, record: { ...body, rate_limit_info: info } }]);
  const { resetsAt: _gone, ...noReset } = info as Record<string, unknown>;
  const bare = toTraceItems({ ...body, rate_limit_info: noReset });
  expect(bare.length).toBe(1);
  expect(bare[0]!.kind).toBe('raw');
});

// Content-free thinking signals appeared as unrecognised messages. Replace them
// with two rotating gears just above the composer's right side, while keeping
// readable thinking content visible as text.
// Thinking fixtures were captured on 20 October 2026. Parse hidden thinking
// signals separately from readable reasoning. The tail's `drawnItems` decides
// whether a signal renders a row or drives the thinking animation.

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
    kind: 'note', text: '**Listing the files**\n\nI will run `ls -1` once and tabulate what it prints.', title: 'thinking', quoted: true,
  }]);
});

test('a thinking signal reaching traceRow directly draws the raw row it drew before', () => {
  const body = measured('codex reasoning item/completed');
  const row = traceRow(toTraceItems(body, 'codex')[0]!, 1, CTX);
  expect(row.hasAttribute('data-raw')).toBe(true);
  expect(row.querySelector('summary')?.textContent).toBe('Unknown record');
  expect(row.querySelector('[data-unfold-text]')?.textContent)
    .toBe(`This record has no wording in this app.\n\n${JSON.stringify(body, null, 2)}`);
});

// Replies commonly contain Markdown, but plain rendering made their tables difficult
// to read.
// Render Markdown in model replies so tables remain readable.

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

// Every failure subtype the shim writes and the app draws: its label, the line
// under it, the record field kept for the disclosure, and the lead sentence
// that opens that disclosure. The words are written out here, apart from the
// source table, so a rewording on either side fails.
const FAILURE_WORDS: [subtype: string, field: string | null, label: string, line: string, lead: string][] = [
  ['harness_handshake_timeout', 'detail', 'Did not start', 'Didn’t start. Try again.',
    'The harness did not answer its startup handshake.'],
  ['harness_thread_unusable', 'detail', 'No resident', 'No resident to work in. Restart the resident.',
    'The harness started without a usable thread.'],
  ['harness_request_timed_out', 'detail', 'No answer', 'No answer. Try again.',
    'The harness did not answer a request.'],
  ['harness_request_failed', 'error', 'Request refused', 'Request refused.',
    'The harness refused a request with this error.'],
  ['harness_request_not_sent', 'error', 'Not sent', 'Couldn’t reach the harness.',
    'A request could not be written to the harness.'],
  ['harness_reply_unmatched', 'id', 'Unexpected answer', 'Unexpected answer.',
    'The harness answered a request that was no longer waiting.'],
  ['harness_history_unreadable', null, 'Picked up', 'The terminal part could not be shown.', ''],
  ['harness_line_unreadable', 'raw', 'Unreadable', 'A message could not be read.',
    'The harness wrote a line that is not valid JSON.'],
  ['message_undeliverable', 'detail', 'Message not delivered', 'Send it again.',
    'A typed message could not be delivered to the harness.'],
  ['approval_answer_undeliverable', 'detail', 'Answer not delivered', 'Your choice didn’t reach the question.',
    'An answer to a card could not be delivered to the harness.'],
  ['approval_answer_not_delivered', 'error', 'Answer not delivered', 'Your choice didn’t reach the question.',
    'An answer to a card could not be delivered to the harness.'],
  ['approval_answer_not_addressable', 'detail', 'Part not delivered', 'One of your answers had nowhere to go.',
    'One answer named a question the harness had no id for.'],
  ['steer_fell_back_to_turn_start', 'error', 'After the turn', 'The turn had ended, so your message started a new one.',
    'Steering failed because the turn had ended. The message started a new turn.'],
  ['unknown_server_request', 'method', 'Question not shown', 'A question could not be shown.',
    'The harness sent a request this app cannot show. It was refused.'],
  ['harness_version_unmeasured', 'version', 'Untested version',
    'Untested harness version. Sub-agents may be shown wrongly.',
    'This harness version has not been measured against this app.'],
  ['harness_events_dropped', 'detail', 'Messages missing', 'Some early messages from the harness are missing.',
    'Events that arrived before the thread existed were dropped.'],
  ['no_approval_channel', 'detail', 'Cannot ask you', 'Questions are off. Tools that need approval are refused.',
    'The harness has no approval channel, so approval requests are refused.'],
  ['harness_failed', 'error', 'Did not start', 'Couldn’t start. Try again.',
    'The harness process could not be started.'],
  ['unknown_control_request', 'detail', 'Not understood', 'Request not understood.',
    'The harness asked for something the adapter does not understand. It was refused.'],
  ['harness_model_list_unreadable', 'detail', 'Models not listed', 'No model list.',
    'The harness answered the model list request without a list.'],
  ['harness_history_items_unreadable', 'detail', 'History incomplete', 'Some earlier messages could not be shown.',
    'History rows without an item were skipped on resume.'],
  ['coordinator_message_refused', 'detail', 'Message refused', 'A message to another resident was refused.',
    'The harness refused a message from a coordinator.'],
  ['mcp_call_approval_not_delivered', 'error', 'Answer not delivered', 'Your answer did not arrive.',
    'An answer to a tool approval could not be delivered to the harness.'],
  ['context_usage_unreadable', 'detail', 'Context not read', 'The context size could not be read.',
    'The harness answered the context poll in a shape that could not be read.'],
  ['harness_invalid_text', 'detail', 'Stopped', 'A message could not be read.',
    'The resident stopped because the harness wrote invalid text.'],
  ['harness_input_unavailable', 'detail', 'Stopped', 'Messages are no longer accepted.',
    'The resident stopped because the harness stopped reading its input.'],
  ['harness_line_too_large', 'detail', 'Stopped', 'Something could not be read.',
    'The resident stopped because the harness output passed a limit.'],
];

test.each(FAILURE_WORDS)(
  'every visible failure subtype reads with its label, line and lead (%s)',
  (subtype, field, label, line, lead) => {
    const record: Record<string, unknown> = { type: 'tunel', subtype };
    if (field !== null) record[field] = 'x';
    expect(toTraceItems(record)).toEqual([{
      kind: 'failure', subtype, label, detail: line, ...(field !== null ? { reason: 'x' } : {}),
    }]);
    expect(failureLead(subtype as Parameters<typeof failureLead>[0])).toBe(lead);
  },
);

// The Codex shim writes an unmatched reply's JSON-RPC request id as an
// integer (`codex/rpc.rs`), so the detail is read from a number as well as a
// string.
test('an unmatched reply keeps its numeric request id for the disclosure', () => {
  expect(toTraceItems({ type: 'tunel', subtype: 'harness_reply_unmatched', id: 42 }, 'codex')).toEqual([{
    kind: 'failure', subtype: 'harness_reply_unmatched', label: 'Unexpected answer',
    detail: 'Unexpected answer.', reason: '42',
  }]);
  // A value that is neither a word nor a finite number is not invented into one.
  expect(toTraceItems({ type: 'tunel', subtype: 'harness_reply_unmatched', id: { n: 1 } })[0])
    .not.toHaveProperty('reason');
});

// The spool's account is composed from three counts rather than read from
// one field.
test('the spool overflow reads with its label, line, lead and composed account', () => {
  expect(toTraceItems({
    type: 'tunel', subtype: 'spool_overflow', dropped_records: 2, dropped_bytes: 3, spool_max_bytes: 9,
  })).toEqual([{
    kind: 'failure', subtype: 'spool_overflow', label: 'Records lost', detail: 'Some messages were lost.',
    reason: '2 records and 3 bytes lost. At most 9 bytes can wait.',
  }]);
  expect(failureLead('spool_overflow')).toBe('The spool overflowed and dropped records.');
});

test('the failure table and the shim’s subtypes are the same list', () => {
  const visible = [...FAILURE_WORDS.map(([subtype]) => subtype), 'spool_overflow', 'allowed_tools_not_applied'];
  const failures = TUNEL_SUBTYPES.filter((subtype) => {
    const item = toTraceItems({ type: 'tunel', subtype, state_since: 1 })[0];
    return item?.kind === 'failure';
  });
  // `allowed_tools_not_applied` is read but never drawn.
  expect([...failures, 'allowed_tools_not_applied'].sort()).toEqual([...visible].sort());
});

test('allowed_tools_not_applied and the expiry records written on every expired Codex approval draw nothing', () => {
  expect(failureLead('allowed_tools_not_applied')).toBe('The harness does not support a tool allowlist.');
  for (const harness of ['claude-code', 'codex'] as const) {
    expect(toTraceItems({ type: 'tunel', subtype: 'allowed_tools_not_applied', detail: 'x' }, harness)).toEqual([]);
    expect(toTraceItems({
      type: 'tunel', subtype: 'expiry_decline_delivered_to_codex', request_id: 'r1',
      method: 'item/commandExecution/requestApproval', delivered: true, detail: 'x',
    }, harness)).toEqual([]);
    expect(toTraceItems({
      type: 'tunel', subtype: 'expiry_correction_sent', request_id: 'r1', delivered: true, detail: 'x',
    }, harness)).toEqual([]);
  }
});

// Codex's history of the keyboard period could not be read. It is the same
// boundary as an unreadable Claude transcript, so it reads the same, and its
// record's `detail` is not drawn.
test('the keyboard period that Codex could not read reads as a pick-up with no detail', () => {
  const record = {
    type: 'tunel', subtype: 'harness_history_unreadable',
    detail: 'thread/read failed: no rollout found for thread 0199',
  };
  expect(toTraceItems(record, 'codex')).toEqual([{
    kind: 'failure', subtype: 'harness_history_unreadable', label: 'Picked up',
    detail: 'The terminal part could not be shown.',
  }]);
  const row = failureRow(record);
  expect(row.textContent).toContain('The terminal part could not be shown.');
  expect(row.textContent).not.toContain('rollout');
  expect(row.querySelector('[data-unfold]')).toBeNull();
});

test('task notifications read finished, failed or stopped, and an unknown status is an unknown record', () => {
  const note = (task_id: string, status: string, usage?: unknown) => toTraceItems({
    type: 'system', subtype: 'task_notification', task_id, status, ...(usage ? { usage } : {}),
  });
  expect(note('a1', 'completed')).toEqual([{ kind: 'note', text: 'Sub-agent finished.' }]);
  expect(note('a1', 'failed')).toEqual([{ kind: 'note', text: 'Sub-agent failed.' }]);
  expect(note('a1', 'stopped')).toEqual([{ kind: 'note', text: 'Sub-agent stopped.' }]);
  expect(note('b1', 'completed')).toEqual([{ kind: 'note', text: 'Background task finished.' }]);
  expect(note('b1', 'failed')).toEqual([{ kind: 'note', text: 'Background task failed.' }]);
  expect(note('b1', 'stopped')).toEqual([{ kind: 'note', text: 'Background task stopped.' }]);
  const later = { type: 'system', subtype: 'task_notification', task_id: 'a1', status: 'paused' };
  expect(toTraceItems(later)).toEqual([{ kind: 'raw', text: JSON.stringify(later) }]);
  const inherited = { type: 'system', subtype: 'task_notification', task_id: 'a1', status: 'toString' };
  expect(toTraceItems(inherited)).toEqual([{ kind: 'raw', text: JSON.stringify(inherited) }]);
});

// Everything the harness and the computer say is one record bubble; what a
// participant says, a card and a container are not.
const NOW_TS = 1_700_000_000_000;
const BUBBLE_KINDS: [string, TraceItem][] = [
  ['raw', { kind: 'raw', text: '{"type":"system","subtype":"new_thing"}' }],
  ['grantPhase', { kind: 'grantPhase', operationId: 'op', phase: 'starting-new', raw: {} }],
  ['grantOutcome', { kind: 'grantOutcome', operationId: 'op', outcome: 'rolled-back', raw: {} }],
  ['spawnOutcome', { kind: 'spawnOutcome', result: 'failed', eventId: 'e', operationId: 'op', raw: {} }],
  ['nativeDelegation', { kind: 'nativeDelegation', itemId: 'i', childIds: [], raw: {} }],
  ['nativeActivity', { kind: 'nativeActivity', itemId: 'i', activity: 'collabAgentToolCall', status: 'completed', raw: {} }],
  ['note', { kind: 'note', text: 'Alpha.' }],
  ['lifecycle', { kind: 'lifecycle', mark: 'stopped', tone: 'ended', label: 'Alpha' }],
  ['sessionStarted', { kind: 'sessionStarted', at: NOW_TS }],
  ['importedBoundary', { kind: 'importedBoundary', boundary: 'keyboard_resume', label: 'Alpha' }],
  ['failure', { kind: 'failure', subtype: 'spool_overflow', label: 'Alpha', detail: 'Beta.' }],
  ['nativeSourceUnverified', { kind: 'nativeSourceUnverified', eventId: 'e', diagnostic: 'Alpha.' }],
  ['result', { kind: 'result', text: 'Alpha (1.0s)' }],
  ['tool', { kind: 'tool', name: 'Bash', summary: 'Bash: ls', detail: 'ls' }],
  ['compaction', { kind: 'compaction', preTokens: 2, postTokens: 1 }],
  ['failed compaction', { kind: 'compaction', failed: true, record: {} }],
  ['usageLimit', { kind: 'usageLimit', resetsAt: NOW_TS, record: {} }],
  ['unjoined', { kind: 'unjoined', omittedBytes: 10 }],
];

/** The one record bubble a row draws: the row itself, or the bubble at the
 *  head of a row that also carries links or messages under it. */
function bubbleOf(row: HTMLElement): Element | null {
  return row.classList.contains('record-bubble') ? row : row.querySelector(':scope > .record-bubble');
}

// Mutation: draw `note` as the old `.tline.is-note` message row. Its case fails.
test.each(BUBBLE_KINDS)('a %s row is a record bubble', (_kind, item) => {
  const row = traceRow(item, NOW_TS, { ...CTX, h: { onOpenSpawnedPane: vi.fn() } as unknown as TraceContext['h'] });
  expect(bubbleOf(row)).not.toBeNull();
  expect(row.querySelectorAll('.record-bubble').length + (row.classList.contains('record-bubble') ? 1 : 0)).toBe(1);
  expect(bubbleOf(row)!.querySelector('[data-record-title]')?.textContent).not.toBe('');
  expect(row.hasAttribute('data-line')).toBe(true);
});

const NOT_BUBBLES: [string, TraceItem][] = [
  ['text', { kind: 'text', role: 'assistant', text: 'Alpha.' }],
  ['text from the phone', { kind: 'text', role: 'user', text: 'Alpha.' }],
  ['coordinatorMessage', toTraceItems(coordinatorMessage())[0]!],
  ['approval', toTraceItems({
    type: 'tunel', subtype: 'approval_request', request_id: 'r1', tool_name: 'Bash', display_name: 'Bash',
    description: null, reason: null, card: { card: 'permission', input: { command: 'ls' } }, suggestions: [],
  })[0]!],
  ['approvalResolved', toTraceItems({
    type: 'tunel', subtype: 'approval_resolved', request_id: 'r1', outcome: 'answered', reply: 'Alpha',
  })[0]!],
];

// Mutation: give the `text` row the `record-bubble` class. Both text cases fail.
test.each(NOT_BUBBLES)('a %s row is not a record bubble', (_kind, item) => {
  const row = traceRow(item, NOW_TS, CTX);
  expect(row.classList.contains('record-bubble')).toBe(false);
  expect(row.querySelector('.record-bubble')).toBeNull();
});

// A container is not a bubble; each of its children is drawn by the same
// rules. Mutation: draw each child of `nativePeerTurn` as a raw bubble. The
// message child is no longer a message.
test('a container keeps its messages as messages and its records as bubbles', () => {
  const children: TraceItem[] = [
    { kind: 'text', role: 'assistant', text: 'Alpha.' },
    { kind: 'tool', name: 'Bash', summary: 'Bash: ls', detail: 'ls' },
  ];
  for (const container of [
    { kind: 'nativePeerTurn', itemUuid: 'u', answered: 'Beta.', items: children, source: {} },
    { kind: 'nativeClaudeHistory', items: children, source: {} },
  ] as TraceItem[]) {
    const row = traceRow(container, NOW_TS, CTX);
    expect(row.classList.contains('record-bubble'), container.kind).toBe(false);
    const kids = Array.from(row.querySelectorAll('[data-line]'));
    expect(kids[0]!.classList.contains('tline'), container.kind).toBe(true);
    expect(kids[0]!.querySelector('.record-bubble'), container.kind).toBeNull();
    expect(kids[1]!.classList.contains('record-bubble'), container.kind).toBe(true);
  }
  const imported = traceRow({ kind: 'imported', item: children[0]!, at: NOW_TS }, NOW_TS, CTX);
  expect(imported.classList.contains('tline')).toBe(true);
  expect(imported.classList.contains('record-bubble')).toBe(false);
});

// Codex reasoning reads as Claude's thinking rows do, and a plan as a plan;
// every other note is the computer's record.
// Mutation: title every note `RECORD_TITLE` in the `note` case. The
// reasoning and plan expectations fail.
test('a Codex reasoning or plan note is titled by what it is, any other note is a Record', () => {
  const titleOfItem = (body: Record<string, unknown>) => titleOf(traceRow(toTraceItems(body, 'codex')[0]!, NOW_TS, CTX));
  expect(titleOfItem({ item: { type: 'reasoning', id: 'r', summary: ['Alpha.'], content: [] } })).toBe(NOTE_TITLE.thinking);
  expect(titleOfItem({ item: { type: 'plan', id: 'p', text: 'Alpha.' } })).toBe(NOTE_TITLE.plan);
  expect(titleOfItem({ method: 'warning', params: { message: 'Alpha.' } })).toBe(RECORD_TITLE);
  expect(titleOf(traceRow(toTraceItems({ omitted_bytes: 10 })[0]!, NOW_TS, CTX))).toBe(RECORD_TITLE);
});

// Mutation: slice the name off any summary that merely starts with it (the
// old `startsWith(item.name)` rule). "AlphaBeta gamma" loses its first word.
test('a tool preview is the summary after exactly "<name>: ", and otherwise the whole summary', () => {
  const tool = (summary: string) => traceRow({ kind: 'tool', name: 'Alpha', summary, detail: 'd' }, NOW_TS, CTX);
  expect(previewOf(tool('Alpha: beta'))).toBe('beta');
  expect(previewOf(tool('AlphaBeta gamma'))).toBe('AlphaBeta gamma');
  expect(previewOf(tool('Alpha'))).toBeUndefined();
  expect(previewOf(tool('beta'))).toBe('beta');
});
