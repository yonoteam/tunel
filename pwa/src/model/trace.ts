import type {
  CoordinatorOrigin, CoordinatorProjection, TraceState, Transition,
} from './types.js';

export const initialTrace: TraceState = {
  gaps: new Map(), harnessModels: new Map(), coordinatorMessages: new Map(),
  unidentifiedOwners: new Set(), projectionRevisions: new Map(),
};

const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);

function unidentifiedOwner(channel: string): string | undefined {
  const prefix = 'native-unattributed/';
  if (!channel.startsWith(prefix)) return undefined;
  const ownerId = channel.slice(prefix.length);
  return ownerId && !ownerId.includes('/') ? ownerId : undefined;
}

/** The parser accepts only validated, versioned coordinator provenance. Unrecognized
 * markers must not become trusted identities in the projection. */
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

/** The predicate preserves terminal stages and rejects unknown or regressive incoming stages.
 * Conversation folding uses the same rule to combine records into one row. */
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
  /** Stored records use `trace`. Other values identify typed control
   * projection markers from the control plane. */
  readonly type: string;
  readonly body: unknown;
}

/** Fold by durable identity, treating sequence as a per-channel revision to
 * ignore stale replay. */
export function foldProjection(s: TraceState, event: ProjectionEvent): TraceState {
  if (!Number.isSafeInteger(event.revision) || event.revision < 0) return s;
  const previousRevision = s.projectionRevisions.get(event.channel);
  if (previousRevision !== undefined && event.revision <= previousRevision) return s;

  const revisions = new Map(s.projectionRevisions).set(event.channel, event.revision);
  let withRevision: TraceState = { ...s, projectionRevisions: revisions };
  // Do not create an unidentified-child row for `tool_progress` alone. A
  // heartbeat may be an unattributed owner call, and conversation rendering
  // hides it, so a heartbeat-only channel would open as an empty conversation.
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

/** The transition accepts gap fields without requiring the caller to construct an unused
 * `ConnEvent.kind` discriminator. */
export function gapSeen(
  s: TraceState,
  g: { channel: string; from: number; to: number; count: number },
): Transition<TraceState> {
  return { state: { ...s, gaps: new Map(s.gaps).set(g.channel, g) }, effects: [] };
}

export function gapFor(
  s: TraceState,
  channel: string,
): { channel: string; from: number; to: number; count: number } | null {
  return s.gaps.get(channel) ?? null;
}

/** The transition preserves state identity when the named channel has no gap, allowing
 * callers to detect no change without a deep comparison. Other gaps remain. */
export function gapClosed(s: TraceState, channel: string): TraceState {
  if (!s.gaps.has(channel)) return s;
  const gaps = new Map(s.gaps);
  gaps.delete(channel);
  return { ...s, gaps };
}

/** Navigation clears gaps on leaving or replacing the resident tree, including session or
 * workspace selection and return to lists. Retain parent and child gaps while
 * navigating within the tree through Spawned, child conversations, and Back. */
export function clearGap(s: TraceState): TraceState {
  return s.gaps.size === 0 ? s : { ...s, gaps: new Map() };
}

/** Emit `reserve-cache` before `expand-gap`. Pagination fetches oldest-first,
 * so front eviction could discard fetched pages as subsequent pages arrive.
 * Reserve once per expansion, not per reply, to avoid repeatedly increasing
 * capacity by the remaining span.
 * Bound the reserve to the smaller of `limit` and the tracked gap count, so
 * a page request cannot reserve an entire conversation.
 * Request expansion even without a local gap: the server may have a gap whose
 * announcement this device missed. Reserve only against tracked local gaps. */
export function expandGap(s: TraceState, channel: string, limit?: number): Transition<TraceState> {
  const effects: Transition<TraceState>['effects'] = [];
  const tracked = s.gaps.get(channel);
  if (tracked) {
    effects.push({ kind: 'reserve-cache', channel, count: Math.min(limit ?? tracked.count, tracked.count) });
  }
  effects.push({ kind: 'expand-gap', channel, limit });
  return { state: s, effects };
}

/** Capture the model from per-turn `system`/`init` records, which the
 * conversation hides. Store it outside `TraceCache` so frame eviction cannot
 * remove the session's model. Key by bare model id for render lookups. */
export function noteHarnessModel(s: TraceState, channel: string, body: unknown): TraceState {
  if (!channel.startsWith('trace/')) return s;
  if (body === null || typeof body !== 'object') return s;
  const rec = body as Record<string, unknown>;
  if (rec.type !== 'system' || rec.subtype !== 'init' || typeof rec.model !== 'string') return s;
  const harnessModels = new Map(s.harnessModels);
  harnessModels.set(channel.slice('trace/'.length), rec.model);
  return { ...s, harnessModels };
}
