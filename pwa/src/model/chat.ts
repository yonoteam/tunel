import type { ConnEvent } from '../conn.js';
import { parseAck } from '../frame-body.js';
import type { ChatState, Transition } from './types.js';

/** The `frame` arm of `ConnEvent`, reused rather than redeclared so this type
 *  cannot drift from what the connection actually emits — reached through
 *  `conn.js`, which the purity gate allows as a type-only import, rather than
 *  `wire.js` directly, which it does not. */
type ChatFrame = Extract<ConnEvent, { kind: 'frame' }>['frame'];

export const initialChat: ChatState = {
  outstanding: new Map(),
  latestNonce: new Map(),
  chats: new Map(),
  drafts: new Map(),
};

/** What the composer on a session currently holds, as the composer itself
 *  reported it.
 *
 *  This replaced a scrape: `rerender()` used to read the live textarea and
 *  write the draft map before drawing, so the render path both read the DOM
 *  and wrote state — and what it recorded was only ever as fresh as the last
 *  redraw, so anything typed since was not in the map at all.
 *
 *  The scrape also keyed what it read on the session *being opened* rather
 *  than the one the textarea belonged to. That never actually misfiled
 *  anything, because both screens that can open a session clear the root
 *  first, so there was no composer left to read at that moment — but it was
 *  true only by way of two other modules, and nothing said so. Keying on the
 *  model the composer was built for makes it true here instead:
 *  `typing on one session does not disturb what another is holding` pins a
 *  misfiling this mechanism cannot express, rather than one it repaired.
 *
 *  An empty value removes the entry rather than storing `''`. A session with
 *  nothing typed on it has no draft, and this keeps the map to the sessions
 *  that actually hold one however long the app stays open. */
export function draftChanged(s: ChatState, modelId: string, text: string): ChatState {
  const drafts = new Map(s.drafts);
  if (text === '') drafts.delete(modelId);
  else drafts.set(modelId, text);
  return { ...s, drafts };
}

/** Starts a chat send. `Conn.sendChat` is what actually mints the nonce, and
 *  it does so synchronously when `perform` runs the `send-chat` effect this
 *  emits — this transition runs *before* that call, so it cannot know the
 *  nonce yet. The composition point applies `recordSent` in the same turn
 *  `perform` returns, before an acknowledgement can arrive; see `app.ts`'s
 *  `onSend`.
 *
 *  Clears any previous delivery failure for the model: without it a stale
 *  "could not be delivered" banner would survive a resend until the new
 *  ack arrives.
 *
 *  Clears the draft too, because the text has left the composer — the field
 *  empties itself in the same gesture. Here rather than on the acknowledgement
 *  on purpose: the field is free again immediately, so the next message is
 *  often half typed by the time an ack lands, and an ack that cleared the
 *  draft would take *that* away instead. A send that comes back undelivered
 *  gets its words back through `restoreUndeliveredDraft`, which writes them
 *  into the field and lets the field report them the way any keystroke
 *  would. */
export function send(
  s: ChatState, modelId: string, text: string, nativeGeneration?: number,
): Transition<ChatState> {
  const chats = new Map(s.chats);
  chats.delete(modelId);
  const drafts = new Map(s.drafts);
  drafts.delete(modelId);
  return {
    state: { ...s, chats, drafts },
    effects: [{
      kind: 'send-chat', modelId, text,
      ...(nativeGeneration !== undefined ? { nativeGeneration } : {}),
    }],
  };
}

/** How long this device waits for a send's `chat_ack` before saying it does
 *  not know whether the message arrived. Far longer than any normal round
 *  trip: the control plane publishes the receipt as soon as its write to the
 *  shim returns, which `SHIM_WRITE_TIMEOUT` bounds at two seconds, and a busy
 *  server answers at once with `CHAT_BUSY`. It equals `launchAckTimeoutMs`,
 *  the longest deadline of an ordinary command. A receipt that arrives after
 *  it still replaces the line (`ack`). */
export const CHAT_RECEIPT_TIMEOUT_MS = 30_000;

/** Records a send's outstanding entry and marks it the latest for its model.
 *  Applied in the same turn as `perform`'s `send-chat` arm, before an
 *  acknowledgement can arrive for it, and asks for the deadline after which
 *  the receipt is overdue (`receiptOverdue`). */
