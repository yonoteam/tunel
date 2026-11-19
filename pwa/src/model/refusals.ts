import type { ConnEvent } from '../conn.js';
import type { Transition } from './types.js';

export const DISK_RESIDENT_EMERGENCY_SENTENCE = 'A writable filesystem is at Tunel’s emergency reserve. No resident was started. Free space, then try again.';
export const DISK_RESIDENT_UNAVAILABLE_SENTENCE = 'Tunel could not read the disk safety status. No resident was started. Try again shortly.';
/** The server's sandbox helper is missing, older than the control plane, or
 *  cannot create its namespace. The server sends this sentence itself, whole,
 *  for a launch, an app open and a write-grant relaunch; a pick-up carries the
 *  word `sandbox-unavailable` instead. Kept identical here so every place shows
 *  the same words. */
export const SANDBOX_UNAVAILABLE_SENTENCE = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';

/** The same read refusal can land in the reader or beside a path link's
 *  nearest folder. Keep its words identical on both screens. */
const READ_REFUSAL_SENTENCES: Record<string, string> = {
  not_text: 'Not a text file.',
  unreadable: 'This file could not be read.',
  too_large: 'This file is too large for the reader to open.',
};

export function readRefusalSentence(word: string): string {
  return READ_REFUSAL_SENTENCES[word] ?? 'This file could not be shown.';
}

/** The frame shape, reached through the event that carries it rather than
 *  through `../wire.js`. The model tree's import whitelist admits `../conn.js`
 *  by `import type` alone — a value import of it would pull a module that owns
 *  a WebSocket into a tree that must stay pure — and this is the same idiom
 *  `model/chat.ts` uses for the same reason. */
type ControlFrame = Extract<ConnEvent, { kind: 'frame' }>['frame'];

/** One command the server turned away, with nowhere of its own to be shown.
 *
 *  A refusal that named a session is written into that session's trace and is
 *  drawn there, because a command aimed at a session and turned away is
 *  something that happened to it. The ones here named none — a malformed
 *  `launch` is the ordinary case — or named a session the registry does not
 *  hold, and the server will not mint a trace channel named by a sender's own
 *  bytes. Those have no conversation to appear in, so they collect at the top
 *  of the session list, which is the screen the operator is already looking
 *  at when they wonder why nothing happened. */
export interface Refused {
  /** The wire word, as the server sent it. Kept rather than the sentence, so
   *  a log of this state says which command without a reader having to
   *  reverse the table below. */
  readonly command: string;
  /** The wire word for the class of malformation. Same reasoning. */
  readonly because: string;
  /** When the refusal happened, from the frame that carried it. */
  readonly at: number;
}

export interface RefusalsState {
  /** Newest first, so the list reads downwards in time the way the trace
   *  does. */
  readonly refused: readonly Refused[];
}

export const initialRefusals: RefusalsState = { refused: [] };

/** How many are held. A refused command is rare — it is a client defect or
 *  somebody probing — but nothing on this side bounds how fast one arrives,
 *  and an unbounded list at the top of the session list would push the
 *  sessions themselves off the screen and keep growing for as long as the app
 *  is open. Oldest are dropped: the newest refusal is the one the operator is
 *  standing in front of wondering about. */
export const MAX_REFUSALS = 20;

/** The commands the wire boundary can refuse, mirroring `RefusedCommand` in
 *  `crates/proto/src/link.rs`. Deliberately not every kind a device may send: a
 *  kind the boundary does not check cannot be refused, and a word for one would
 *  be a claim nothing makes true. */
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
  | 'root_response';

/** Why a command was refused, mirroring `RefusalReason` in the same file. It
 *  says the class of malformation, never the field: naming the field would mean
 *  carrying a string the sender chose in the case that matters most — an
 *  unknown field in a signed payload, where the name *is* the sender's bytes. */
export type RefusalReason =
  | 'missing_field'
  | 'wrong_type'
  | 'unknown_field'
  | 'unknown_action'
  | 'malformed'
  | 'unknown_model'
  | 'stale'
  | 'replayed';

