// The control plane's fixed sentences, mapped to the words the app shows.
//
// The row, launch, chat and listing tables keep the current source sentences
// in `crates/tunel-cp/tests/phone-sentences.json`, alongside compaction delivery.
// Their tests also retain the legacy keys and accept the approved spellings.
// Unknown diagnostic text goes behind a disclosure, except a failed
// compaction's harness sentence, which remains its main line.
import {
  DISK_RESIDENT_EMERGENCY_SENTENCE, DISK_RESIDENT_UNAVAILABLE_SENTENCE, SANDBOX_UNAVAILABLE_SENTENCE, own,
} from './refusals.js';

/** A main line, and the raw text kept behind the disclosure when there is
 * any. */
export interface Worded { readonly line: string; readonly detail?: string }

export const MODEL_SHEET_SENTENCE = {
  error: 'Error receiving models, stop and pick up to try again.',
  notOffered: 'This resident does not offer that model.',
  unsupported: 'This harness can’t switch models here yet.',
  busy: 'Busy. Try again when the turn ends.',
} as const;

export const COMPACT_SHEET_SENTENCE = {
  /** The Compact button's own label while the request awaits its answer. */
  compacting: 'Compacting…',
  delivery: 'Compacting may not have run. Try again.',
  unanswered: 'No answer. Compacting may not have run. Try again.',
  busy: 'Busy. Try again.',
  turnBusy: 'Busy. Try again when the turn ends.',
  unknown: 'Unknown. Restart the resident to see it.',
  unsupported: 'Compacting is not available here.',
  compacted: 'Compacted.',
} as const;

export const LIMITS_ERROR_SENTENCE = {
  Claude: 'Error received and shown below. Check that Claude is logged in on the computer.',
  Codex: 'Error received and shown below. Check that Codex is logged in on the computer.',
} as const;

/** Accept the approved wording too, without retiring a lagging server's keys. */
function currentSpellings(table: Readonly<Record<string, string>>): Readonly<Record<string, string>> {
  return { ...table, ...Object.fromEntries(Object.values(table).map(line => [line, line])) };
}

const MODEL_DETAIL_SENTENCE: Readonly<Record<string, string>> = currentSpellings({
  'That model is not one this session offers.': MODEL_SHEET_SENTENCE.notOffered,
  "This harness can't switch models here yet.": MODEL_SHEET_SENTENCE.unsupported,
  'This session has not said which models it offers yet. If it was started before the last update it never will — stop and start it to change the model.': MODEL_SHEET_SENTENCE.error,
  'Couldn’t reach this conversation. Try again.': MODEL_SHEET_SENTENCE.error,
  'Couldn’t check this conversation. Try again.': MODEL_SHEET_SENTENCE.error,
  'Session not connected. Try again.': MODEL_SHEET_SENTENCE.error,
  'Resident not connected. Try again.': MODEL_SHEET_SENTENCE.error,
});

/** The model sheet's line for a model-switch acknowledgement. */
export function modelSheetLine(result: string, detail: string): string {
  if (result === 'unsupported') return MODEL_SHEET_SENTENCE.unsupported;
  if (result === 'busy') return MODEL_SHEET_SENTENCE.busy;
  if (result === 'failed' && detail === COMPACT_SHEET_SENTENCE.busy) return COMPACT_SHEET_SENTENCE.busy;
  if (result === 'failed' || result === 'refused') {
    return own(MODEL_DETAIL_SENTENCE, detail) ?? MODEL_SHEET_SENTENCE.error;
  }
  return MODEL_SHEET_SENTENCE.error;
}

const COMPACT_DETAIL_SENTENCE: Readonly<Record<string, string>> = currentSpellings({
  'Session not connected. Try again.': COMPACT_SHEET_SENTENCE.delivery,
  'Resident not connected. Try again.': COMPACT_SHEET_SENTENCE.delivery,
  'Couldn’t reach this conversation. Try again.': COMPACT_SHEET_SENTENCE.unknown,
  'Couldn’t check this conversation. Try again.': COMPACT_SHEET_SENTENCE.unknown,
  [COMPACT_SHEET_SENTENCE.busy]: COMPACT_SHEET_SENTENCE.busy,
});

