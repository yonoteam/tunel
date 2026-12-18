import type { ConnEvent } from '../connection/conn.js';
import type { Transition } from './types.js';
import { EXPLAIN_LEAD } from './explain-lead.js';

export const DISK_RESIDENT_EMERGENCY_SENTENCE = 'A writable filesystem is at Tunel’s emergency reserve. No resident was started. Free space, then try again.';
export const DISK_RESIDENT_UNAVAILABLE_SENTENCE = 'Tunel could not read the disk safety status. No resident was started. Try again shortly.';
/** Copy of the server's sandbox failure sentence for launch, app open,
 * and write-grant relaunch. Keep it identical so every screen shows the same
 * words. Pick-up instead sends `sandbox-unavailable`.
 * Causes include a missing or older helper and namespace creation failure. */
export const SANDBOX_UNAVAILABLE_SENTENCE = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';

/** The table supplies identical read-refusal wording in the reader and path-link fallback
 * folder. */
const READ_REFUSAL_SENTENCES: Record<string, string> = {
  not_text: 'Not a text file.',
  unreadable: 'This file could not be read.',
  too_large: 'This file is too large to open.',
};

export function readRefusalSentence(word: string): string {
  return READ_REFUSAL_SENTENCES[word] ?? 'This file could not be shown.';
}

/** Import `ConnEvent` as a type only. A value import would bring WebSocket
 * state into the pure model and violate its import whitelist. */
type ControlFrame = Extract<ConnEvent, { kind: 'frame' }>['frame'];

/** Refusals without a registered session appear at the top of the session
 * list. Known-session refusals belong in that session's trace. The server
 * cannot create a trace channel from an unregistered id supplied by a sender,
 * including malformed launches, so those outcomes need list-level feedback. */
export interface Refused {
  /** The field preserves the wire command so logs need no reverse translation from prose. */
  readonly command: string;
  /** The field preserves the wire refusal reason for diagnostics. */
  readonly because: string;
  /** The carrying frame's timestamp. */
  readonly at: number;
}

export interface RefusalsState {
  /** Display newest refusals first. */
  readonly refused: readonly Refused[];
}

export const initialRefusals: RefusalsState = { refused: [] };

/** The limit bounds list-level feedback: incoming refusal rates are unbounded and
 * retained errors could grow throughout an app visit and displace sessions.
 * Drop oldest entries so feedback for recent actions remains visible. */
export const MAX_REFUSALS = 20;

/** Mirror `RefusedCommand` in `crates/proto/src/link.rs`, not every device
 * frame kind. Only commands validated at the boundary can be refused there. */
export type RefusedCommand =
  | 'dictate_begin'
  | 'stop'
  | 'approval_response'
  | 'launch'
  | 'resume'
  | 'forget'
  | 'forget_many'
  | 'cancel_native'
  | 'chat'
  | 'notify'
  | 'deploy_response'
  | 'deploy_enroll'
  | 'preview'
  | 'compact'
  | 'set_harness_model'
  | 'revoke_device'
  | 'usage_limits'
  | 'launch_models'
  | 'open_app'
  | 'root_response'
  | 'write_file';

/** Mirror `RefusalReason` in `crates/proto/src/link.rs`. Classify invalid
 * payloads without including field names: unknown signed-payload field names
 * contain sender-controlled bytes and must not become refusal text. */
export type RefusalReason =
  | 'missing_field'
  | 'wrong_type'
  | 'unknown_field'
  | 'unknown_action'
  | 'malformed'
  | 'unknown_model'
  | 'stale'
  | 'replayed';

/** Translate the closed `RefusedCommand::as_wire` vocabulary into app prose.
 * Records contain `command` and `because`, not server-authored sentences.
 * Unknown values are reported by `noteRefusal`, never displayed as wire words. */
export const COMMAND_WORDS: Record<RefusedCommand, string> = {
  dictate_begin: 'Dictate',
  stop: 'Stop',
  launch: 'Launch',
  resume: 'Pick up',
  forget: 'Remove',
  forget_many: 'Remove selected',
  cancel_native: 'Cancel',
  approval_response: 'Answer',
  chat: 'Message',
  notify: 'Alerts',
  deploy_response: 'Answer deploy',
  deploy_enroll: 'Enroll deploy key',
  preview: 'Preview',
  compact: 'Compact',
  set_harness_model: 'Switch model',
  usage_limits: 'Check limits',
  // Attribute model-offer failures to the operator's Launch action.
  launch_models: 'Launch',
  // Distinguish device removal from `forget`, which removes a session.
  revoke_device: 'Remove device',
  open_app: 'Open app',
  root_response: 'Root command',
  write_file: 'Save',
};

/** One full sentence per refusal reason, for the conversation's refusal
 * boundary, the landing refusal block and the usage-limits refusal. The
 * malformed-request reasons share one sentence without retry advice, because
 * resending identical invalid bytes cannot help. The `unknown_model`, `stale`
 * and `replayed` sentences are the operator's approved words, kept as written.
 * Callers that act only on a known reason
 * look a word up with `refusalSentence`, which answers `undefined` for a word
 * this build does not know. */
export const REFUSAL_SENTENCE: Record<RefusalReason, string> = {
  missing_field: 'It was not understood.',
  wrong_type: 'It was not understood.',
  unknown_field: 'It was not understood.',
  unknown_action: 'It was not understood.',
  malformed: 'It was not understood.',
  unknown_model: 'It named a resident this computer is not running. Start it again.',
  stale: 'It was signed too long ago. Send it again.',
  replayed: 'It had already been carried out once.',
};

