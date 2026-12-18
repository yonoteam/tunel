import { PROTO_V, type Frame } from '../wire.js';
import { correlate, PendingRequests } from './conn-correlate.js';
import type { ConnCore } from './conn-core.js';
import type { FoundCursor, FoundCursorKind, WritePart } from './conn.js';
import { signedBody, hex } from '../identity.js';
import {
  parseListing, parseFileListing, parseFileWindow, parseFileWrite, parsePreviewReady, parsePreviewRefused,
  parseFoundTranscript, parseAppReady, parseAppRefused, parseLaunchModelsAnswer, parseRefused,
} from '../frame-body.js';
import type { LaunchRow } from '../views/types.js';
import { REFUSAL_REASONS, type RefusalReason } from '../model/trace-rows.js';
import type { FoundTranscript } from '../model/types.js';
import { WRITE_PART_FRAME_BYTES } from '../model/editor-limits.js';

/** The signed fields of one part of a save, before its timestamp. */
function writeFields(p: WritePart, nonce: string) {
  return {
    action: 'write_file',
    model_id: p.modelId, path: p.path, upload_id: p.uploadId,
    part: p.part, parts: p.parts, base_sha256: p.baseSha256, text: p.text,
    nonce,
  };
}

/** Stands in for a signature while a part is measured: an Ed25519
 * signature is 64 bytes, always 88 characters of base64, none escaped. */
const SIG_PLACEHOLDER = 'A'.repeat(88);

/** What identifies one part of a save while its answer is awaited. */
interface WritePartKey { modelId: string; path: string; uploadId: string; part: number }

const frameBytes = (frame: Frame): number => new TextEncoder().encode(JSON.stringify(frame)).length;

/** Reading, writing, previewing and opening files: browse, read, save,
 * preview, apps, found transcripts and launch models. */
export class ConnFiles {
  private readonly requestLifetimeOwners: { cancelAll(): void }[] = [];

  private registerRequests<K, T>(owner: PendingRequests<K, T>): PendingRequests<K, T> {
    this.requestLifetimeOwners.push(owner);
    return owner;
  }

  private pendingWrites = this.registerRequests(new PendingRequests<string, WritePartKey>());
  // Only the newest browse remains answerable because the screen shows
  // one folder. Drop older nonces so out-of-order listings cannot
  // repaint a folder the operator has left.
  private pendingBrowse = new Map<string, true>();
  // Keep one pending read and clear its deadline when a different
  // (model, path) supersedes it. Otherwise the old timer could report
  // an unanswered read over content already received for another file.
  // Same-file follow-ups use `queuedRead` instead of superseding.
  private pendingReads = new Map<string, { modelId: string; path: string; timer: ReturnType<typeof setTimeout> }>();
  // Queue only the newest window for the same (model, path). Intermediate
  // rail positions need not all be fetched. Release after the active
  // answer, but discard on its timeout so a failed read cannot immediately
  // start a new spinner over its error.
  private queuedRead: { modelId: string; path: string; offset?: number } | null = null;
  // Keep only the newest launch-model request answerable after a row
  // selection and clear its predecessor's deadline.
  private pendingLaunchModels = new Map<string, { timer: ReturnType<typeof setTimeout> }>();
  private pendingFound = new Map<string, { foundId: string; cursor: FoundCursorKind; timer: ReturnType<typeof setTimeout> }>();
  // A preview replaces the previous preview and its deadline. Otherwise
  // an old timeout could report failure over a newer successful preview.
  // Do not queue: a preview is a whole document, not successive windows.
  private pendingPreviews = new Map<string, { modelId: string; path: string; timer: ReturnType<typeof setTimeout> }>();
  // Only one app screen is visible. A reopen supersedes that screen's
  // previous pending open and deadline.
  private pendingApps = new Map<string, { modelId: string; path: string; timer: ReturnType<typeof setTimeout> }>();

  constructor(private readonly core: ConnCore) {}