export function recordSent(s: ChatState, modelId: string, text: string, nonce: string): Transition<ChatState> {
  const outstanding = new Map(s.outstanding);
  outstanding.set(nonce, { modelId, text });
  const latestNonce = new Map(s.latestNonce);
  latestNonce.set(modelId, nonce);
  return {
    state: { ...s, outstanding, latestNonce },
    effects: [{ kind: 'expire-chat-receipt', nonce, after_ms: CHAT_RECEIPT_TIMEOUT_MS }],
  };
}

/** A send's receipt did not arrive by `CHAT_RECEIPT_TIMEOUT_MS`. The device
 *  stops waiting for it and, when it is still the latest send for its model,
 *  says it does not know whether it arrived: the receipt may have been lost
 *  on the way back while the message itself was delivered. So it is never
 *  sent again, never called "not delivered" (the reason stays empty) and its
 *  words are not handed back to the composer.
 *
 *  `latestNonce` is kept, because `ack` settles on it: a receipt that arrives
 *  later still replaces this line with what it says. A deadline whose receipt
 *  already came changes nothing, and neither does one for an older send,
 *  whose line a newer send owns. */
export function receiptOverdue(s: ChatState, nonce: string): ChatState {
  const sent = s.outstanding.get(nonce);
  if (!sent) return s;
  const outstanding = new Map(s.outstanding);
  outstanding.delete(nonce);
  if (s.latestNonce.get(sent.modelId) !== nonce) return { ...s, outstanding };
  const chats = new Map(s.chats);
  chats.set(sent.modelId, { text: sent.text, reason: '', nonce, unknown: true });
  return { ...s, outstanding, chats };
}

/** What an undelivered chat says when nothing more specific is known: an ack
 *  that names no reason, or a send that never left because there was no link. */
const UNDELIVERED_REASON = 'try again.';

/** A send that never left: `Conn.sendChat` found no link to put it on. Marked
 *  exactly as an undelivered ack would mark it, so the session draws the same
 *  line and gives the words back to the composer the same way
 *  (`restoreUndeliveredDraft`). `nonce` is the attempt's own identity — the
 *  key the line is dismissed by and restored once by — and goes nowhere on
 *  the wire.
 *
 *  It becomes the latest attempt for the model, so an ack still owed for an
 *  older send cannot overwrite or clear this line. Nothing is outstanding:
 *  no answer is coming, and nothing is sent later on its own. */
export function notSent(s: ChatState, modelId: string, text: string, nonce: string): ChatState {
  const latestNonce = new Map(s.latestNonce);
  latestNonce.set(modelId, nonce);
  const chats = new Map(s.chats);
  chats.set(modelId, { text, reason: UNDELIVERED_REASON, nonce });
  return { ...s, latestNonce, chats };
}

/** What a `chat_ack` means — live or replayed identically, which is what
 *  lets `app.ts`'s history loop apply this the same way its live path does.
 *
 *  Correlation fields are validated before any pending state changes: an ack
 *  with no `nonce`, or a `model_id` it does not carry, matches nothing and
 *  leaves `outstanding` untouched for a well-formed ack to still apply
 *  later.
 *
 *  An ack that does correlate always retires its own outstanding entry, even
 *  when it is not the latest send for its model — `latestNonce` is what
 *  makes an older ack harmless rather than invisible: it still stops
 *  tracking the send, but may not change what the session view shows, since
 *  a newer send's own (possibly still-unknown) outcome must not be
 *  overwritten by one that started before it.
 *
 *  A receipt for a send whose deadline already passed finds nothing
 *  outstanding, and takes the words from the `Delivery unknown` line it
 *  replaces instead. */
export function ack(s: ChatState, frame: ChatFrame): ChatState {
  if (frame.channel !== 'control' || frame.type !== 'chat_ack') return s;
  const parsed = parseAck(frame.body);
  if (!parsed.ok || !parsed.value.model_id) return s;
  const { nonce, model_id: modelId } = parsed.value;
  const sent = s.outstanding.get(nonce);
  const outstanding = new Map(s.outstanding);
  outstanding.delete(nonce);
  if (s.latestNonce.get(modelId) !== nonce) return { ...s, outstanding };
  // Delivery fields are display data, read only after correlation validates.
  const raw = frame.body as { delivered?: unknown; reason?: unknown };
  const chats = new Map(s.chats);
  const shown = s.chats.get(modelId);
  const text = sent?.text ?? (shown?.unknown === true && shown.nonce === nonce ? shown.text : '');
  if (raw.delivered === true) {
    chats.delete(modelId);
  } else {
    chats.set(modelId, {
      text,
      reason: typeof raw.reason === 'string' ? raw.reason : UNDELIVERED_REASON,
      nonce,
    });
  }
  return { ...s, outstanding, chats };
}
