import { PROTO_V, type Frame } from '../wire.js';
import { correlate, PendingRequests } from './conn-correlate.js';
import type { ConnCore } from './conn-core.js';
import type { StopMode } from './conn.js';
import { signedBody, hex } from '../identity.js';
import { parseAck, parseApprovalAck, parseCancelNativeAck, parseForgetManyAck } from '../frame-body.js';
import type { ApprovalDecision, Harness, LaunchOn } from '../views/types.js';
import { MAX_IDS_PER_REQUEST } from '../model/bulk-removal.js';

/** Launching, resuming, stopping and forgetting residents, cancelling a
 * native child, answering approvals and sending chat. */
export class ConnLifecycle {
  private readonly requestLifetimeOwners: { cancelAll(): void }[] = [];

  private registerRequests<K, T>(owner: PendingRequests<K, T>): PendingRequests<K, T> {
    this.requestLifetimeOwners.push(owner);
    return owner;
  }

  private pendingStops = this.registerRequests(new PendingRequests<string, { modelId: string; mode: StopMode }>());
  private pendingLaunches = this.registerRequests(new PendingRequests<string, true>());
  private pendingResumes = this.registerRequests(new PendingRequests<string, { modelId: string }>());
  private pendingForgets = this.registerRequests(new PendingRequests<string, { modelId: string }>());
  // Key each pending wire batch by its nonce. The logical operation
  // retains the first nonce and full id list, while `modelIds` identifies
  // this batch, `next` holds unsent batches and `results` accumulates
  // completed batches.
  private pendingForgetMany = new Map<string, {
    modelIds: readonly string[]; timer: ReturnType<typeof setTimeout>;
    operation: { readonly nonce: string; readonly modelIds: readonly string[] };
    next: readonly (readonly string[])[];
    results: readonly { model_id: string; result: string }[];
  }>();
  /** Serialize removal operations so a header removal cannot insert its
   * first batch between a landing removal's batches. Each queued
   * operation still reports pending immediately. */
  private forgetManyQueue: Array<{
    readonly nonce: string; readonly modelIds: readonly string[];
    readonly batches: readonly (readonly string[])[];
  }> = [];
  private pendingNativeCancels = this.registerRequests(new PendingRequests<string, {
    modelId: string; nativeGeneration: number;
  }>());
  // Retain the request id to route a decision's answer to its own card
  // when several approval cards belong to one session.
  private pendingApprovals = this.registerRequests(new PendingRequests<string, { modelId: string; requestId: string }>());

  constructor(private readonly core: ConnCore) {}

