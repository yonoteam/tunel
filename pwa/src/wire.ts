/** The wire schema this client speaks.
 *
 *  One number for the whole protocol: the greeting that opens a connection
 *  carries it, and so does every frame this client sends. It is the same
 *  number as `PROTO_V` in `crates/proto/src/frame.rs`, and the two are checked
 *  against each other by a test rather than by anyone remembering.
 *
 *  There is no grace period. A server refuses a greeting older than its own
 *  outright, because accepting two schemas means two paths through the one
 *  match arm that decides what a device may send, and a second path there is
 *  how a containment bypass has twice been introduced here.
 *
 *  Bumping this therefore kills every installed copy of the app until it is
 *  force-closed and reopened once. That cost is the point of bumping it at a
 *  deploy that is being watched, rather than discovering the version mechanism
 *  does not work at the first moment it is genuinely needed. */
export const PROTO_V = 2;

export interface Frame {
  v: number;
  channel: string;
  model_id?: string;
  seq: number;
  ts: number;
  type: string;
  content_type: string;
  body?: unknown;
  blob_ref?: string;
  part?: number;
  parts?: number;
}

/** Whether a frame carries anything the user interface shows.
 *
 *  The control plane's heartbeat is a liveness ping and nothing more — its
 *  arrival is already surfaced as `heartbeat-ok` / `heartbeat-lost`. Redrawing
 *  the whole view for one means the interface rebuilds itself every few seconds
 *  while the user is standing still, which is churn at best and, where a view
 *  replaces its own DOM, actively destructive to whatever they are doing in it.
 *
 *  `notify_state` is not exempt, and the difference is worth stating: it is not
 *  periodic. It arrives when this device subscribes to the control channel —
 *  once per connection, at a moment the view is being rebuilt anyway — and
 *  after a change, which is always this device's own tap and is the only thing
 *  that moves the bell it just pressed. A heartbeat redraws for nothing; this
 *  redraws exactly when something the user is looking at has changed.
 *
 *  A **read's answer** — `file_listing` or `file_window` — is exempt for a
 *  different reason again, and it is the sharper of the two. It is not
 *  periodic and it does carry something the user is looking at; but it is
 *  addressed to one screen, which draws it from the state the connection's own
 *  `file-listing` / `file-window` event produces. A blanket redraw on top of
 *  that is not a second copy of the same paint: it is a full re-render of the
 *  whole app for every page of a scrub, on the one screen whose entire purpose
 *  is to redraw smoothly under a moving finger — and it is what would take the
 *  half-typed path out of the path field, which survives a re-render of its own
 *  screen and not a rebuild of the screen.
 *
 *  The connection already returns these above the frame event, so nothing
 *  reaches here through that path today. This is the second answer to the same
 *  question and it is stated rather than assumed: a read answer is not a record
 *  and no view redraws for one.
 */
export function frameAffectsView(frame: Frame): boolean {
  if (frame.channel !== 'control') return true;
  return frame.type !== 'heartbeat' && frame.type !== 'file_listing' && frame.type !== 'file_window';
}

/** The greeting that opens a connection, before any Noise message.
 *
 *  Plaintext, and the only thing on this link that is: the encrypted session
 *  it announces does not exist yet. It carries the version so a stale client
 *  is refused at the greeting — before it is enrolled, before a token is
 *  burned, and before its first frame arrives in a shape the server no longer
 *  parses.
 */
export interface ClientHello {
  op: 'pair' | 'resume' | 'pair_request';
  v: number;
}

/** Builds the greeting for `op`.
 *
 *  Here rather than at the two call sites in `conn.ts`, so the version cannot
 *  be sent on the resume path and forgotten on the pairing path — the version
 *  gates both, and a phone pairing fresh from a stale cached app is a real
 *  state rather than a hypothetical one. */
export function encodeHello(op: ClientHello['op']): string {
  const hello: ClientHello = { op, v: PROTO_V };
  return JSON.stringify(hello);
}