/** A reason this build does not know reads like a malformed request: the
 * sender's word is never quoted on screen. */
const UNKNOWN_REASON_SENTENCE = 'It was not understood.';

/** Look up only keys the table holds, so a wire word such as `constructor`
 * is not answered by the object's prototype. */
export function own<T>(table: Readonly<Record<string, T>>, v: unknown): T | undefined {
  return typeof v === 'string' && Object.prototype.hasOwnProperty.call(table, v) ? table[v] : undefined;
}

export function refusalSentence(wire: string): string | undefined {
  return own(REFUSAL_SENTENCE, wire);
}

export function refusalLabel(command: string): string {
  const word = own(COMMAND_WORDS, command);
  return word === undefined ? 'Refused' : `${word} refused`;
}

export function refusalLine(command: string, because: string): string {
  const word = own(COMMAND_WORDS, command);
  const head = word === undefined ? 'A command was refused.' : `${word} was refused.`;
  return `${head} ${refusalSentence(because) ?? UNKNOWN_REASON_SENTENCE}`;
}

/** Mirror the kebab-case `AppRefusal` in `crates/proto/src/app.rs`. */
export type AppRefusal =
  | 'disk-emergency'
  | 'disk-safety-unavailable'
  | 'resource-safety-unavailable'
  | 'not-an-app'
  | 'bad-manifest'
  | 'start-failed'
  | 'exited'
  | 'not-ready'
  | 'entry-failed'
  | 'listens-beyond-loopback'
  | 'refuses-framing'
  | 'port-unavailable'
  | 'no-free-port'
  | 'superseded';

/** Omit `superseded` because the screen is already awaiting a newer open.
 * Raw parser and launch errors belong in the disclosure, never the sentence. */
export const APP_REFUSAL_SENTENCE: Record<Exclude<AppRefusal, 'superseded'>, string> = {
  'disk-emergency': 'The disk is almost full. No app was started. Free space, then try again.',
  'disk-safety-unavailable': 'The disk could not be checked. No app was started. Try again.',
  'resource-safety-unavailable': 'Safety limits could not be set up. No app was started.',
  'not-an-app': 'This folder is not an app.',
  'bad-manifest': 'The app’s settings file has a mistake.',
  'start-failed': 'The app’s command could not be started.',
  exited: 'Stopped while starting.',
  'not-ready': 'The app started but did not answer in time.',
  'entry-failed': 'Its first page did not load.',
  'listens-beyond-loopback':
    'The app was reachable from your network, so it was stopped.',
  'refuses-framing': 'This app can’t be shown here.',
  'port-unavailable': 'The app’s address is in use by something else.',
  'no-free-port': 'Too many apps have been opened, and no address is free.',
};

/** Translate known sandbox prose and keep all other raw details off the main line. */
export function appRefusal(
  reason: Exclude<AppRefusal, 'superseded'>, detail?: string,
): { line: string; unfold?: { lead: string; detail: string } } {
  const line = APP_REFUSAL_SENTENCE[reason];
  if (reason === 'start-failed' && detail === SANDBOX_UNAVAILABLE_SENTENCE) {
    return { line: line + ' The sandbox is missing or out of date. Run the installer again on the computer.' };
  }
  if (detail && (reason === 'bad-manifest' || reason === 'start-failed')) {
    const lead = reason === 'bad-manifest' ? EXPLAIN_LEAD['app-bad-manifest'] : EXPLAIN_LEAD['app-start-failed'];
    return { line, unfold: { lead, detail } };
  }
  return { line };
}

/** Derive parser and conformance vocabularies from the sentence table plus
 * `superseded`, which has no sentence. */
export const APP_REFUSALS: readonly AppRefusal[] = [
  ...(Object.keys(APP_REFUSAL_SENTENCE) as Exclude<AppRefusal, 'superseded'>[]),
  'superseded',
];

export function commandWord(wire: string): string | undefined {
  return (COMMAND_WORDS as Record<string, string>)[wire];
}

/** Known-session refusals appear on their trace
 * channel, while sessionless refusals use `control`. A refusal must not appear
 * both in a conversation and on the session list. */
export function isRefusalFrame(f: ControlFrame): boolean {
  return f.channel === 'control' && f.type === 'refused';
}

/** Report unreadable refusals
 * through the visible frame-error path rather than silently losing feedback.
 * Ignore surplus fields for forward compatibility, including the originating
 * device omitted from the stored record. These fields grant no authority. */
export function noteRefusal(
  s: RefusalsState, body: unknown, at: number,
): Transition<RefusalsState> & { ok: boolean } {
  const unreadable = (why: string): Transition<RefusalsState> & { ok: boolean } => ({
    state: s,
    effects: [{ kind: 'report-error', message: `a refused command could not be read: ${why}` }],
    ok: false,
  });
  if (typeof body !== 'object' || body === null) return unreadable('the body is not an object');
  const { command, because } = body as { command?: unknown; because?: unknown };
  if (typeof command !== 'string') return unreadable('it does not say which command');
  if (typeof because !== 'string') return unreadable('it does not say why');
  // Newer servers can extend either vocabulary. Report unknown words
  // instead of inserting untranslated protocol terms into the session list.
  if (commandWord(command) === undefined) return unreadable('it names a command this app does not know');
  if (refusalSentence(because) === undefined) return unreadable('it gives a reason this app does not know');
  const refused = [{ command, because, at }, ...s.refused].slice(0, MAX_REFUSALS);
  return { state: { ...s, refused }, effects: [], ok: true };
}