  /** Settle only a locally pending stop nonce. Other devices' answers
   * and old replays must not clear this device's pending state or claim
   * its termination outcome. */
  noteStopAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    // Ignore unparseable acknowledgements because they cannot identify
    // a pending request to settle.
    if (!parsed.ok) return;
    const { nonce, result } = parsed.value;
    const entry = this.pendingStops.take(nonce);
    if (!entry) return;
    this.core.emit({
      kind: 'stop', modelId: entry.modelId, nonce, mode: entry.mode,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  /** Sign launch because it starts a process with directory write
   * authority. Cover path, creation flag, harness, name and coordinator
   * choice. Envelope fields are unsigned, so reading the harness there
   * would allow it to be changed outside the signed command. Phone
   * launches deliberately omit `can_spawn`: coordinator capability
   * does not grant ordinary delegation. */
  sendLaunch(
    path: string, create: boolean, harness: Harness, name: string, coordinator: boolean, on?: LaunchOn,
  ): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // Omit blank names so the server chooses the folder-based default.
    // An explicitly empty name would be refused.
    const named = name.trim();
    const body = signedBody(this.core.keys, {
      action: 'launch', path, create, harness, ...(named !== '' ? { name: named } : {}),
      // Sign provider and model choice too, since they determine what
      // the launched process runs.
      ...(on?.provider !== undefined ? { provider: on.provider } : {}),
      ...(on ? { harness_model: on.harnessModel } : {}),
      coordinator, nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.core.now(),
      type: 'launch', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireLaunch(nonce); }, this.core.launchAckTimeoutMs);
    this.pendingLaunches.arm(nonce, true, timer);
    this.core.emit({ kind: 'launch', nonce, state: 'pending' });
    return nonce;
  }

  noteLaunchAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, result, model_id } = parsed.value;
    if (this.pendingLaunches.take(nonce) === undefined) return;
    // Read optional free-text `reason` only for display, outside the
    // shared `parseAck` shape.
    const reason = (frame.body as { reason?: unknown } | undefined)?.reason;
    this.core.emit({
      kind: 'launch', nonce, state: 'acknowledged',
      result: result as 'started' | 'refused' | undefined,
      ...(model_id !== undefined ? { modelId: model_id } : {}),
      ...(typeof reason === 'string' ? { reason } : {}),
    });
  }

  /** Sign resume's resident id and optional first prompt because it
   * starts a process with directory write authority. Track pending and
   * unanswered outcomes as for launch, so a missing reply is visible. */
  sendResume(modelId: string, prompt?: string): string | null {
    // With no link nothing leaves the phone. Say so with a nonce of its own,
    // so this attempt has its own dismissal, and return null.
    if (!this.core.transport || !this.core.session) {
      this.core.emit({ kind: 'resume', modelId, nonce: hex(crypto.getRandomValues(new Uint8Array(8))), state: 'not-sent' });
      return null;
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.core.keys, {
      action: 'resume', model_id: modelId, prompt, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'resume', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    // Use the launch deadline for systemd and harness startup, rather
    // than Stop's shorter termination-confirmation deadline.
    const timer = setTimeout(() => { this.expireResume(nonce); }, this.core.launchAckTimeoutMs);
    this.pendingResumes.arm(nonce, { modelId }, timer);
    this.core.emit({ kind: 'resume', modelId, nonce, state: 'pending' });
    return nonce;
  }

  noteResumeAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, result } = parsed.value;
    const entry = this.pendingResumes.take(nonce);
    if (!entry) return;
    this.core.emit({
      kind: 'resume', modelId: entry.modelId, nonce,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  sendStop(modelId: string): string {
    const mode: StopMode = 'stop';
    // As for resume: with no link nothing leaves the phone. The nonce returned
    // is the local one that names the not-sent line; no timer is armed.
    if (!this.core.transport || !this.core.session) {
      const local = hex(crypto.getRandomValues(new Uint8Array(8)));
      this.core.emit({ kind: 'stop', modelId, nonce: local, mode, state: 'not-sent' });
      return local;
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // Sign mode so it cannot be escalated or downgraded in transit. The
    // app always requests stop, but the field remains required because
    // the CLI's interrupt mode shares this protocol.
    const body = signedBody(this.core.keys, {
      action: 'stop', model_id: modelId, mode, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'stop', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    // The control plane attempts an acknowledgement even for a failed stop
    // or capacity refusal. Report silence as unacknowledged: termination
    // remains unconfirmed, even if only the acknowledgement was lost.
    const timer = setTimeout(() => { this.expireStop(nonce); }, this.core.stopAckTimeoutMs);
    this.pendingStops.arm(nonce, { modelId, mode }, timer);
    this.core.emit({ kind: 'stop', modelId, nonce, mode, state: 'pending' });
    return nonce;
  }

  /** Sign action and resident id when removing a stopped registry entry
   * so neither can change in transit. Use Stop's pending and deadline
   * contract. The control plane attempts an acknowledgement even for failure
   * or capacity refusal, so silence leaves removal unconfirmed and must not
   * spin over a session the operator believes is already gone. */
  sendForget(modelId: string): string {
    if (!this.core.transport || !this.core.session) return '';
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.core.keys, {
      action: 'forget', model_id: modelId, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'forget', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireForget(nonce); }, this.core.stopAckTimeoutMs);
    this.pendingForgets.arm(nonce, { modelId }, timer);
    this.core.emit({ kind: 'forget', modelId, nonce, state: 'pending' });
    return nonce;
  }

  /** Send the next batch only after the previous answer. Callers order
   * children deepest first so parent removal follows children across
   * batch boundaries. Expose one logical pending event under the first
   * nonce, then aggregate results or report one unanswered outcome and
   * stop sending that operation's remaining batches. */
  sendForgetMany(modelIds: readonly string[]): string {
    if (!this.core.transport || !this.core.session) return '';
    const ids = [...new Set(modelIds)];
    if (ids.length === 0) return '';
    const batches: string[][] = [];
    for (let at = 0; at < ids.length; at += MAX_IDS_PER_REQUEST) {
      batches.push(ids.slice(at, at + MAX_IDS_PER_REQUEST));
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const operation = { nonce, modelIds: ids, batches };
    if (this.pendingForgetMany.size === 0 && this.forgetManyQueue.length === 0) {
      this.startForgetManyOperation(operation);
    } else {
      this.forgetManyQueue.push(operation);
    }
    this.core.emit({ kind: 'forget-many', modelIds: ids, nonce, state: 'pending' });
    return nonce;
  }

  private startForgetManyOperation(operation: {
    readonly nonce: string; readonly modelIds: readonly string[];
    readonly batches: readonly (readonly string[])[];
  }): void {
    const [first, ...next] = operation.batches;
    if (!first) return;
    this.sendForgetManyBatch(first, operation, next, [], operation.nonce);
  }

  private startNextForgetManyOperation(): void {
    if (this.pendingForgetMany.size !== 0) return;
    if (this.forgetManyQueue.length === 0) return;
    if (!this.core.transport || !this.core.session) {
      this.settleQueuedForgetManyUnacknowledged();
      return;
    }
    const next = this.forgetManyQueue[0]!;
    try {
      this.startForgetManyOperation(next);
      this.forgetManyQueue.shift();
    } catch {
      // This queued operation already emitted pending. Settle it through
      // an event instead of throwing from the preceding operation's
      // asynchronous timer callback.
      this.settleQueuedForgetManyUnacknowledged();
    }
  }

  private settleQueuedForgetManyUnacknowledged(): void {
    const queued = this.forgetManyQueue;
    this.forgetManyQueue = [];
    for (const operation of queued) {
      this.core.emit({ kind: 'forget-many', modelIds: operation.modelIds,
        nonce: operation.nonce, state: 'unacknowledged' });
    }
  }

  private sendForgetManyBatch(
    batch: readonly string[],
    operation: { readonly nonce: string; readonly modelIds: readonly string[] } | undefined,
    next: readonly (readonly string[])[],
    results: readonly { model_id: string; result: string }[],
    chosenNonce?: string,
  ): string {
    const nonce = chosenNonce ?? hex(crypto.getRandomValues(new Uint8Array(8)));
    const op = operation ?? { nonce, modelIds: [batch, ...next].flat() };
    const body = signedBody(this.core.keys, {
      action: 'forget_many', model_ids: batch, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: '', seq: 0, ts: this.core.now(),
      type: 'forget_many', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireForgetMany(nonce); }, this.core.stopAckTimeoutMs);
    this.pendingForgetMany.set(nonce, { modelIds: batch, timer, operation: op, next, results });
    return nonce;
  }

  /** Pending sends outlive the screen-specific removal outcome. Expose
   * that state so reopening a screen cannot send a duplicate signed
   * removal before the first settles and receive a misleading
   * `not-found` from the resulting race. */
  hasPendingForget(modelId: string): boolean {
    for (const [, p] of this.pendingForgets.entries()) if (p.modelId === modelId) return true;
    return false;
  }

  noteForgetAck(frame: Frame): void {
    const parsed = parseAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, result } = parsed.value;
    const entry = this.pendingForgets.take(nonce);
    if (!entry) return;
    this.core.emit({
      kind: 'forget', modelId: entry.modelId, nonce,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  /** Correlate before publishing the raw frame to app state. */
  noteForgetManyAck(frame: Frame): void {
    const parsed = parseForgetManyAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, results } = parsed.value;
    const r = correlate(this.pendingForgetMany, nonce);
    if (!r.entry) return;
    this.pendingForgetMany = r.pending as typeof this.pendingForgetMany;
    clearTimeout(r.entry.timer);
    const requested = new Set(r.entry.modelIds);
    const seen = new Set<string>();
    const ordered = results.filter((result) => {
      if (!requested.has(result.model_id) || seen.has(result.model_id)) return false;
      seen.add(result.model_id);
      return true;
    });
    const { operation, next } = r.entry;
    const gathered = [...r.entry.results, ...ordered];
    if (next.length > 0) {
      const [batch, ...rest] = next;
      this.sendForgetManyBatch(batch!, operation, rest, gathered);
      return;
    }
    this.core.emit({
      kind: 'forget-many', modelIds: operation.modelIds, nonce: operation.nonce,
      state: 'acknowledged', results: gathered,
    });
    this.startNextForgetManyOperation();
  }

  /** Cancel the exact native id and generation exposed by activity.
   * Suppress duplicate pending requests for that activation, while
   * allowing a new activation to be cancelled before an old one answers. */
  sendCancelNative(modelId: string, nativeGeneration: number): string | null {
    for (const [, pending] of this.pendingNativeCancels.entries()) {
      if (pending.modelId === modelId && pending.nativeGeneration === nativeGeneration) return null;
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.core.keys, {
      action: 'cancel_native', model_id: modelId, native_generation: nativeGeneration,
      nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'cancel_native', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireNativeCancel(nonce); }, this.core.stopAckTimeoutMs);
    this.pendingNativeCancels.arm(nonce, { modelId, nativeGeneration }, timer);
    this.core.emit({ kind: 'native-cancel', modelId, nativeGeneration, nonce, state: 'pending' });
    return nonce;
  }

  noteCancelNativeAck(frame: Frame): void {
    const parsed = parseCancelNativeAck(frame.body);
    if (!parsed.ok) return;
    const ack = parsed.value;
    const entry = this.pendingNativeCancels.take(ack.nonce, (pending) =>
      pending.modelId === ack.model_id && pending.nativeGeneration === ack.native_generation);
    if (!entry) return;
    this.core.emit({
      kind: 'native-cancel', modelId: entry.modelId,
      nativeGeneration: entry.nativeGeneration, nonce: ack.nonce,
      state: 'acknowledged', result: ack.result,
    });
  }

  /** Sign approval action so a payload signed for Stop cannot be reused
   * as `approval_response`. Track a deadline for a dropped reply, and
   * handle a matching generic refusal as an early unanswered outcome.
   * Send suggestions exactly as received. The control plane forwards
   * only offers equal to the original request's suggestions. Reshaping
   * a rule can produce an allow without the intended persistent rule. */
  sendApproval(modelId: string, requestId: string, decision: ApprovalDecision, targetKind?: 'write_grant'): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.core.keys, {
      action: 'approval_response',
      model_id: modelId,
      request_id: requestId,
      decision: decision.decision,
      ...(targetKind === 'write_grant' ? { target_kind: 'write_grant' } : {}),
      // Omit inapplicable fields: the server reads reply only for answer
      // and suggestion only for allow. Blank reply without a note yields
      // `invalid`, leaves the card pending and delivers nothing to the model.
      // Blank reply with a note is a valid rejection of all offered choices
      // in the operator's words. The view's Send control blocks empty answers.
      ...(decision.reply !== undefined ? { reply: decision.reply } : {}),
      // Keep note separate from reply through the adapters. Reply is split
      // at comma-space to match selected labels to questions. Splitting a
      // free-text note could create fragments equal to unrelated option labels.
      ...(decision.note !== undefined ? { note: decision.note } : {}),
      ...(decision.suggestion !== undefined ? { suggestion: decision.suggestion } : {}),
      nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'approval_response', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireApproval(nonce); }, this.core.approvalAckTimeoutMs);
    this.pendingApprovals.arm(nonce, { modelId, requestId }, timer);
    this.core.emit({ kind: 'approval', modelId, requestId, nonce, state: 'pending' });
    return nonce;
  }

  /** Approval acknowledgements require this device's decision nonce so
   * another phone answering the same card cannot settle this pending decision or remove its buttons. */
  noteApprovalAck(frame: Frame): void {
    const parsed = parseApprovalAck(frame.body);
    if (!parsed.ok) return;
    const { nonce, request_id, result } = parsed.value;
    // A different request id under the same nonce does not answer this
    // decision. Keep it pending for its deadline instead of attributing
    // the acknowledgement to the wrong card.
    const entry = this.pendingApprovals.take(nonce, (p) => p.requestId === request_id);
    if (!entry) return;
    this.core.emit({
      kind: 'approval', modelId: entry.modelId, requestId: entry.requestId, nonce,
      state: 'acknowledged', result: result ?? 'unknown',
    });
  }

  /** Return the nonce so `chat_ack` identifies this send. Chat is unsigned,
   * and the app owns its receipt deadline and message state through
   * `CHAT_RECEIPT_TIMEOUT_MS` in model/chat.ts. Do not retain transport
   * pending state here. Offline sends return null and are never queued
   * or automatically retried when the link returns. The app marks the
   * message not delivered. */
  sendChat(modelId: string, text: string, nativeGeneration?: number): string | null {
    if (!this.core.transport || !this.core.session) return null;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const frame: Frame = {
      v: PROTO_V, channel: `chat/${modelId}`, model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'chat', content_type: 'text/plain', body: {
        text, nonce,
        ...(nativeGeneration !== undefined ? { native_generation: nativeGeneration } : {}),
      },
    };
    this.core.txSend({ op: 'send_frame', frame });
    return nonce;
  }

  expireStop(nonce: string): boolean {
    const entry = this.pendingStops.take(nonce);
    if (!entry) return false;
    this.core.emit({ kind: 'stop', modelId: entry.modelId, nonce, mode: entry.mode, state: 'unacknowledged' });
    return true;
  }

  expireLaunch(nonce: string): boolean {
    if (this.pendingLaunches.take(nonce) === undefined) return false;
    this.core.emit({ kind: 'launch', nonce, state: 'unacknowledged' });
    return true;
  }

  expireResume(nonce: string): boolean {
    const entry = this.pendingResumes.take(nonce);
    if (!entry) return false;
    this.core.emit({ kind: 'resume', modelId: entry.modelId, nonce, state: 'unacknowledged' });
    return true;
  }

  expireForget(nonce: string): boolean {
    const entry = this.pendingForgets.take(nonce);
    if (!entry) return false;
    this.core.emit({ kind: 'forget', modelId: entry.modelId, nonce, state: 'unacknowledged' });
    return true;
  }

  expireForgetMany(nonce: string): boolean {
    const entry = this.pendingForgetMany.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingForgetMany.delete(nonce);
    this.core.emit({
      kind: 'forget-many', modelIds: entry.operation.modelIds, nonce: entry.operation.nonce,
      state: 'unacknowledged',
    });
    this.startNextForgetManyOperation();
    return true;
  }

  expireApproval(nonce: string): boolean {
    const entry = this.pendingApprovals.take(nonce);
    if (!entry) return false;
    this.core.emit({
      kind: 'approval', modelId: entry.modelId, requestId: entry.requestId, nonce, state: 'unacknowledged',
    });
    return true;
  }

  expireNativeCancel(nonce: string): boolean {
    const entry = this.pendingNativeCancels.take(nonce);
    if (!entry) return false;
    this.core.emit({
      kind: 'native-cancel', modelId: entry.modelId, nativeGeneration: entry.nativeGeneration, nonce,
      state: 'unacknowledged',
    });
    return true;
  }

  dispose(): void {
    for (const owner of this.requestLifetimeOwners) owner.cancelAll();
    for (const { timer } of this.pendingForgetMany.values()) clearTimeout(timer);
    this.pendingForgetMany.clear();
    this.forgetManyQueue = [];
  }
}
