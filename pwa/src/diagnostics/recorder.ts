import { encodeClient, PROTO_V, type ClientMsg } from '../wire.js';
import {
  DIAG_PIECE_FRAME_BYTES, DIAG_SCHEMA, type DiagEvent, type DiagPiece,
} from './schema.js';

export const DIAG_PIECE_INTERVAL_MS = 5_000;
export const DIAG_PHONE_BUFFER_BYTES = 256 * 1024;
export const DIAG_RECORDING_MS = 30 * 60 * 1000;
/** How long a resume holds sends for its storage read: WebKit's IndexedDB can
 *  stall after the app returns, and an unbounded hold would shed pieces. */
export const DIAG_RESUME_READ_MS = 1_000;

export interface StoredDiagnostics {
  recording: string;
  until: number;
  nextSegment: number;
}

export interface RecorderDeps {
  now(): number;
  clock(): number;
  send(piece: DiagPiece): boolean;
  load(): Promise<StoredDiagnostics | null>;
  save(state: StoredDiagnostics | null): Promise<void>;
  later(ms: number, fn: () => void): () => void;
  randomHex32(): string;
  attach(recorder: Recorder): () => void;
}

export function diagnosticsMessage(piece: DiagPiece, ts: number): ClientMsg {
  return { op: 'send_frame', frame: {
    v: PROTO_V, channel: 'control', seq: 0, ts, type: 'diagnostics',
    content_type: 'application/json', body: piece,
  } };
}

type Chunk = { events: DiagEvent[]; bytes: number };
type Queued = Chunk & { piece: number };

const MAX_COUNTER = 0xffff_ffff;
const envelopeBytes = encodeClient(diagnosticsMessage({
  schema: DIAG_SCHEMA, recording: '0'.repeat(32), segment: MAX_COUNTER, piece: MAX_COUNTER,
  last: true, dropped: { events: MAX_COUNTER, pieces: MAX_COUNTER }, events: [],
}, Number.MAX_SAFE_INTEGER)).byteLength;

const plainAscii = /^[\x20-\x21\x23-\x5b\x5d-\x7f]*$/;
function stringBytes(value: string): number {
  if (plainAscii.test(value)) return value.length + 2;
  let bytes = 2;
  for (const character of value) {
    const code = character.codePointAt(0)!;
    if (code === 34 || code === 92 || code === 8 || code === 9 || code === 10 || code === 12 || code === 13) bytes += 2;
    else if (code < 32 || (code >= 0xd800 && code <= 0xdfff)) bytes += 6;
    else if (code < 0x80) bytes += 1;
    else if (code < 0x800) bytes += 2;
    else if (code < 0x10000) bytes += 3;
    else bytes += 4;
  }
  return bytes;
}

// Budget an event's JSON bytes without encoding a piece on an observed input
// or animation callback. Field names are plain ASCII. A layout sample's
// rectangles are arrays and its field is an object.
function valueBytes(value: unknown): number {
  if (typeof value === 'string') return stringBytes(value);
  if (typeof value === 'boolean') return value ? 4 : 5;
  if (typeof value === 'number') return Number.isFinite(value) ? String(value).length : 4;
  if (Array.isArray(value)) {
    let bytes = 1;
    for (const item of value) bytes += (item === undefined ? 4 : valueBytes(item)) + 1;
    return Math.max(2, bytes);
  }
  if (typeof value === 'object' && value !== null) {
    let bytes = 1;
    for (const [key, item] of Object.entries(value)) {
      if (item === undefined) continue;
      bytes += key.length + 4 + valueBytes(item);
    }
    return Math.max(2, bytes);
  }
  return 4;
}

function emptyChunk(): Chunk {
  return { events: [], bytes: envelopeBytes };
}

export class Recorder {
  private state: StoredDiagnostics | null = null;
  private segment = 0;
  private origin = 0;
  private nextPiece = 0;
  private pending = emptyChunk();
  private queue: Queued[] = [];
  private queuedBytes = 0;
  private dropped = { events: 0, pieces: 0 };
  private linked = false;
  private refused = false;
  private detach?: () => void;
  private cancelTick?: () => void;
  private cancelExpiry?: () => void;
  private listeners = new Set<() => void>();
  private persistence = Promise.resolve();
  /** The state the latest save wrote, or undefined if that save failed. */
  private confirmed?: StoredDiagnostics | null;
  /** Resumes still reading the store. While one is, for at most
   *  `DIAG_RESUME_READ_MS`, the tick and the flush hold their pieces: this
   *  copy may have been switched off elsewhere. */
  private resuming = 0;
  private choice = 0;
  private busy = 0;
  private readonly queuedPieceLimit: number;