  /** An empty path requests the server's browse root without assuming
   * its location. Correlate by nonce because worker filesystem reads can
   * finish out of tap order. Otherwise a previous folder's refusal can
   * appear on the new folder. Keep only the newest request so an
   * unanswered browse retains one timerless entry, rather than one per tap. */
  sendBrowse(path: string): void {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    this.pendingBrowse = new Map([[nonce, true]]);
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.core.now(),
      type: 'browse', content_type: 'application/json', body: { path, nonce },
    };
    this.core.txSend({ op: 'send_frame', frame });
  }

  /** Read paths relative to the resident's working directory, with empty
   * path naming the directory itself. Reads are unsigned because they
   * create no authority and the server takes the recipient device from
   * Noise, preventing delivery to a caller-chosen device.
   * The offset only selects a file position. The server resolves the path
   * and returns a listing or file window according to its actual type.
   * Folder rows and typed paths omit offset, files send zero, and rail
   * jumps send the chosen position. Do not probe with listing then retry
   * a file refusal: that costs two round trips and displays an error
   * for an ordinary path open. Absent offset and zero remain distinct.
   * Return a nonce for a sent read, or null for a queued same-file window.
   * The one-deep queue releases on answer and is discarded on timeout.
   * Use a different (model, path) to supersede instead of queueing. */
  sendRead(modelId: string, path: string, offset?: number): string | null {
    // Queue another window of the same (model, path) rather than replacing
    // the window still in flight. Compare both components: sessions often
    // share relative paths, and a new session must not queue behind an
    // unrelated session's read.
    for (const p of this.pendingReads.values()) {
      if (p.modelId === modelId && p.path === path) {
        this.queuedRead = { modelId, path, offset };
        return null;
      }
    }
    return this.emitRead(modelId, path, offset);
  }

  /** The `emitRead` method is the single send path for both direct reads
   * and queued windows released after an answer. */
  private emitRead(modelId: string, path: string, offset?: number): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // Clear the superseded read's deadline and queued follow-up when
    // opening another file. Both refer to the departed screen, and an old
    // timeout must not report failure over the new content.
    for (const p of this.pendingReads.values()) clearTimeout(p.timer);
    this.queuedRead = null;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'read', content_type: 'application/json',
      body: {
        model_id: modelId, path, nonce,
        ...(offset !== undefined ? { offset } : {}),
      },
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireRead(nonce); }, this.core.readAnswerTimeoutMs);
    this.pendingReads = new Map([[nonce, { modelId, path, timer }]]);
    return nonce;
  }

  /** The frame is built apart from sending so
   * `writeFits` measures exactly the shape `sendWritePart` sends. Unsigned,
   * it carries a placeholder of a signature's one length. */
  private buildWriteFrame(p: WritePart, nonce: string, signed: boolean): Frame {
    const body = signed
      ? signedBody(this.core.keys, { ...writeFields(p, nonce), issued_at: Date.now() })
      : { payload: JSON.stringify({ ...writeFields(p, nonce), issued_at: Date.now() }), sig: SIG_PLACEHOLDER };
    return {
      v: PROTO_V, channel: 'control', model_id: p.modelId, seq: 0, ts: this.core.now(),
      type: 'write_file', content_type: 'application/json', body,
    };
  }

  /** Whether the part's whole serialized signed frame is within
   * `WRITE_PART_FRAME_BYTES`. JSON escaping makes the text's share of a
   * frame vary, so the frame is measured rather than the text. It is
   * measured unsigned: signing every probe froze the phone on a large save. */
  writeFits(p: WritePart): boolean {
    return frameBytes(this.buildWriteFrame(p, hex(new Uint8Array(8)), false)) <= WRITE_PART_FRAME_BYTES;
  }

  /** Send one part of a save, signed. The caller sends the next part after
   * this one's `received`. Return the nonce that matches the answer.
   * Throw rather than send a frame over the limit, which the link would drop. */
  sendWritePart(p: WritePart): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const frame = this.buildWriteFrame(p, nonce, true);
    if (frameBytes(frame) > WRITE_PART_FRAME_BYTES) throw new Error('a save part is larger than one frame may be');
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireWrite(nonce); }, this.core.writeAnswerTimeoutMs);
    this.pendingWrites.arm(nonce, { modelId: p.modelId, path: p.path, uploadId: p.uploadId, part: p.part }, timer);
    return nonce;
  }

  /** Consume every direct `file_write` answer, matched or not, so none
   * enters the sequenced control log. A stale or unmatched answer is dropped
   * because its deadline already reported the part unanswered. */
  noteWriteAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'file_write') return false;
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce !== 'string') return true;
    const key = this.pendingWrites.take(nonce);
    if (!key) return true;
    const parsed = parseFileWrite(frame.body);
    if (!parsed.ok) {
      this.core.emit({ kind: 'error', message: `a save answer could not be read: ${parsed.reason}`, about: 'files' });
      // The answer settled the deadline, so report the part unanswered here
      // or a waiting save would never end.
      this.core.emit({ kind: 'write-unanswered', ...key });
      return true;
    }
    const b = parsed.value;
    this.core.emit({
      kind: 'file-write', ...key, outcome: b.outcome,
      ...('sha256' in b ? { sha256: b.sha256 } : {}),
      ...('reason' in b ? { reason: b.reason } : {}),
    });
    return true;
  }

  expireWrite(nonce: string): boolean {
    const key = this.pendingWrites.take(nonce);
    if (!key) return false;
    this.core.emit({ kind: 'write-unanswered', ...key });
    return true;
  }

  /** Return true for all direct read answers on control, including stale
   * or unmatched replies, so they cannot enter the sequenced control log.
   * Require nonce correlation. Unlike browse's legacy nonce-less replies,
   * read was introduced with nonce echoes. Applying an uncorrelated
   * answer would leave its actual timer running to report unanswered
   * after the content had already appeared. */
  noteReadAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control') return false;
    if (frame.type !== 'file_listing' && frame.type !== 'file_window') return false;
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce !== 'string') return true;
    const r = correlate(this.pendingReads, nonce);
    if (!r.entry) return true;
    this.pendingReads = r.pending as typeof this.pendingReads;
    clearTimeout(r.entry.timer);
    // Use the pending request's session so an absent or different reply id
    // cannot redirect the answer to another explorer.
    const modelId = r.entry.modelId;
    if (frame.type === 'file_listing') {
      const parsed = parseFileListing(frame.body);
      if (!parsed.ok) {
        // Report parse failure explicitly because this answer already cleared
        // the deadline and will receive no timeout outcome.
        this.core.emit({ kind: 'error', message: `a file listing could not be read: ${parsed.reason}`, about: 'files' });
        this.releaseQueuedRead();
        return true;
      }
      const b = parsed.value;
      this.core.emit({
        kind: 'file-listing', modelId, path: b.path, entries: b.entries,
        ...(b.truncated !== undefined ? { truncated: b.truncated } : {}),
        ...(b.error !== undefined ? { error: b.error } : {}),
      });
      this.releaseQueuedRead();
      return true;
    }
    const parsed = parseFileWindow(frame.body);
    if (!parsed.ok) {
      this.core.emit({ kind: 'error', message: `a file window could not be read: ${parsed.reason}`, about: 'files' });
      this.releaseQueuedRead();
      return true;
    }
    const b = parsed.value;
    this.core.emit({
      kind: 'file-window', modelId, path: b.path, requestedPath: r.entry.path,
      total: b.total, offset: b.offset, length: b.length, text: b.text,
      ...(b.first_line !== undefined ? { first_line: b.first_line } : {}),
      ...(b.refused !== undefined ? { refused: b.refused } : {}),
    });
    this.releaseQueuedRead();
    return true;
  }

  /** Found transcripts are unsigned file reads delivered only to this
   * device. Omit envelope model id because found ids contain `/`,
   * which envelope validation rejects. Return null offline. */
  askFoundTranscript(foundId: string, cursor: FoundCursor): string | null {
    if (!this.core.transport || !this.core.session) return null;
    for (const p of this.pendingFound.values()) clearTimeout(p.timer);
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const kind: FoundCursorKind = cursor === undefined ? 'tail' : 'before' in cursor ? 'before' : 'after';
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.core.now(),
      type: 'found_transcript', content_type: 'application/json',
      body: { model_id: foundId, nonce, ...(cursor ?? {}) },
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireFoundTranscript(nonce); }, this.core.foundTranscriptTimeoutMs);
    this.pendingFound = new Map([[nonce, { foundId, cursor: kind, timer }]]);
    return nonce;
  }

  /** Consume stale direct transcript replies as well as matched ones so
   * none enters the control log. A matched unreadable body settles as
   * `unreadable`, since its deadline has already been cleared. */
  noteFoundTranscript(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'found_transcript') return false;
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce !== 'string') return true;
    const r = correlate(this.pendingFound, nonce);
    if (!r.entry) return true;
    this.pendingFound = r.pending as typeof this.pendingFound;
    clearTimeout(r.entry.timer);
    const { foundId, cursor } = r.entry;
    const parsed = parseFoundTranscript(frame.body);
    const page: FoundTranscript = parsed.ok ? parsed.value
      : { model_id: foundId, records: [], from: 0, end: 0, size: 0, refused: 'unreadable', nonce };
    this.core.emit({ kind: 'found-transcript', foundId, nonce, cursor, page });
    return true;
  }

  /** Sign launch-model queries because a Codex probe can start a process
   * under operator credentials. Freshness and single use prevent replay.
   * Supersede the previous row's request. Return null offline. */
  askLaunchModels(row: LaunchRow): string | null {
    if (!this.core.transport || !this.core.session) return null;
    for (const p of this.pendingLaunchModels.values()) clearTimeout(p.timer);
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.core.keys, {
      action: 'launch_models', harness: row.harness,
      // Omit an absent provider because the server rejects blank or
      // unknown provider words.
      ...(row.provider !== undefined ? { provider: row.provider } : {}),
      nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', seq: 0, ts: this.core.now(),
      type: 'launch_models', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expireLaunchModels(nonce); }, this.core.launchModelsAnswerTimeoutMs);
    this.pendingLaunchModels = new Map([[nonce, { timer }]]);
    return nonce;
  }

  /** Consume unmatched direct model lists without publishing them to
   * control. Settle an unreadable matched answer as unreachable because
   * no usable list arrived. */
  noteLaunchModels(frame: Frame): boolean {
    if (frame.channel !== 'control' || frame.type !== 'launch_models_answer') return false;
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce !== 'string') return true;
    const r = correlate(this.pendingLaunchModels, nonce);
    if (!r.entry) return true;
    this.pendingLaunchModels = r.pending as typeof this.pendingLaunchModels;
    clearTimeout(r.entry.timer);
    const parsed = parseLaunchModelsAnswer(frame.body);
    this.core.emit({
      kind: 'launch-models', nonce,
      answer: parsed.ok ? parsed.value : { nonce, models: [], recent: [], unreachable: true },
    });
    return true;
  }

  /**
   * An older refusal without a nonce, or another request's nonce, cannot
   * settle this request and leaves its deadline active. */
  noteLaunchModelsRefusal(f: Frame): void {
    if (f.channel !== 'control' || f.type !== 'refused') return;
    const parsed = parseRefused(f.body);
    if (!parsed.ok || parsed.value.command !== 'launch_models') return;
    const nonce = parsed.value.nonce;
    if (nonce === undefined) return;
    const r = correlate(this.pendingLaunchModels, nonce);
    if (!r.entry) return;
    this.pendingLaunchModels = r.pending as typeof this.pendingLaunchModels;
    clearTimeout(r.entry.timer);
    this.core.emit({ kind: 'launch-models-refused', nonce, because: parsed.value.because });
  }

  /** Send the queued window after dispatching the active read's answer
   * so the screen receives results in request order. If the active read
   * timed out, its queue was discarded and there is nothing to release. */
  private releaseQueuedRead(): void {
    const queued = this.queuedRead;
    this.queuedRead = null;
    if (!queued) return;
    this.emitRead(queued.modelId, queued.path, queued.offset);
    // Release bypasses the `send-read` effect. Emit an event to restore
    // loading after the previous answer cleared it.
    this.core.emit({
      kind: 'read-queue-released', modelId: queued.modelId, path: queued.path,
      ...(queued.offset !== undefined ? { offset: queued.offset } : {}),
    });
  }

  /** Sign previews because their bearer URL grants file access without
   * a Noise session. Cover path, resident and action inside the signed
   * payload. Envelope `model_id` is only routing/logging data. The
   * payload action must match frame kind `preview`, preventing a payload
   * signed for another action from being repurposed.
   * Return the correlation nonce synchronously because signing and sends
   * are ordered synchronously, without a promise boundary. */
  sendPreview(modelId: string, path: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    // Clear the previous preview deadline before send so it cannot
    // report over a new preview. A successful send installs its own
    // deadline. If send throws, the old entry remains answerable.
    for (const p of this.pendingPreviews.values()) clearTimeout(p.timer);
    const body = signedBody(this.core.keys, {
      action: 'preview', model_id: modelId, path, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'preview', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    const timer = setTimeout(() => { this.expirePreview(nonce); }, this.core.previewAnswerTimeoutMs);
    this.pendingPreviews = new Map([[nonce, { modelId, path, timer }]]);
    return nonce;
  }

  /** Consume direct preview answers before sequence-based operations,
   * even if unusable. Check control channel as well as kind instead of
   * assuming server channel restrictions enforce every kind.
   * Leave malformed or non-PDF token answers pending so the screen
   * eventually receives `preview-unanswered`, rather than clearing the
   * request without displaying any outcome. Specific refusals end the
   * pending request with their cause; generic refusals retain the deadline's
   * outcome for compatibility. */
  notePreviewAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control') return false;
    if (frame.type === 'preview_refused') {
      const parsed = parsePreviewRefused(frame.body);
      if (!parsed.ok) return true;
      const r = correlate(this.pendingPreviews, parsed.value.nonce);
      if (!r.entry) return true;
      this.pendingPreviews = r.pending as typeof this.pendingPreviews;
      clearTimeout(r.entry.timer);
      this.core.emit({kind: 'preview-refused', modelId: r.entry.modelId,
        path: r.entry.path, reason: parsed.value.reason});
      return true;
    }
    if (frame.type !== 'preview_ready') return false;
    const parsed = parsePreviewReady(frame.body);
    if (!parsed.ok) return true; // Keep the deadline for an unusable preview answer.
    const { nonce, token, kind } = parsed.value;
    if (nonce === undefined) return true;
    const r = correlate(this.pendingPreviews, nonce);
    // Ignore superseded tokens because they open a file the operator
    // has left. They must not retire the current preview's deadline.
    if (!r.entry) return true;
    this.pendingPreviews = r.pending as typeof this.pendingPreviews;
    clearTimeout(r.entry.timer);
    // Use the pending request's session, as for file reads.
    this.core.emit({ kind: 'preview-ready', modelId: r.entry.modelId, token, previewKind: kind });
    return true;
  }

  /** Sign app opens because they start a process with folder write
   * authority. Supersede the previous open and use `appOpenTimeoutMs`
   * for a missing answer. Even offline, create a deadline and nonce
   * without sending or throwing, so the screen eventually receives
   * `app-unanswered` instead of waiting indefinitely. */
  sendOpenApp(modelId: string, path: string, screen: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    for (const p of this.pendingApps.values()) clearTimeout(p.timer);
    if (this.core.transport && this.core.session) {
      const body = signedBody(this.core.keys, {
        action: 'open_app', model_id: modelId, path, screen, nonce, issued_at: Date.now(),
      });
      const frame: Frame = {
        v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
        type: 'open_app', content_type: 'application/json', body,
      };
      this.core.txSend({ op: 'send_frame', frame });
    }
    const timer = setTimeout(() => { this.expireAppOpen(nonce); }, this.core.appOpenTimeoutMs);
    this.pendingApps = new Map([[nonce, { modelId, path, timer }]]);
    return nonce;
  }

  /** Cancel the departed screen's pending open and stop its app. Close
   * is unsigned because it removes only what this device's signed open
   * started, and expects no answer. Clear the deadline because its
   * screen is no longer available to report silence. */
  sendCloseApp(modelId: string, path: string, screen: string): void {
    for (const p of this.pendingApps.values()) clearTimeout(p.timer);
    this.pendingApps.clear();
    if (!this.core.transport || !this.core.session) return;
    const frame: Frame = {
      v: PROTO_V, channel: 'control', model_id: modelId, seq: 0, ts: this.core.now(),
      type: 'close_app', content_type: 'application/json', body: { model_id: modelId, path, screen },
    };
    this.core.txSend({ op: 'send_frame', frame });
  }

  /** Consume all direct app-ready/refused answers on control. Drop
   * superseded replies, and retain the deadline for unreadable replies
   * so a visible unanswered outcome still follows. */
  noteAppAnswer(frame: Frame): boolean {
    if (frame.channel !== 'control') return false;
    if (frame.type !== 'app_ready' && frame.type !== 'app_refused') return false;
    const parsed = frame.type === 'app_ready' ? parseAppReady(frame.body) : parseAppRefused(frame.body);
    if (!parsed.ok) return true;
    const nonce = parsed.value.nonce;
    if (nonce === undefined) return true;
    const r = correlate(this.pendingApps, nonce);
    if (!r.entry) return true;
    this.pendingApps = r.pending as typeof this.pendingApps;
    clearTimeout(r.entry.timer);
    const { modelId, path } = r.entry;
    if ('origin' in parsed.value) {
      const { name, origin, started, manifest } = parsed.value;
      this.core.emit({ kind: 'app-ready', modelId, path, nonce, name, origin, started, ...(manifest !== undefined ? { manifest } : {}) });
    } else {
      const { reason, detail } = parsed.value;
      this.core.emit({
        kind: 'app-refused', modelId, path, nonce, reason, ...(detail !== undefined ? { detail } : {}),
      });
    }
    return true;
  }

  /** A boundary refusal is a control record for an unknown session or
   * a `refused` mark in the resident trace. It carries no nonce. End the
   * sole outstanding open only for `open_app` and, for trace records, its
   * matching session. Leave the raw frame available for normal display. */
  noteAppBoundary(f: Frame): void {
    const first = this.pendingApps.entries().next();
    if (first.done) return;
    const [nonce, entry] = first.value;
    if (typeof f.body !== 'object' || f.body === null) return;
    const body = f.body as { type?: unknown; subtype?: unknown; command?: unknown; because?: unknown };
    const homeless = f.channel === 'control' && f.type === 'refused';
    const marked = f.channel === `trace/${entry.modelId}` && body.type === 'tunel' && body.subtype === 'refused';
    if (!homeless && !marked) return;
    if (body.command !== 'open_app') return;
    if (typeof body.because !== 'string' || !(REFUSAL_REASONS as readonly string[]).includes(body.because)) return;
    clearTimeout(entry.timer);
    this.pendingApps = new Map();
    this.core.emit({
      kind: 'app-refused-boundary', modelId: entry.modelId, path: entry.path, nonce,
      reason: body.because as RefusalReason,
    });
  }

  noteListing(frame: Frame): void {
    // Correlate before parsing so a malformed stale listing cannot
    // report an error over a different folder. The control channel carries
    // other devices' listings too. Ignore nonmatching nonces, but accept
    // nonce-less replies from servers predating browse correlation so
    // those clients do not display an empty browser. Server tests require
    // the nonce echo for current replies.
    const nonce = (frame.body as { nonce?: unknown } | undefined)?.nonce;
    if (typeof nonce === 'string') {
      const r = correlate(this.pendingBrowse, nonce);
      if (!r.entry) return;
      this.pendingBrowse = r.pending as typeof this.pendingBrowse;
    }
    const parsed = parseListing(frame.body);
    if (!parsed.ok) {
      // Reject the whole malformed listing. Defaulting wrong-typed entries
      // to an empty array previously passed invalid data to array consumers.
      this.core.emit({ kind: 'error', message: `a listing could not be read: ${parsed.reason}`, about: 'listing' });
      return;
    }
    const b = parsed.value;
    this.core.emit({
      kind: 'listing',
      path: b.path,
      parent: b.parent,
      entries: b.entries,
      ...(b.root !== undefined ? { root: b.root } : {}),
      ...(b.here_sessions !== undefined ? { here_sessions: b.here_sessions } : {}),
      ...(b.error !== undefined ? { error: b.error } : {}),
      ...(b.reason !== undefined ? { reason: b.reason } : {}),
    });
  }

  expireRead(nonce: string): boolean {
    const entry = this.pendingReads.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingReads.delete(nonce);
    // Discard the queued window on timeout. Sending it immediately
    // would restore a spinner over the just-reported read failure.
    this.queuedRead = null;
    this.core.emit({ kind: 'read-unanswered', modelId: entry.modelId, path: entry.path });
    return true;
  }

  expirePreview(nonce: string): boolean {
    const entry = this.pendingPreviews.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingPreviews.delete(nonce);
    this.core.emit({ kind: 'preview-unanswered', modelId: entry.modelId, path: entry.path });
    return true;
  }

  expireFoundTranscript(nonce: string): boolean {
    const entry = this.pendingFound.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingFound.delete(nonce);
    this.core.emit({ kind: 'found-transcript-unanswered', foundId: entry.foundId, nonce });
    return true;
  }

  expireLaunchModels(nonce: string): boolean {
    const entry = this.pendingLaunchModels.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingLaunchModels.delete(nonce);
    this.core.emit({ kind: 'launch-models-unanswered', nonce });
    return true;
  }

  expireAppOpen(nonce: string): boolean {
    const entry = this.pendingApps.get(nonce);
    if (!entry) return false;
    clearTimeout(entry.timer);
    this.pendingApps.delete(nonce);
    this.core.emit({ kind: 'app-unanswered', modelId: entry.modelId, path: entry.path, nonce });
    return true;
  }

  dispose(): void {
    for (const owner of this.requestLifetimeOwners) owner.cancelAll();
    for (const { timer } of this.pendingLaunchModels.values()) clearTimeout(timer);
    this.pendingLaunchModels.clear();
    for (const { timer } of this.pendingReads.values()) clearTimeout(timer);
    this.pendingReads.clear();
    for (const { timer } of this.pendingPreviews.values()) clearTimeout(timer);
    this.pendingPreviews.clear();
    for (const { timer } of this.pendingApps.values()) clearTimeout(timer);
    this.pendingApps.clear();
    for (const { timer } of this.pendingFound.values()) clearTimeout(timer);
    this.pendingFound.clear();
  }
}
