import { readFileSync } from 'node:fs';
import path from 'node:path';
import { test, expect } from 'vitest';
import {
  ROW_REASON_SENTENCE, rowReasonSentence,
  LAUNCH_REFUSAL_CLAUSE, launchRefusalLine, launchStarting,
  CHAT_UNDELIVERED_SENTENCE, undeliveredLine,
  LISTING_ERROR_SENTENCE, listingError, browseError, BROWSE_SENTENCE,
  modelSheetLine, compactSheetLine, limitsError,
  MODEL_SHEET_SENTENCE, COMPACT_SHEET_SENTENCE, LIMITS_ERROR_SENTENCE,
} from '../../src/model/server-words.js';

// Resolve a filesystem path because a test's document URL is not a file URL.
const REPO = path.resolve(__dirname, '../../..');
// The control plane writes this file from its own constants
// (`crates/tunel-cp/tests/phone_sentences.rs`), so a sentence the server
// adds or changes reaches these tests without anyone copying it by hand.
const json = JSON.parse(readFileSync(path.join(REPO, 'crates/tunel-cp/tests/phone-sentences.json'), 'utf8')) as {
  launch_refusals: string[];
  row_reasons: string[];
  chat_undelivered: string[];
  listing_errors: string[];
  sandbox: string;
  compact_delivery_failure: string;
};
const unique = (xs: readonly string[]): string[] => [...new Set(xs)].sort();

test('model acknowledgements distinguish an unoffered model and unsupported switching from read failures', () => {
  for (const detail of ['That model is not one this session offers.', MODEL_SHEET_SENTENCE.notOffered]) {
    expect(modelSheetLine('refused', detail)).toBe(MODEL_SHEET_SENTENCE.notOffered);
  }
  for (const detail of ["This harness can't switch models here yet.", MODEL_SHEET_SENTENCE.unsupported, '']) {
    expect(modelSheetLine('unsupported', detail)).toBe(MODEL_SHEET_SENTENCE.unsupported);
  }
  expect(modelSheetLine('busy', '')).toBe(MODEL_SHEET_SENTENCE.busy);
  expect(modelSheetLine('failed', BROWSE_SENTENCE.busy!)).toBe(BROWSE_SENTENCE.busy);
  expect(modelSheetLine('busy', BROWSE_SENTENCE.busy!)).toBe(MODEL_SHEET_SENTENCE.busy);
  for (const result of ['failed', 'refused', 'unanswered', 'future', 'constructor', '']) {
    for (const detail of [
      'This session has not said which models it offers yet. If it was started before the last update it never will — stop and start it to change the model.',
      'Couldn’t reach this conversation. Try again.', 'Couldn’t check this conversation. Try again.',
      'Session not connected. Try again.', 'Resident not connected. Try again.',
      'Broken pipe (os error 32)', '', 'constructor', MODEL_SHEET_SENTENCE.error,
    ]) expect(modelSheetLine(result, detail), `${result}: ${detail}`).toBe(MODEL_SHEET_SENTENCE.error);
  }
});

test('compaction separates delivery, silence, busy, unavailable and check failures without adding disclosure detail', () => {
  for (const detail of ['Session not connected. Try again.', 'Resident not connected. Try again.', json.compact_delivery_failure]) {
    expect(compactSheetLine('failed', detail)).toEqual({ line: COMPACT_SHEET_SENTENCE.delivery });
  }
  for (const detail of ['Couldn’t reach this conversation. Try again.', 'Couldn’t check this conversation. Try again.', COMPACT_SHEET_SENTENCE.unknown]) {
    expect(compactSheetLine('failed', detail)).toEqual({ line: COMPACT_SHEET_SENTENCE.unknown });
  }
  expect(compactSheetLine('failed', COMPACT_SHEET_SENTENCE.busy)).toEqual({ line: COMPACT_SHEET_SENTENCE.busy });
  for (const [result, key] of [
    ['unanswered', 'unanswered'], ['busy', 'turnBusy'], ['unsupported', 'unsupported'], ['compacted', 'compacted'],
  ] as const) {
    expect(compactSheetLine(result, 'raw diagnostic')).toEqual({ line: COMPACT_SHEET_SENTENCE[key] });
  }
  for (const detail of ['Not enough messages to compact.', 'Broken pipe (os error 32)', 'constructor']) {
    expect(compactSheetLine('failed', detail)).toEqual({ line: detail });
    expect(compactSheetLine('refused', detail)).toEqual({ line: detail });
  }
  for (const [result, detail] of [['failed', ''], ['future', 'raw diagnostic'], ['', ''], ['constructor', '']]) {
    expect(compactSheetLine(result!, detail!)).toEqual({ line: COMPACT_SHEET_SENTENCE.delivery });
  }
});

