/** The greeting and every outgoing frame carry this version. A test compares it with
 * `PROTO_V` in `crates/proto/src/frame.rs`.
 *
 * The server requires an exact match. Supporting multiple schemas would add
 * authorization paths, which have caused containment bypasses. A version bump requires
 * installed apps to reload the new build. Make that change during an observed deploy so
 * the refusal path is exercised before an incompatible schema needs it.
 */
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

/** Heartbeats report liveness through `heartbeat-ok` / `heartbeat-lost`. Redrawing for
 * each heartbeat can destroy input in views that replace their DOM.
 *
 * Keep `notify_state` eligible for redraw: it arrives on control subscription and after
 * notification changes, when the bell needs updating.
 *
 * Read replies (`file_listing` and `file_window`) update their screen through dedicated
 * connection events. A second, app-wide redraw for each reader page can rebuild the
 * screen and erase a half-typed path. The connection returns before emitting a frame
 * event for these replies. Excluding them here also preserves that rule for callers
 * that pass them directly.
 */
export function frameAffectsView(frame: Frame): boolean {
  if (frame.channel !== 'control') return true;
  return frame.type !== 'heartbeat' && frame.type !== 'file_listing' && frame.type !== 'file_window';
}

/** The only plaintext message on the link precedes the Noise handshake. Its version lets
 * the server reject an incompatible app before enrolment, token consumption or frame
 * parsing.
 */
export interface ClientHello {
  op: 'pair' | 'resume' | 'pair_request';
  v: number;
}

/** Both pairing and resume use this greeting builder so neither path omits the version.
 * The server can therefore reject pairing from a stale cached app at the greeting.
 */
export function encodeHello(op: ClientHello['op']): string {
  const hello: ClientHello = { op, v: PROTO_V };
  return JSON.stringify(hello);
}

export type ClientMsg =
  | { op: 'subscribe'; channel: string; after_seq: number; tail: number }
  | { op: 'send_frame'; frame: Frame }
  | { op: 'range_request'; channel: string; from_seq: number; to_seq: number; from_part: number; rid?: number }
  | { op: 'set_push_subscription'; subscription: string };

export type ServerMsg =
  | { op: 'paired'; device_id: string }
  // A `pair_request` was turned away, with one of `PAIR_REFUSALS`.
  | { op: 'pair_refused'; reason: string }
  | { op: 'frame'; frame: Frame }
  | { op: 'replay_gap'; channel: string; missing_from: number; missing_to: number }
  | { op: 'history'; channel: string; frames: Frame[]; rid?: number }
  // The store-served tail for `channel`, including its gap marker and following
  // records, has been relayed completely. Sent even for an empty tail.
  | { op: 'tail_complete'; channel: string }
  // Keep `{op: 'error', message}` compatible with installed apps. The switch in
  // `Conn.onTransport` silently drops unknown operations, so a new refusal operation
  // would be invisible to the stale clients that need it.
  //
  // The server composes the entire version-refusal sentence in `message`. Adding a
  // required field, renaming a field or moving the sentence would prevent installed
  // clients from displaying the refusal.
  | { op: 'error'; message: string };

export interface PairingBundle {
  token: string;
  server_pub_hex: string;
  /** Retained for older printed QR bundles, but never read or compared. The pinned
   * server Noise static key authenticates pairing through the `server_pub_hex` check
   * before message 3. The server no longer emits the CA fingerprint.
   */
  ca_fingerprint?: string;
  ws_url: string;
  wg_endpoint: string;
  wg_subnet_base: string;
}

/** Mirrors `PairRefusal::ALL` in `crates/proto/src/wire.rs`. The phone retries every
 * refusal with the same code and displays no refusal sentence.
 */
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

/** The server supplies these fields without client recomputation. It derives `this_one`
 * from the Noise session used for the listing. Do not infer it from locally stored ids.
 *
 * The `revocable` flag indicates whether the slider can remove all access. The `note`
 * field describes the alternative when access cannot be removed, and is `null` when no
 * note is needed.
 */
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
  /** Last connection time in Unix milliseconds. Zero means unknown: the server predates
   * the field or the device has not connected since it was added.
   */
  last_seen_at: number;
}

/** Matches `proto::payload::DEVICE_NAME_MAX`. Count Unicode code points, as the server
 * does, rather than UTF-16 code units.
 */
export const DEVICE_NAME_MAX = 32;

/** Lists every enrolled device in server order. Replies use `seq: 0` and are never
 * stored, like read replies.
 */
export interface DeviceList {
  devices: DeviceRow[];
}

/** Correlated by the signed nonce. The `ok` flag is true only when every revocation step
 * succeeds. The `reason` field is a server refusal word or a verbatim root-helper
 * reason, and is `null` on success.
 */
export interface RevokeAck {
  nonce: string;
  device_id: string;
  ok: boolean;
  reason: string | null;
}

/** Harness-reported usage in whole percent, without a cap at 100. The reset time is in
 * Unix milliseconds.
 */
export interface UsageWindow {
  pct: number;
  resets_at_ms: number;
}

/** An unreported window is absent, so the phone displays a dash rather than zero. The
 * server composes `error` for verbatim display. An error response includes no windows
 * from earlier checks.
 */
export interface HarnessLimits {
  weekly?: UsageWindow;
  five_hour?: UsageWindow;
  error?: string;
  /** When this harness was asked, in unix milliseconds. */
  checked_at_ms: number;
}

/** The usage report always includes both harnesses. The wire key `claude-code` maps to
 * `claude` here.
 * Sent only to the requesting device with `seq: 0` and never stored.
 */
export interface UsageLimits {
  claude: HarnessLimits;
  codex: HarnessLimits;
}

/** Only Ollama entries specify a location. Mirrors `proto::payload::ModelPlace`.
 */
export type ModelPlace = 'local' | 'cloud';

/** The `id` is sent in launches and stored in recents. The wheel displays `label`.
 * Mirrors `proto::payload::LaunchModelEntry`.
 */
export interface LaunchModelEntry {
  id: string;
  label: string;
  place?: ModelPlace;
}

/** Lists one harness row's models, recents in newest-first order, and the initial wheel
 * selection when no recent model exists. The `unreachable` flag means the list source
 * did not answer. Replies are nonce-correlated, sent only to the requesting device with
 * `seq: 0`, and never stored. Mirrors `proto::payload::LaunchModelsAnswer`.
 */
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

/** The server's greeting check validates the version so this client can display
 * the server's refusal. Rejecting frames here would produce an empty screen without an
 * explanation.
 *
 * For frames from older servers, the caller drops unknown operations, views ignore
 * unknown frame kinds, and body validators reject unsupported shapes with a reason. A
 * version check here would replace those behaviors with a single failure mode.
 */
export function decodeServer(bytes: Uint8Array): ServerMsg {
  return JSON.parse(dec.decode(bytes)) as ServerMsg;
}