export type ClientMsg =
  | { op: 'subscribe'; channel: string; after_seq: number; tail: number }
  | { op: 'send_frame'; frame: Frame }
  | { op: 'range_request'; channel: string; from_seq: number; to_seq: number; from_part: number }
  | { op: 'set_push_subscription'; subscription: string };

export type ServerMsg =
  | { op: 'paired'; device_id: string }
  // A `pair_request` was turned away, with one of `PAIR_REFUSALS`.
  | { op: 'pair_refused'; reason: string }
  | { op: 'frame'; frame: Frame }
  | { op: 'replay_gap'; channel: string; missing_from: number; missing_to: number }
  | { op: 'history'; channel: string; frames: Frame[] }
  // A store-served tail for `channel` has been relayed whole — gap marker and
  // records ahead of it. Sent even for an empty tail.
  | { op: 'tail_complete'; channel: string }
  // FROZEN. `{op:'error', message}` is the one shape on this wire that can
  // never change, and it is not frozen for tidiness.
  //
  // The switch in `Conn.onTransport` drops any op it does not know, silently
  // and by design — a client cannot act on a message it cannot read. That
  // makes every *other* op invisible to an out-of-date app, which is exactly
  // the app that has to be told it is out of date. A refusal on a new,
  // dedicated op would reach nobody who needed it.
  //
  // So the version refusal rides this one, and the sentence the operator reads
  // is composed entirely by the server: an old client cannot help compose it,
  // because it does not know the server's version and does not know it is old.
  // Adding a required field here, renaming it, or moving the sentence out of
  // `message` breaks the refusal for every app already installed — which is
  // every app that will ever see it.
  | { op: 'error'; message: string };

export interface PairingBundle {
  token: string;
  server_pub_hex: string;
  /** The CA fingerprint an older QR carries. Optional, and never read.
   *
   *  Nothing in this app ever recomputed or compared it. What authenticates a
   *  pairing is the pinned server Noise static key, checked against
   *  `server_pub_hex` before msg3. The server has stopped emitting it; the
   *  field stays here only so a QR printed before that change still parses,
   *  because a paper QR does not get redeployed. */
  ca_fingerprint?: string;
  ws_url: string;
  wg_endpoint: string;
  wg_subnet_base: string;
}

/** Why the server turned a `pair_request` away. The list `PairRefusal::ALL`
 *  in `crates/proto/src/wire.rs` names. The phone draws no sentence for any of
 *  them: every one is answered by asking again, with the same code. */
export const PAIR_REFUSALS = ['no_session', 'wrong_peer', 'busy', 'limit', 'expired'] as const;
export type PairRefusal = typeof PAIR_REFUSALS[number];

/** Encrypted payload of message 3 of a `pair_request`: six ASCII digits, the
 *  signing key, and the same proof of possession a token pairing carries. */
export interface PairRequestPayload {
  code: string;
  sign_pub: string;
  pop: string;
}

export interface PairPayload {
  token: string;
  name: string;
  sign_pub: string;
  pop: string;
}

/** One enrolled device, as `device_list` describes it.
 *
 *  Every field is the server's judgement rather than this app's, and none of
 *  them is recomputed here. `this_one` in particular is decided from the Noise
 *  session the listing was asked on — the only place the answer is honest —
 *  so a phone must never derive it by comparing ids it happens to hold.
 *
 *  `revocable` says whether a slide on this row can take the device's access
 *  away *completely*; `note` is what to do instead when it cannot. `note` is
 *  `null` rather than absent when there is nothing to say, so the shape does
 *  not change between rows. */
export interface DeviceRow {
  device_id: string;
  name: string;
  /** The first characters of the device's signing key — what the operator
   *  compares by eye against the fingerprint the desk command names. */
  fingerprint: string;
  enrolled_at: number;
  this_one: boolean;
  revocable: boolean;
  note: string | null;
  /** When the device last connected, in unix milliseconds; 0 means unknown
   *  (a server older than the field, or a device not seen since). */
  last_seen_at: number;
}