test('limits errors name the row harness and remove only its known diagnostic wrapper', () => {
  for (const harness of ['Claude', 'Codex'] as const) {
    const names = harness === 'Claude' ? ['Claude Code', 'Claude'] : ['Codex'];
    for (const name of names) for (const apostrophe of ["'", '’']) {
      for (const raw of ['API Error: 401\nraw payload', '', '  raw spacing  ']) {
        expect(limitsError(harness, `${name} couldn${apostrophe}t report its limits: ${raw}`))
          .toEqual({ line: LIMITS_ERROR_SENTENCE[harness], detail: raw });
      }
    }
    const fixedDiagnostics = [
      "Codex wasn't checked: its config file couldn't be read.",
      "Codex wasn't checked: an MCP server in its config can't be turned off for the check.",
      'Not checked. Its config file couldn’t be read.',
      'Not checked. An MCP server in its config can’t be turned off for the check.',
      'Not installed.', 'Couldn’t start.', 'No answer.', 'No weekly limit for this account.',
      ...names.flatMap(name => ["isn't installed.", "couldn't be started.", "didn't answer.",
        "doesn't report a weekly limit for this account."].map(suffix => `${name} ${suffix}`)),
    ];
    for (const detail of [...fixedDiagnostics, 'unknown diagnostic', 'constructor', '',
      `${harness === 'Claude' ? 'Codex' : 'Claude Code'} couldn't report its limits: other harness`,
      `${harness} couldn't report its limits.`,
      `${harness} couldn't report its limits:raw`,
      `prefix ${harness} couldn't report its limits: raw`,
    ]) expect(limitsError(harness, detail)).toEqual({ line: LIMITS_ERROR_SENTENCE[harness], detail });
  }
});

test('each browse word becomes its sentence, and an absent or unknown word reads This folder could not be read. with the server’s words behind the ▸', () => {
  const expected = {
    outside: 'That folder is outside the allowed area.',
    missing: 'That folder does not exist.',
    not_a_folder: 'That is not a folder.',
    unreadable: 'This folder could not be read.',
    not_set_up: 'No folder is set up for launching.',
    busy: 'Busy. Try again.',
  };
  expect(BROWSE_SENTENCE).toEqual(expected);
  for (const [reason, line] of Object.entries(expected)) {
    expect(browseError(reason, 'raw /srv/path')).toEqual({ line });
  }
  for (const reason of [undefined, 'future', 'constructor', '']) {
    expect(browseError(reason, 'raw /srv/path')).toEqual({
      line: 'This folder could not be read.',
      detail: `reason: ${reason ?? 'none'}\nerror: raw /srv/path`,
    });
  }
  expect(browseError(undefined, undefined)).toEqual({
    line: 'This folder could not be read.', detail: 'reason: none\nerror: ',
  });
});

test('every launch refusal the control plane can send has a clause, and every clause names a sentence it sends', () => {
  expect(Object.keys(LAUNCH_REFUSAL_CLAUSE).sort()).toEqual(unique([...json.launch_refusals, BROWSE_SENTENCE.busy!]));
  expect(launchRefusalLine('reporter', BROWSE_SENTENCE.busy!))
    .toEqual(launchRefusalLine('reporter', 'Busy — try again.'));
});

test('every row reason has a sentence, and no sentence waits for a reason nobody sends', () => {
  expect(Object.keys(ROW_REASON_SENTENCE).sort()).toEqual(unique([
    ...json.row_reasons, ...json.row_reasons.map(reason => ROW_REASON_SENTENCE[reason]!),
  ]));
  for (const reason of json.row_reasons) {
    const line = ROW_REASON_SENTENCE[reason]!;
    expect(rowReasonSentence(line)).toBe(line);
  }
});

test('the undelivered reasons and the listing errors the server sends are all mapped', () => {
  expect(Object.keys(CHAT_UNDELIVERED_SENTENCE).sort())
    .toEqual(unique([...json.chat_undelivered, '', 'try again.',
      ...Object.values(CHAT_UNDELIVERED_SENTENCE)]));
  expect(Object.keys(LISTING_ERROR_SENTENCE).sort()).toEqual(unique([
    ...json.listing_errors, ...json.listing_errors.map(error => LISTING_ERROR_SENTENCE[error]!),
  ]));
  for (const reason of json.chat_undelivered) {
    const line = CHAT_UNDELIVERED_SENTENCE[reason]!;
    expect(undeliveredLine(line)).toEqual({ line });
  }
  for (const error of json.listing_errors) {
    const line = LISTING_ERROR_SENTENCE[error]!;
    expect(listingError(line)).toEqual({ line });
  }
});