  constructor(
    private readonly deps: RecorderDeps,
    private readonly pieceBytes = DIAG_PIECE_FRAME_BYTES,
    private readonly bufferBytes = DIAG_PHONE_BUFFER_BYTES,
  ) {
    // Size-triggered pieces can be partially full. Leave room for the
    // pending piece and its stop marker in the switch-off burst.
    this.queuedPieceLimit = Math.ceil(bufferBytes / pieceBytes);
  }

  get on(): boolean { return this.state !== null; }
  get sending(): boolean { return this.linked && !this.refused; }
  get busyMs(): number { return this.busy; }
  get bufferedBytes(): number {
    return this.queuedBytes + (this.pending.events.length > 0 ? this.pending.bytes : 0);
  }

  async boot(): Promise<void> {
    const choice = this.choice;
    const saved = await this.deps.load().catch(() => null);
    if (!saved || choice !== this.choice || this.on) return;
    if (saved.until <= this.deps.now()) {
      await this.persist(null);
      return;
    }
    await this.start(saved);
  }

  async setOn(on: boolean): Promise<void> {
    this.choice++;
    if (on === this.on) return;
    if (on) {
      await this.start({ recording: this.deps.randomHex32(), until: this.deps.now() + DIAG_RECORDING_MS, nextSegment: 0 });
    } else {
      this.measure(() => this.stop());
      await this.persistence;
    }
  }

  /** Back on screen. Another copy of the app on this device may have
   *  switched the recording off, or started a newer one, while this copy was
   *  away. Read the stored state again after this copy's own pending save;
   *  if it no longer holds this recording, stop without a final piece and
   *  without writing storage, which may hold the newer recording. When this
   *  copy's own save failed, the store never held its recording, so what it
   *  reads says nothing about another copy. Pieces are held until this is
   *  decided, so none goes out after another copy's final piece. A read
   *  that has not answered by `DIAG_RESUME_READ_MS` releases the hold, and
   *  the copy sends what it held. The decision still waits for the answer:
   *  a late one that no longer holds this recording stops the copy quietly,
   *  so only pieces sent after the deadline can follow another copy's final
   *  piece. */
  async resumed(): Promise<void> {
    this.measure(() => { this.expired(); });
    const { choice, state } = this;
    if (!state) return;
    this.resuming++;
    let released = false;
    let cancelDeadline = () => {};
    const release = () => {
      if (released) return;
      released = true;
      cancelDeadline();
      this.resuming--;
      this.measure(() => this.flush());
    };
    cancelDeadline = this.deps.later(DIAG_RESUME_READ_MS, release);
    try {
      await this.persistence;
      if (this.confirmed !== state) return;
      let saved: StoredDiagnostics | null;
      try { saved = await this.deps.load(); } catch { return; }
      if (choice !== this.choice || state !== this.state || saved?.recording === state.recording) return;
      this.measure(() => { try { this.reset(); } finally { this.changed(); } });
    } finally {
      release();
    }
  }

  record(event: DiagEvent): void {
    this.measure(() => {
      if (!this.state || this.deps.now() >= this.state.until) return;
      const timed = { ...event, t: Math.round(this.deps.clock() - this.origin) };
      const bytes = valueBytes(timed) + 1;
      if (envelopeBytes + bytes > Math.min(this.pieceBytes, this.bufferBytes)) {
        this.drop(1, 0);
        return;
      }
      if (this.pending.bytes + bytes > Math.min(this.pieceBytes, this.bufferBytes)) {
        this.seal();
        if (this.sending && this.queue.length === 1) this.armTick(0);
      }
      this.pending.events.push(timed);
      this.pending.bytes += bytes;
      while (this.bufferedBytes > this.bufferBytes || this.queue.length > this.queuedPieceLimit) {
        const oldest = this.shift()!;
        this.drop(oldest.events.length, 1);
      }
      // A hidden app may be closed before its next tick: send what it holds
      // now, unless a resume in progress holds it until the resume decides or
      // its deadline passes.
      if (timed.kind === 'lifecycle' && (timed.change === 'hidden' || timed.change === 'pagehide')) {
        this.seal();
        this.flush();
      }
    });
  }

  linkUp(): void {
    this.measure(() => {
      this.linked = true;
      this.refused = false;
      this.changed();
    });
  }

  linkDown(): void {
    this.measure(() => {
      this.linked = false;
      this.changed();
    });
  }

  refusedOnThisLink(): void {
    this.measure(() => {
      this.refused = true;
      this.changed();
    });
  }

  subscribe(cb: () => void): () => void {
    this.listeners.add(cb);
    return () => this.listeners.delete(cb);
  }

