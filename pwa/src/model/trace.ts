import type {
  CoordinatorOrigin, CoordinatorProjection, TraceState, Transition,
} from './types.js';

export const initialTrace: TraceState = {
  gaps: new Map(), harnessModels: new Map(), coordinatorMessages: new Map(),
  unidentifiedOwners: new Set(), projectionRevisions: new Map(),
};

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);

/** The owner whose unidentified channel this is, or nothing. */
function unidentifiedOwner(channel: string): string | undefined {
  const prefix = 'native-unattributed/';
  if (!channel.startsWith(prefix)) return undefined;
  const ownerId = channel.slice(prefix.length);
  return ownerId && !ownerId.includes('/') ? ownerId : undefined;
}

/** Typed coordinator provenance only. An unrecognized marker is not guessed
 *  into a trusted identity and stays out of the normalized projection. */
export function coordinatorOrigin(body: unknown): CoordinatorOrigin | undefined {
  if (!isRecord(body) || !isRecord(body.coordinator_origin)) return undefined;
  const origin = body.coordinator_origin;
  if (origin.version !== 1 || typeof origin.coordinator_id !== 'string'
    || typeof origin.coordinator_name !== 'string') return undefined;
  return { coordinatorId: origin.coordinator_id, coordinatorName: origin.coordinator_name };
}

function coordinatorProjection(body: Record<string, unknown>): CoordinatorProjection | undefined {
  if (body.type !== 'tunel' || body.subtype !== 'coordinator_message') return undefined;
  const strings = [
    'message_id', 'exchange_id', 'sender_id', 'sender_name', 'recipient_id',
    'recipient_name', 'direction', 'text', 'stage',
  ] as const;
  if (!strings.every((field) => typeof body[field] === 'string')) return undefined;
  if (typeof body.timestamp_ms !== 'number' || !Number.isFinite(body.timestamp_ms)) return undefined;
  if (body.projection_id !== undefined && typeof body.projection_id !== 'string') return undefined;
  if (body.participant_id !== undefined && typeof body.participant_id !== 'string') return undefined;
  return {
    messageId: body.message_id as string,
    projectionId: typeof body.projection_id === 'string' ? body.projection_id : '',
    participantId: typeof body.participant_id === 'string' ? body.participant_id : '',
    exchangeId: body.exchange_id as string,
    senderId: body.sender_id as string,
    senderName: body.sender_name as string,
    recipientId: body.recipient_id as string,
    recipientName: body.recipient_name as string,
    direction: body.direction as string,
    timestampMs: body.timestamp_ms,
    text: body.text as string,
    stage: body.stage as string,
    ...(coordinatorOrigin(body) ? { coordinatorOrigin: coordinatorOrigin(body)! } : {}),
  };
}

function stageRank(stage: string): number {
  switch (stage) {
    case 'pending': return 0;
    case 'transport-accepted': return 1;
    case 'harness-accepted':
    case 'delivered':
    case 'refused':
    case 'unknown': return 2;
    default: return -1;
  }
}

/** Whether a message already at `previous` keeps it when a record at
 *  `incoming` arrives: the stage only ever moves forward, and a final stage
 *  is never replaced. Exported for the conversation, which folds the stored
 *  records of one message into one row by the same rule. */
export function preserveCoordinatorStage(previous: string, incoming: string): boolean {
  if (previous === incoming) return false;
  const previousRank = stageRank(previous);
  const incomingRank = stageRank(incoming);
  if (previousRank === 2 || incomingRank < 0) return true;
  return previousRank >= 0 && incomingRank < previousRank;
}

export interface ProjectionEvent {
  readonly channel: string;
  readonly revision: number;
  /** `trace` for stored trace records; the other words are typed control
   *  projection markers written by the control plane. */
  readonly type: string;
  readonly body: unknown;
}

/** Folds typed trace/control markers by their durable identity. Sequence is a
 *  per-channel revision: stale replay is ignored. */
export function foldProjection(s: TraceState, event: ProjectionEvent): TraceState {
  if (!Number.isSafeInteger(event.revision) || event.revision < 0) return s;
  const previousRevision = s.projectionRevisions.get(event.channel);
  if (previousRevision !== undefined && event.revision <= previousRevision) return s;

  const revisions = new Map(s.projectionRevisions).set(event.channel, event.revision);
  let withRevision: TraceState = { ...s, projectionRevisions: revisions };
  // Anything on an owner's unidentified channel puts the "Unidentified
  // sub-agent" row in that owner's Spawned pane — except a heartbeat. One
  // there is for a call of the owner's own that the shim could not key (and
  // was routed there for every owner call before heartbeats went to their
  // caller), so it is the owner's record, and the owner's conversation draws
  // a heartbeat as nothing. A channel holding only those opened empty.
  const unidentified = unidentifiedOwner(event.channel);
  const heartbeat = event.type === 'trace' && isRecord(event.body) && event.body.type === 'tool_progress';
  if (unidentified !== undefined && !heartbeat && !s.unidentifiedOwners.has(unidentified)) {
    withRevision = { ...withRevision, unidentifiedOwners: new Set(s.unidentifiedOwners).add(unidentified) };
  }
  if (!isRecord(event.body)) return withRevision;

  const projection = coordinatorProjection(event.body);
  if (event.type === 'trace' && projection) {
    const previous = s.coordinatorMessages.get(projection.messageId);
    if (previous && preserveCoordinatorStage(previous.stage, projection.stage)) return withRevision;
    const coordinatorMessages = new Map(s.coordinatorMessages).set(projection.messageId, projection);
    return { ...withRevision, coordinatorMessages };
  }

  return withRevision;
}