test('launch refusal lines read "<name> not started: <clause>."', () => {
  const rows: [string, string][] = [
    ['no folder chosen', 'reporter not started: no folder chosen.'],
    ['This harness version can’t be a coordinator.', 'reporter not started: harness version can’t be a coordinator.'],
    ['no folder is set up for launching', 'reporter not started: no folder is set up for launching.'],
    ['That folder is outside the allowed area.', 'reporter not started: that folder is outside the allowed area.'],
    ['folder can’t be used', 'reporter not started: folder can’t be used.'],
    ['folder missing', 'reporter not started: folder missing.'],
    ['folder couldn’t be created', 'reporter not started: folder couldn’t be created.'],
    ['not a folder', 'reporter not started: not a folder.'],
    ['name already in use', 'reporter not started: name already in use.'],
    ['name too long', 'reporter not started: name too long.'],
    ['harness failed to start', 'reporter not started: harness failed to start.'],
    ['Busy — try again.', 'reporter not started: busy. Try again.'],
    ['Ollama works only with Codex', 'reporter not started: Ollama works only with Codex.'],
    [json.sandbox, 'reporter not started: the sandbox is missing or out of date. Run the installer again on the computer.'],
    ['no model was chosen', 'reporter not started: no model was chosen.'],
    ['Tunel could not establish the shared resident safety boundary. No resident was started.',
      'reporter not started: safety limits could not be set up.'],
    ['A writable filesystem is at Tunel’s emergency reserve. No resident was started. Free space, then try again.',
      'reporter not started: the disk is almost full. Free space, then try again.'],
    ['Tunel could not read the disk safety status. No resident was started. Try again shortly.',
      'reporter not started: the disk could not be checked. Try again.'],
  ];
  for (const [server, line] of rows) {
    expect(launchRefusalLine('reporter', server), server).toEqual({ line });
  }
  expect(launchRefusalLine(null, 'folder missing').line).toBe('Not started: folder missing.');
  expect(launchRefusalLine('reporter', undefined)).toEqual({ line: 'reporter not started.' });
  expect(launchRefusalLine('reporter', 'model_not_offered').line)
    .toBe('reporter not started: that model is no longer available. Pick another.');
});

test('an unlisted launch refusal shows no server words on the line and keeps them all behind the ▸', () => {
  expect(launchRefusalLine('reporter', 'the unit could not start: /srv/x: Permission denied')).toEqual({
    line: 'reporter not started.',
    detail: 'the unit could not start: /srv/x: Permission denied',
  });
});

test('the progress line names the resident', () => {
  expect(launchStarting('reporter')).toBe('Starting reporter…');
  expect(launchStarting(null)).toBe('Starting…');
});

test('an undelivered message says why in one sentence, and the raw reason only behind the ▸', () => {
  const [notConnected, busy, stale] = json.chat_undelivered;
  expect(undeliveredLine(notConnected!)).toEqual({ line: 'Not delivered. The resident is not connected. Try again.' });
  expect(undeliveredLine(busy!)).toEqual({ line: 'Not delivered. Busy. Try again.' });
  expect(undeliveredLine(stale!)).toEqual({ line: 'Not delivered. The resident changed. Try again.' });
  expect(undeliveredLine('try again.')).toEqual({ line: 'Not delivered. Try again.' });
  expect(undeliveredLine('')).toEqual({ line: 'Not delivered. Try again.' });
  expect(undeliveredLine('Broken pipe (os error 32)'))
    .toEqual({ line: 'Not delivered. Try again.', detail: 'Broken pipe (os error 32)' });
});

test('listing errors map, and an unlisted one asks to try again with the error behind the ▸', () => {
  expect(listingError('that path is not inside this session\'s directory')).toEqual({ line: 'That folder is outside this resident.' });
  expect(listingError('there is nothing at that path')).toEqual({ line: 'Nothing is there any more.' });
  expect(listingError('that directory could not be read')).toEqual({ line: 'This folder could not be read.' });
  expect(listingError('reading /srv/x')).toEqual({ line: 'Couldn’t open. Try again.', detail: 'reading /srv/x' });
});

test('row reasons are full sentences and an unknown reason maps to nothing', () => {
  const rows: [string, string][] = [
    ['Handoff failed — may still be running', 'Handoff failed. It may still be running.'],
    ['Lost contact — may still be running', 'Lost contact. It may still be running.'],
    ['Never started', 'Never started.'],
    ['Ended unexpectedly', 'Ended unexpectedly.'],
    ['Still running', 'Still running.'],
    ['Handoff unconfirmed — stopped', 'Handoff not confirmed. Stopped.'],
    ['stopped at a memory limit', 'Stopped at its memory limit.'],
    ['Tunel stopped this resident because a writable filesystem reached its emergency reserve.',
      'Stopped because the disk is almost full.'],
    ['Ended before it could be verified', 'Ended before it could be checked.'],
  ];
  for (const [prose, sentence] of rows) expect(rowReasonSentence(prose), prose).toBe(sentence);
  expect(rowReasonSentence('a reason from a later server')).toBeUndefined();
  // A key the table inherits rather than holds is not a reason.
  expect(rowReasonSentence('constructor')).toBeUndefined();
});