/** The word the operator reads for each command, and the whole vocabulary of
 *  them. The record carries no sentence at all — two machine words and
 *  nothing else — precisely so the words a person sees are chosen here rather
 *  than written by the server, where they would read as a fragment of source
 *  code in the middle of a conversation.
 *
 *  Mirrors `RefusedCommand::as_wire` in `crates/proto/src/link.rs`, which is a
 *  closed set. A word with no entry is not shown as itself; see
 *  `noteRefusal`. */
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
  // Asked by the launch screen, so a refusal names the action the operator
  // was taking.
  launch_models: 'Launch',
  // `forget` is already "Remove", and it removes a session; this one removes a
  // phone. The word on its own would name neither.
  revoke_device: 'Remove device',
  open_app: 'Open app',
  root_response: 'Root command',
};

/** What each refusal means, in the register the rest of this app answers a user
 *  in. Mirrors `RefusalReason::as_wire`, also a closed set.
 *
 *  **The rule**: a sentence says what was wrong with the command and not what
 *  the operator should do about it. The five malformations are a client or a
 *  server defect — the same bytes sent again are refused the same way — so
 *  there is nothing for the operator to do, and telling them to try again
 *  would be advice this app cannot stand behind.
 *
 *  **The exception**, three words, each in the operator's own wording:
 *  `unknown_model`, `stale` and `replayed` are not malformations. Every field
 *  reads; what is wrong is the value, or the moment, or that the command had
 *  already been carried out — and each of those is a state a second action
 *  genuinely leaves behind. A command signed too long ago is fresh when it is
 *  sent again; a session that is not running can be started. Withholding the
 *  remedy there would leave the operator in front of a refusal this app knows
 *  the answer to and did not say.
 *
 *  So the rule holds for everything a resend cannot fix, and the exception is
 *  exactly the words where doing it again is the answer. A word added later
 *  gets a sentence under the rule unless the operator says otherwise; these
 *  three sentences are theirs, approved as written, and are not to be
 *  reworded here. */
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

/** Why an app did not open, mirroring `AppRefusal` in `crates/proto/src/app.rs`
 *  (kebab-case on the wire). */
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

/** The sentence for each app refusal, as the operator reads it on the app
 *  screen. `bad-manifest` carries `{detail}`, which the screen replaces with
 *  `AppRefused.detail`. `start-failed` has no slot: when it carries a detail
 *  (the server's sandbox sentence) the screen shows it after this sentence.
 *  `superseded` has none: the phone has already moved on to a newer open, so
 *  it is never drawn. */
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

/** Every word `AppRefusal` has, published for the parser and for the
 *  conformance walk. Derived from the table plus the one word with no
 *  sentence. */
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

/** Whether a frame is one of the homeless refusals this slice collects.
 *
 *  A refusal that named a session rides that session's trace channel and is
 *  drawn as a record there; only the ones with no conversation to appear in
 *  travel on `control`. Matching on the channel as well as the kind is what
 *  keeps the two apart — one refusal must not be both a mark in a trace and a
 *  line on the list. */
export function isRefusalFrame(f: ControlFrame): boolean {
  return f.channel === 'control' && f.type === 'refused';
}

/** Reads one refusal frame, or says why it could not be read.
 *
 *  Both words are required and both must be words this app has a sentence
 *  for. An unreadable one is reported rather than dropped, through the same
 *  visible frame-error flag an unreadable activity map raises — a refusal
 *  nobody is shown is the exact state the whole decision exists to end, and
 *  silently discarding one here would rebuild it one layer higher.
 *
 *  Surplus fields are ignored, not refused. The link message carries the
 *  device that sent the refused command and the record deliberately drops it;
 *  a body that grows another field later must not stop this from reading the
 *  two it needs. Strictness belongs where a field grants authority, and
 *  nothing on this path does. */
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
  // A word with no sentence is not shown as itself. The two sets are closed on
  // the server, so this can only be a server newer than this app — and the
  // wire word rendered raw would be a piece of the protocol sitting in the
  // operator's list, which is what the record carrying no prose was for.
  if (commandWord(command) === undefined) return unreadable('it names a command this app does not know');
  if (refusalReason(because) === undefined) return unreadable('it gives a reason this app does not know');
  const refused = [{ command, because, at }, ...s.refused].slice(0, MAX_REFUSALS);
  return { state: { ...s, refused }, effects: [], ok: true };
}