/** Harness refusals and old raw write failures remain on the compaction line. */
export function compactSheetLine(result: string, detail: string): Worded {
  switch (result) {
    case 'compacted': return { line: COMPACT_SHEET_SENTENCE.compacted };
    case 'busy': return { line: COMPACT_SHEET_SENTENCE.turnBusy };
    case 'unanswered': return { line: COMPACT_SHEET_SENTENCE.unanswered };
    case 'unsupported': return { line: COMPACT_SHEET_SENTENCE.unsupported };
    case 'failed':
    case 'refused':
      return { line: (own(COMPACT_DETAIL_SENTENCE, detail) ?? detail) || COMPACT_SHEET_SENTENCE.delivery };
    default: return { line: COMPACT_SHEET_SENTENCE.delivery };
  }
}

/** The usage-limits row's line for a failed read, with the server's text behind the disclosure. */
export function limitsError(harness: 'Claude' | 'Codex', detail: string): { line: string; detail: string } {
  const names = harness === 'Claude' ? ['Claude Code', 'Claude'] : ['Codex'];
  for (const name of names) for (const apostrophe of ["'", '’']) {
    const prefix = `${name} couldn${apostrophe}t report its limits: `;
    if (detail.startsWith(prefix)) return { line: LIMITS_ERROR_SENTENCE[harness], detail: detail.slice(prefix.length) };
  }
  return { line: LIMITS_ERROR_SENTENCE[harness], detail };
}

/** A resident row's reason prose, as a full sentence. */
export const ROW_REASON_SENTENCE: Readonly<Record<string, string>> = currentSpellings({
  'Handoff failed — may still be running': 'Handoff failed. It may still be running.',
  'Lost contact — may still be running': 'Lost contact. It may still be running.',
  'Never started': 'Never started.',
  'Ended unexpectedly': 'Ended unexpectedly.',
  'Still running': 'Still running.',
  'Handoff unconfirmed — stopped': 'Handoff not confirmed. Stopped.',
  'stopped at a memory limit': 'Stopped at its memory limit.',
  'Tunel stopped this resident because a writable filesystem reached its emergency reserve.':
    'Stopped because the disk is almost full.',
  'Ended before it could be verified': 'Ended before it could be checked.',
});

/** A reason this build has no sentence for answers `undefined`, so the
 * caller keeps it behind the disclosure rather than on the row. */
export function rowReasonSentence(prose: string): string | undefined {
  return own(ROW_REASON_SENTENCE, prose);
}

/** The clause after "<name> not started: " for each refusal text the server
 * sends for a launch. */
export const LAUNCH_REFUSAL_CLAUSE: Readonly<Record<string, string>> = {
  'no folder chosen': 'no folder chosen.',
  'This harness version can’t be a coordinator.': 'harness version can’t be a coordinator.',
  'no folder is set up for launching': 'no folder is set up for launching.',
  'That folder is outside the allowed area.': 'that folder is outside the allowed area.',
  'folder can’t be used': 'folder can’t be used.',
  'folder missing': 'folder missing.',
  'folder couldn’t be created': 'folder couldn’t be created.',
  'not a folder': 'not a folder.',
  'name already in use': 'name already in use.',
  'name too long': 'name too long.',
  'harness failed to start': 'harness failed to start.',
  'Busy — try again.': 'busy. Try again.',
  'Busy. Try again.': 'busy. Try again.',
  'Ollama works only with Codex': 'Ollama works only with Codex.',
  [SANDBOX_UNAVAILABLE_SENTENCE]: 'the sandbox is missing or out of date. Run the installer again on the computer.',
  'no model was chosen': 'no model was chosen.',
  'Tunel could not establish the shared resident safety boundary. No resident was started.':
    'safety limits could not be set up.',
  [DISK_RESIDENT_EMERGENCY_SENTENCE]: 'the disk is almost full. Free space, then try again.',
  [DISK_RESIDENT_UNAVAILABLE_SENTENCE]: 'the disk could not be checked. Try again.',
};