/** Records the gap a `gap` connection event reported. Takes the gap's own
 *  fields rather than the `ConnEvent` arm, so a caller does not have to
 *  fabricate a `kind` discriminant this never reads.
 *
 *  A `Transition` — not state alone — because a later task may want this
 *  call site to act on the new gap; today it emits nothing, matching
 *  `app.ts`'s own handler, which only ever reassigned local state. */
export function gapSeen(
  s: TraceState,
  g: { channel: string; from: number; to: number; count: number },
): Transition<TraceState> {
  return { state: { ...s, gaps: new Map(s.gaps).set(g.channel, g) }, effects: [] };
}

/** The gap being tracked for one channel, or null.
 *
 *  Every reader of this state already wanted this question and asked it by
 *  hand — `gapClosed` below, `expandGap`, and the render in `app.ts`. Naming
 *  it once makes the storage an implementation detail, which is what lets the
 *  single slot below become a slot per channel without touching a caller. */
export function gapFor(
  s: TraceState,
  channel: string,
): { channel: string; from: number; to: number; count: number } | null {
  return s.gaps.get(channel) ?? null;
}

/** What a `gap-closed` event means: the tracked gap clears only if it is for
 *  the channel the event names. A gap for a different channel — or no gap at
 *  all — is returned unchanged, by reference, so a caller can tell "nothing
 *  changed" without a deep comparison. Records only what the event means, so
 *  it hands back state alone rather than a `Transition`. */
export function gapClosed(s: TraceState, channel: string): TraceState {
  if (!s.gaps.has(channel)) return s;
  const gaps = new Map(s.gaps);
  gaps.delete(channel);
  return { ...s, gaps };
}

/** Unconditional clear, for the routes that leave or replace the open
 *  resident tree: opening a session or a workspace, and going back to the
 *  lists. Gaps are per channel and a tree's channels (parent, children) are
 *  all kept while it stays open, so moves inside it — the Spawned pane, a
 *  child and Back — do not call this. */
export function clearGap(s: TraceState): TraceState {
  return s.gaps.size === 0 ? s : { ...s, gaps: new Map() };
}

/** Starts a walk of the tracked gap, bounded by `limit` if one is given.
 *
 *  Emits two effects, in a fixed order that is the whole point of this
 *  function: `reserve-cache` before `expand-gap`. The cache evicts from the
 *  front and the walk fetches oldest-first, so a full ring discards each
 *  fetched page as the next arrives if the room is not made first — the
 *  reverse order delivers nothing to the view at all. Reserving happens once
 *  per request, not inside the walk, which is what bounds the growth: the
 *  walk asks for a page per reply, and reserving on each of those would raise
 *  the ceiling by the remaining span again every time.
 *
 *  The reserve is only for room this ask can actually bring back — the
 *  smaller of `limit` and what the gap still holds — so a tap meaning "a
 *  hundred more" does not raise the ceiling by a whole conversation.
 *
 *  `reserve-cache` is emitted only when the tracked gap matches the channel
 *  asked about; `expand-gap` is emitted regardless. That asymmetry is not
 *  incidental: a channel with no tracked gap here still has the connection
 *  ask (the gap may be known server-side even if this device missed the
 *  event announcing it), but there is nothing local to reserve room against. */
export function expandGap(s: TraceState, channel: string, limit?: number): Transition<TraceState> {
  const effects: Transition<TraceState>['effects'] = [];
  const tracked = s.gaps.get(channel);
  if (tracked) {
    effects.push({ kind: 'reserve-cache', channel, count: Math.min(limit ?? tracked.count, tracked.count) });
  }
  effects.push({ kind: 'expand-gap', channel, limit });
  return { state: s, effects };
}

/** The harness states its own model only on the `system`/`init` record it
 *  emits at the start of every turn — captured here on the way past, since
 *  the trace no longer shows that record at all. Kept outside `TraceCache`,
 *  which evicts old frames past its capacity and would otherwise lose the
 *  model once a long session's init record ages out.
 *
 *  Records what an event means rather than asking the shell to act, so this
 *  hands back state alone. Keyed by bare model id, stripped of the `trace/`
 *  prefix, matching how render looks it back up. */
export function noteHarnessModel(s: TraceState, channel: string, body: unknown): TraceState {
  if (!channel.startsWith('trace/')) return s;
  if (body === null || typeof body !== 'object') return s;
  const rec = body as Record<string, unknown>;
  if (rec.type !== 'system' || rec.subtype !== 'init' || typeof rec.model !== 'string') return s;
  const harnessModels = new Map(s.harnessModels);
  harnessModels.set(channel.slice('trace/'.length), rec.model);
  return { ...s, harnessModels };
}
