// The words the conversation, the landing, the cards and Settings draw from
// one table each. The expected values are written out here, apart from the
// source, so a rewording in either place fails.
import { test, expect } from 'vitest';
import {
  UNKNOWN_RECORD_LABEL, SUB_AGENT_NOTICE_LABEL, SUB_AGENT_ERROR_LABEL, IMPORTED_SUFFIX,
  SPAWN_OUTCOME_PREVIEW, GRANT_PHASE_PREVIEW, GRANT_OUTCOME_PREVIEW, GRANT_REASON_SENTENCE,
  WRITE_ACCESS_TITLE, SUB_AGENT_TITLE, RECORD_TITLE, STARTED_TITLE, RESULT_TITLE, EXPLAIN_LEAD, recordPreview,
  WITHHELD_WORDS,
} from '../../src/model/trace-words.js';
import { SANDBOX_UNAVAILABLE_SENTENCE } from '../../src/model/refusals.js';
import { FOUND_TOO_LARGE } from '../../src/model/found-words.js';
import { GRANT_OUTCOMES, GRANT_PHASES } from '../../src/model/trace-rows.js';

test('the conversation’s labels read in the operator’s words', () => {
  expect(UNKNOWN_RECORD_LABEL).toBe('Unknown record');
  expect(SUB_AGENT_NOTICE_LABEL).toBe('Sub-agent notice');
  expect(SUB_AGENT_ERROR_LABEL).toBe('Sub-agent error');
  expect(IMPORTED_SUFFIX).toBe(' · terminal');
  expect(WRITE_ACCESS_TITLE).toBe('Write access');
  expect(SUB_AGENT_TITLE).toBe('Sub-agent');
  expect(RECORD_TITLE).toBe('Record');
  expect(STARTED_TITLE).toBe('Started');
  expect(RESULT_TITLE).toBe('result');
});

test('a sub-agent launch either started or did not', () => {
  expect(SPAWN_OUTCOME_PREVIEW).toEqual({
    launched: 'Started.',
    failed: 'Not started.',
    refused: 'Not started.',
    cancelled: 'Not started.',
  });
});

test('an answer moderation withheld reads as the operator chose', () => {
  expect(WITHHELD_WORDS).toEqual({
    hide: { title: 'Answer withheld', preview: 'Replaced by a helpline notice.' },
    block: { title: 'Answer withheld', preview: 'Blocked by moderation.' },
  });
});

test('every write access phase and outcome has one sentence', () => {
  expect(GRANT_PHASE_PREVIEW).toEqual({
    'approved-desired': 'Approved. Not in effect yet.',
    'stopping-old': 'Restarting the resident.',
    'starting-new': 'Restarting the resident.',
    'awaiting-registration': 'Unknown.',
    'rolling-back': 'Undoing the change.',
    failed: 'Failed.',
  });
  expect(GRANT_OUTCOME_PREVIEW).toEqual({
    effective: 'On.',
    expired: 'Expired. Nothing changed. The model was told you were away.',
    'rolled-back': 'Undone. Nothing changed.',
    stopped: 'Failed. The resident stopped.',
  });
  expect(Object.keys(GRANT_PHASE_PREVIEW).sort()).toEqual([...GRANT_PHASES].sort());
  expect(Object.keys(GRANT_OUTCOME_PREVIEW).sort()).toEqual([...GRANT_OUTCOMES].sort());
});

// Mutation: return `text` whole from `recordPreview`. The three restating
// cases keep their first sentence and fail.
test('a preview drops a first sentence that only restates its title', () => {
  // Synthetic words, so no assertion copies a sentence the app draws.
  expect(recordPreview('Alpha beta', 'Alpha beta. Gamma.')).toBe('Gamma.');
  expect(recordPreview('Alpha beta', 'Alpha was beta. Gamma.')).toBe('Gamma.');
  expect(recordPreview('Did not go', 'Didn’t go. Gamma.')).toBe('Gamma.');
  expect(recordPreview('Alpha beta', 'Alpha beta.')).toBeUndefined();
  expect(recordPreview('Alpha beta', 'Delta. Gamma.')).toBe('Delta. Gamma.');
  expect(recordPreview('Alpha beta', undefined)).toBeUndefined();
  expect(recordPreview('Alpha beta', '  ')).toBeUndefined();
});

test('a write access reason the app knows reads as a sentence', () => {
  expect(GRANT_REASON_SENTENCE).toEqual({
    'harness-configuration-changed': 'The resident restarts with new settings.',
    [SANDBOX_UNAVAILABLE_SENTENCE]:
      'The sandbox is missing or out of date. Run the installer again on the computer.',
  });
});

test('every explanation behind a ▸ opens with its lead sentence', () => {
  expect(EXPLAIN_LEAD).toEqual({
    'unknown-record': 'This record has no wording in this app.',
    'sub-agent-notice': 'A sub-agent sent a notice this app does not show.',
    'sub-agent-error': 'A sub-agent reported an error.',
    'spawn-outcome': 'A sub-agent launch ended with this record.',
    'compaction-failed': 'The compaction ended with this record.',
    'usage-limit': 'This is the usage limit record.',
    'write-access-row': 'This is the write access record.',
    'write-access-card': 'The write access request names its owner and revisions.',
    'write-access-card-result': 'The write access answer came back with this result.',
    'lifecycle-unmapped': 'Tunel gave this reason for the change.',
    'row-reason-unmapped': 'Tunel gave this reason for the resident’s state.',
    undelivered: 'A message was not delivered to the resident.',
    disk: 'A filesystem the residents write to is low on space. Free space there before large writes.',
    'deploy-refused': 'The updater refused the deploy.',
    'deploy-rolled-back': 'The updater rolled the deploy back.',
    'deploy-rollback-failed': 'The updater could not restore the previous version.',
    'deploy-unknown-outcome': 'The updater reported an outcome this app does not know.',
    'revoke-unknown': 'The device could not be removed.',
    'folder-picker': 'The folder could not be listed.',
    explorer: 'The folder could not be opened.',
    'launch-unlisted': 'The launch was refused with this reason.',
    'app-bad-manifest': 'The app’s tunel-app.toml could not be read. Fix it, then open the app again.',
    'app-start-failed': 'The app’s command failed with this error.',
  });
});

test('messages of a found conversation too large to show are counted in a sentence', () => {
  expect(FOUND_TOO_LARGE(1)).toBe('1 message too large to show.');
  expect(FOUND_TOO_LARGE(3)).toBe('3 messages too large to show.');
});