/** A closed word, not server prose: the chosen model is no longer offered. */
const MODEL_NOT_OFFERED = 'model_not_offered';
const MODEL_NOT_OFFERED_CLAUSE = 'that model is no longer available. Pick another.';

/** A refusal this build does not know shows
 * no server words on the line: the whole text goes behind the disclosure. */
export function launchRefusalLine(name: string | null | undefined, reason: string | undefined): Worded {
  const head = name ? `${name} not started` : 'Not started';
  if (!reason) return { line: `${head}.` };
  const clause = reason === MODEL_NOT_OFFERED ? MODEL_NOT_OFFERED_CLAUSE : own(LAUNCH_REFUSAL_CLAUSE, reason.trim());
  return clause === undefined ? { line: `${head}.`, detail: reason } : { line: `${head}: ${clause}` };
}

/** The line shown while a launch is under way. */
export function launchStarting(name: string | null | undefined): string {
  return name ? `Starting ${name}…` : 'Starting…';
}

export const NOT_DELIVERED = 'Not delivered. Try again.';

/** The line for each reason a chat ack can carry when the message was not
 * delivered. `try again.` is the app's own reason for a send that was never
 * answered, and an empty reason carries nothing to explain. */
export const CHAT_UNDELIVERED_SENTENCE: Readonly<Record<string, string>> = currentSpellings({
  'session not connected. Try again.': 'Not delivered. The resident is not connected. Try again.',
  'busy. Try again.': 'Not delivered. Busy. Try again.',
  'native input generation is stale': 'Not delivered. The resident changed. Try again.',
  'try again.': NOT_DELIVERED,
  '': NOT_DELIVERED,
});

export function undeliveredLine(reason: string): Worded {
  const line = own(CHAT_UNDELIVERED_SENTENCE, reason);
  return line === undefined ? { line: NOT_DELIVERED, detail: reason } : { line };
}

/** The line for each error a folder listing can carry. */
export const LISTING_ERROR_SENTENCE: Readonly<Record<string, string>> = currentSpellings({
  'that path is not inside this session\'s directory': 'That folder is outside this resident.',
  'there is nothing at that path': 'Nothing is there any more.',
  'that directory could not be read': 'This folder could not be read.',
  'that session\'s directory could not be read': 'This folder could not be read.',
});

/** Closed browse words keep launch-folder refusals independent of server prose. */
export const BROWSE_SENTENCE: Readonly<Record<string, string>> = {
  outside: 'That folder is outside the allowed area.',
  missing: 'That folder does not exist.',
  not_a_folder: 'That is not a folder.',
  unreadable: 'This folder could not be read.',
  not_set_up: 'No folder is set up for launching.',
  busy: 'Busy. Try again.',
};

export function browseError(reason: string | undefined, error: string | undefined): Worded {
  const line = reason === undefined ? undefined : own(BROWSE_SENTENCE, reason);
  return line === undefined
    ? { line: 'This folder could not be read.', detail: `reason: ${reason ?? 'none'}\nerror: ${error ?? ''}` }
    : { line };
}

export function listingError(error: string): Worded {
  const line = own(LISTING_ERROR_SENTENCE, error);
  return line === undefined ? { line: 'Couldn’t open. Try again.', detail: error } : { line };
}

/** A pick-up refused before the resident could start, by result word. */
export const PICK_UP_SENTENCE: Readonly<Record<
  'resource-safety-unavailable' | 'disk-emergency' | 'disk-safety-unavailable' | 'sandbox-unavailable', string
>> = {
  'resource-safety-unavailable': 'Couldn’t pick it up. Safety limits could not be set up.',
  'disk-emergency': 'Couldn’t pick it up. The disk is almost full. Free space, then try again.',
  'disk-safety-unavailable': 'Couldn’t pick it up. The disk could not be checked. Try again.',
  'sandbox-unavailable': 'Couldn’t pick it up. The sandbox is missing or out of date. Run the installer again on the computer.',
};
