import type { ConnEvent } from '../conn.js';
import { parseAck } from '../frame-body.js';
import type { ChatState, Transition } from './types.js';

/** The chat frame type reuses the connection’s frame type to prevent drift. Import it through
 * `conn.js`, which the purity gate permits as a type-only dependency.
 * Direct `wire.js` imports are excluded by that gate. */
type ChatFrame = Extract<ConnEvent, { kind: 'frame' }>['frame'];

export const initialChat: ChatState = {
  outstanding: new Map(),
  latestNonce: new Map(),
  chats: new Map(),
  drafts: new Map(),
};

/** The transition records input events using the composer’s resident id so typing in
 * one session cannot change another session’s draft. Recording during
 * render would miss typing since the last redraw and could use the newly
 * opened session’s id instead. Remove empty drafts to keep the map bounded
 * to sessions with text. */
export function draftChanged(s: ChatState, modelId: string, text: string): ChatState {
  const drafts = new Map(s.drafts);
  if (text === '') drafts.delete(modelId);
  else drafts.set(modelId, text);
  return { ...s, drafts };
}

/** The connection generates the nonce synchronously while executing
 * `send-chat`. The composition point calls `recordSent` in the same turn,
 * before an acknowledgement can arrive.
 *
 * Clear earlier delivery feedback so a previous failure does not remain
 * while the new send is pending. Clear the draft with the send gesture,
 * when the composer empties, rather than on acknowledgement: by then a new
 * message may be half typed. Undelivered sends restore text through
 * `restoreUndeliveredDraft`, which lets the field report its own input. */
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

/** The timeout allows substantially more than the expected receipt round trip:
 * the control plane publishes after the shim write, bounded by the
 * two-second `SHIM_WRITE_TIMEOUT`, and returns `CHAT_BUSY` immediately
 * when busy. Match `launchAckTimeoutMs`, the longest ordinary-command
 * deadline. Late receipts still replace the unknown-delivery line via `ack`. */
export const CHAT_RECEIPT_TIMEOUT_MS = 30_000;

/** The transition records the send in the same turn as the `send-chat` effect so
 * an acknowledgement cannot arrive before correlation state exists.
 * Schedule `receiptOverdue` for its receipt deadline. */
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

/** An expired receipt deadline cannot establish whether delivery failed:
 * the message may have arrived while its receipt was lost. Mark the latest
 * send unknown without resending, claiming non-delivery or restoring its
 * text to the composer.
 *
 * Keep `latestNonce` so a late acknowledgement can replace the unknown
 * line. Ignore deadlines after receipt or for superseded sends. */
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

/** This reason applies when an undelivered acknowledgement has none
 * or a send could not start without a link. */
const UNDELIVERED_REASON = 'try again.';

/** The transition marks a send with no link as undelivered and restores its text through
 * `restoreUndeliveredDraft`, like an undelivered acknowledgement. Its local
 * nonce identifies dismissal and one-time restoration without going on the
 * wire. Make it the latest attempt so older acknowledgements cannot replace
 * its feedback. No request is outstanding and no automatic retry occurs. */
export function notSent(s: ChatState, modelId: string, text: string, nonce: string): ChatState {
  const latestNonce = new Map(s.latestNonce);
  latestNonce.set(modelId, nonce);
  const chats = new Map(s.chats);
  chats.set(modelId, { text, reason: UNDELIVERED_REASON, nonce });
  return { ...s, latestNonce, chats };
}

/** The transition applies acknowledgements identically on live and replay paths.
 * Validate nonce and model id before changing pending state so invalid
 * frames leave a valid later receipt applicable.
 *
 * Retire a correlated send even when superseded, but update feedback only
 * for the latest nonce. Otherwise an older outcome could overwrite a newer
 * one. After a receipt deadline, recover text from the matching unknown
 * line because its outstanding entry has already been removed. */
export function ack(s: ChatState, frame: ChatFrame): ChatState {
  if (frame.channel !== 'control' || frame.type !== 'chat_ack') return s;
  const parsed = parseAck(frame.body);
  if (!parsed.ok || !parsed.value.model_id) return s;
  const { nonce, model_id: modelId } = parsed.value;
  const sent = s.outstanding.get(nonce);
  const outstanding = new Map(s.outstanding);
  outstanding.delete(nonce);
  if (s.latestNonce.get(modelId) !== nonce) return { ...s, outstanding };
  // Read delivery display fields only after validating correlation.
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

/** The transition drops every chat entry for residents the server confirmed
 * forgotten: the draft, the delivery line, the latest send's nonce and any
 * send still awaiting its receipt. An id that came back later would
 * otherwise show the old half-typed text in a new conversation, ready to be
 * sent. A late receipt or deadline for a dropped send finds no entry and
 * changes nothing. */
export function forgotten(s: ChatState, modelIds: readonly string[]): ChatState {
  const gone = new Set(modelIds);
  const named = (id: string) => gone.has(id);
  const held = [...s.drafts.keys(), ...s.chats.keys(), ...s.latestNonce.keys()].some(named)
    || [...s.outstanding.values()].some((sent) => named(sent.modelId));
  if (!held) return s;
  const without = <V>(m: ReadonlyMap<string, V>) => new Map([...m].filter(([id]) => !named(id)));
  return {
    outstanding: new Map([...s.outstanding].filter(([, sent]) => !named(sent.modelId))),
    latestNonce: without(s.latestNonce),
    chats: without(s.chats),
    drafts: without(s.drafts),
  };
}
