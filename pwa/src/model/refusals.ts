import type { ConnEvent } from '../conn.js';
import type { Transition } from './types.js';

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
  too_large: 'This file is too large for the reader to open.',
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
  cancel_native: 'Cancel native work',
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

/** Mirror `RefusalReason::as_wire`. Describe malformed commands without
 * retry advice because resending identical invalid bytes cannot help.
 * The operator approved the exact `unknown_model`, `stale`, and `replayed`
 * sentences as exceptions to that wording policy. They describe validly shaped
 * requests rejected for session identity, signature age, or prior execution.
 * A stopped session can be started and a stale command can be signed afresh.
 * Preserve those approved sentences. New reasons follow the no-retry-advice
 * rule unless the operator decides otherwise. */
export const REASON_WORDS: Record<RefusalReason, string> = {
  missing_field: 'something it needs was missing',
  wrong_type: 'a value was of the wrong kind',
  unknown_field: 'it carried a field this server does not know',
  unknown_action: 'it named something this server cannot do',
  malformed: 'it could not be read at all',
  unknown_model: 'it named a session this server is not running — start it again',
  stale: 'it was signed too long ago — send it again',
  replayed: 'it had already been carried out once',
};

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

/** Replace `{detail}` in `bad-manifest` with `AppRefused.detail`. Append
 * `start-failed` details, such as sandbox failures, after its fixed sentence.
 * Omit `superseded` because the screen is already awaiting a newer open. */
export const APP_REFUSAL_SENTENCE: Record<Exclude<AppRefusal, 'superseded'>, string> = {
  'disk-emergency': 'A writable filesystem is at Tunel’s emergency reserve. No App was started. Free space, then try again.',
  'disk-safety-unavailable': 'Tunel could not read the disk safety status. No App was started. Try again shortly.',
  'resource-safety-unavailable': 'Tunel could not establish the shared resident safety boundary. No App was started.',
  'not-an-app': 'This folder has no tunel-app.toml.',
  'bad-manifest': 'tunel-app.toml could not be read: {detail}',
  'start-failed': "The app's command could not be started.",
  exited: 'The app stopped while starting.',
  'not-ready': 'The app started but did not answer in time.',
  'entry-failed': 'The app answered, but its first page did not load.',
  'listens-beyond-loopback':
    'The app was listening on your home network, so it was stopped. It must listen on 127.0.0.1 only.',
  'refuses-framing': 'This app refuses to be shown inside tunel.',
  'port-unavailable': "The app's address is in use by something else.",
  'no-free-port': 'Too many apps have been opened, and no address is free.',
};

/** Derive parser and conformance vocabularies from the sentence table plus
 * `superseded`, which has no sentence. */
export const APP_REFUSALS: readonly AppRefusal[] = [
  ...(Object.keys(APP_REFUSAL_SENTENCE) as Exclude<AppRefusal, 'superseded'>[]),
  'superseded',
];

export function commandWord(wire: string): string | undefined {
  return (COMMAND_WORDS as Record<string, string>)[wire];
}

export function refusalReason(wire: string): string | undefined {
  return (REASON_WORDS as Record<string, string>)[wire];
}

/** The predicate matches both channel and type. Known-session refusals appear on their trace
 * channel, while sessionless refusals use `control`. A refusal must not appear
 * both in a conversation and on the session list. */
export function isRefusalFrame(f: ControlFrame): boolean {
  return f.channel === 'control' && f.type === 'refused';
}

/** The transition requires recognizable command and reason words. Report unreadable refusals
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
  if (refusalReason(because) === undefined) return unreadable('it gives a reason this app does not know');
  const refused = [{ command, because, at }, ...s.refused].slice(0, MAX_REFUSALS);
  return { state: { ...s, refused }, effects: [], ok: true };
}