/** The most characters a device name may have, as
 *  `proto::payload::DEVICE_NAME_MAX`. Counted in characters (code points),
 *  as the server counts them, never in UTF-16 units. */
export const DEVICE_NAME_MAX = 32;

/** The answer to `list_devices`: every enrolled device, in the server's own
 *  order. Never stored and carrying `seq: 0`, like a read's answer. */
export interface DeviceList {
  devices: DeviceRow[];
}

/** The answer to a `revoke_device`, correlated by the nonce the phone signed.
 *
 *  `ok` is true for one outcome only — the one where every step ran. `reason`
 *  is a word out of a closed set the server holds, or a word of the root
 *  helper's own passed through verbatim; `null` when `ok`. */
export interface RevokeAck {
  nonce: string;
  device_id: string;
  ok: boolean;
  reason: string | null;
}

/** One usage window as a harness reported it: the share used, in whole
 *  percent and not capped at 100, and when it starts again, in unix
 *  milliseconds. */
export interface UsageWindow {
  pct: number;
  resets_at_ms: number;
}

/** What one harness answered about its usage limits.
 *
 *  **A window is absent rather than zero when it was not reported**, and the
 *  phone draws a dash for it. `error` is the sentence the operator reads about
 *  why there is no number, composed on the server and drawn verbatim; a body
 *  carrying one carries no window from an earlier check. */
export interface HarnessLimits {
  weekly?: UsageWindow;
  five_hour?: UsageWindow;
  error?: string;
  /** When this harness was asked, in unix milliseconds. */
  checked_at_ms: number;
}

/** The answer to a `usage_limits`, one entry per harness and always both. The
 *  wire key for Claude Code is `claude-code`; this side names it `claude`.
 *  Sent to the asking device alone with `seq: 0`, and never stored. */
export interface UsageLimits {
  claude: HarnessLimits;
  codex: HarnessLimits;
}

/** Where an offered model runs. Only the Ollama row sets one. Mirrors
 *  `proto::payload::ModelPlace`. */
export type ModelPlace = 'local' | 'cloud';

/** One model a launch can start on. `id` is the run name a launch carries and
 *  the recents store; `label` is what the wheel shows. Mirrors
 *  `proto::payload::LaunchModelEntry`. */
export interface LaunchModelEntry {
  id: string;
  label: string;
  place?: ModelPlace;
}

/** The answer to a `launch_models`: the models one harness row offers, the
 *  ones used recently (newest first), and the one the wheel opens on when none
 *  was. `unreachable` is set when the list's source did not answer. Sent to
 *  the asking device alone with `seq: 0`, never stored, correlated by nonce.
 *  Mirrors `proto::payload::LaunchModelsAnswer`. */
export interface LaunchModelsAnswer {
  nonce: string;
  models: LaunchModelEntry[];
  recent: string[];
  default?: string;
  unreachable: boolean;
}

const enc = new TextEncoder();
const dec = new TextDecoder();

export function encodeClient(msg: ClientMsg): Uint8Array {
  return enc.encode(JSON.stringify(msg));
}

/** Reads what the server sent, and deliberately does not check its version.
 *
 *  The asymmetry with the greeting is intended. The greeting's version is
 *  checked once, by the server, which is the side that can act on the answer:
 *  it refuses and says so. Nothing useful is available to this side of a
 *  version disagreement — an app that rejected the server's frames would
 *  produce a dead screen with no sentence on it, which is the outcome the
 *  refusal exists to prevent.
 *
 *  A frame from an *older* server must therefore keep working exactly as it
 *  did: unknown ops are dropped by the caller, unknown frame kinds are ignored
 *  by the views, and a body in a shape this app does not know is rejected by
 *  its own validator with a reason. A version test here would convert all
 *  three of those into one new failure mode and buy nothing. */
export function decodeServer(bytes: Uint8Array): ServerMsg {
  return JSON.parse(dec.decode(bytes)) as ServerMsg;
}