  dispose(): void {
    this.choice++;
    this.listeners.clear();
    this.measure(() => this.reset());
  }

  private async start(saved: StoredDiagnostics): Promise<void> {
    this.segment = saved.nextSegment;
    this.origin = this.deps.clock();
    this.state = { ...saved, nextSegment: saved.nextSegment + 1 };
    const persisted = this.persist(this.state);
    this.measure(() => {
      this.armExpiry();
      this.armTick();
      this.detach = this.deps.attach(this);
      this.changed();
    });
    await persisted;
  }

  private persist(state: StoredDiagnostics | null): Promise<void> {
    this.persistence = this.persistence
      .then(() => this.deps.save(state))
      .then(() => { this.confirmed = state; }, () => { this.confirmed = undefined; });
    return this.persistence;
  }

  private armExpiry(): void {
    if (!this.state) return;
    this.cancelExpiry = this.deps.later(Math.max(0, this.state.until - this.deps.now()), () => {
      this.measure(() => { if (!this.expired()) this.armExpiry(); });
    });
  }

  private armTick(ms = DIAG_PIECE_INTERVAL_MS): void {
    this.cancelTick?.();
    this.cancelTick = this.deps.later(ms, () => {
      this.measure(() => {
        if (!this.state || this.expired()) return;
        this.armTick();
        if (this.queue.length === 0) this.seal();
        this.flush();
      });
    });
  }

  private expired(): boolean {
    if (!this.state || this.deps.now() < this.state.until) return false;
    this.stop();
    return true;
  }

  private stop(): void {
    if (!this.state) return;
    this.seal();
    this.drain(1);
    if (this.queue.length <= 1) {
      this.send(this.queue[0] ?? { ...emptyChunk(), piece: this.nextPiece }, true);
    }
    void this.persist(null);
    try { this.reset(); } finally { this.changed(); }
  }

  /** Forget the recording and detach its sources, without sending or
   *  writing storage. */
  private reset(): void {
    this.cancelTick?.();
    this.cancelExpiry?.();
    this.state = null;
    this.queue = [];
    this.queuedBytes = 0;
    this.pending = emptyChunk();
    this.nextPiece = 0;
    this.dropped = { events: 0, pieces: 0 };
    const detach = this.detach;
    this.detach = undefined;
    detach?.();
  }

  /** Send sealed pieces in order while sends succeed, leaving `keep` behind.
   *  Everything queued can go out at once because the queue (at most
   *  `queuedPieceLimit` pieces, plus the pending piece) fits the server's
   *  admission burst, `ADMIT_BURST` in `crates/tunel-cp/src/daemon/diagnostics.rs`.
   *  Do not raise either alone. A `hidden` flush followed by a `pagehide`
   *  flush from a full queue already uses that whole burst, so no further
   *  flushing event may be added without raising both limits together. */
  private drain(keep = 0): void {
    while (this.queue.length > keep && this.send(this.queue[0])) this.shift();
  }

  /** The tick's and the flush's send: everything sealed, unless a resume is
   *  still deciding whether this copy keeps recording. */
  private flush(): void {
    if (this.resuming === 0) this.drain();
  }

  private seal(): void {
    if (this.pending.events.length === 0) return;
    this.queue.push({ ...this.pending, piece: this.nextPiece++ });
    this.queuedBytes += this.pending.bytes;
    this.pending = emptyChunk();
  }

  private shift(): Queued | undefined {
    const oldest = this.queue.shift();
    if (oldest) this.queuedBytes -= oldest.bytes;
    return oldest;
  }

  private drop(events: number, pieces: number): void {
    this.dropped.events = Math.min(MAX_COUNTER, this.dropped.events + events);
    this.dropped.pieces = Math.min(MAX_COUNTER, this.dropped.pieces + pieces);
  }

  private send(chunk: Queued | undefined, last = false): boolean {
    if (!chunk || !this.state || !this.sending) return false;
    try {
      const sent = this.deps.send({
        schema: DIAG_SCHEMA, recording: this.state.recording, segment: this.segment, piece: chunk.piece,
        ...(last ? { last } : {}), dropped: { ...this.dropped }, events: chunk.events,
      });
      if (sent) this.dropped = { events: 0, pieces: 0 };
      return sent;
    } catch { return false; }
  }

  private changed(): void {
    for (const listener of this.listeners) {
      try { listener(); } catch { /* Diagnostics observers do not own app actions. */ }
    }
  }

  private measure(fn: () => void): void {
    try {
      const start = this.deps.clock();
      try { fn(); } finally { this.busy += this.deps.clock() - start; }
    } catch { /* A diagnostics callback cannot interrupt the app. */ }
  }
}
