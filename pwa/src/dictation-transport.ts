import { MAX_PCM_BYTES } from './pcm.js';
export { MAX_PCM_BYTES } from './pcm.js';

export type DictationTransportFailure = 'cancelled' | 'ceiling' | 'http' | 'network' | 'state';
export type DictationTransportState = 'recording' | 'finalizing' | 'finished' | 'cancelled' | 'failed';

export class DictationTransportError extends Error {
  constructor(readonly code: DictationTransportFailure) {
    super(`dictation transport ${code}`);
    this.name = 'DictationTransportError';
  }
}

export interface DictationConn {
  sendDictateBegin(request: {
    modelId: string; requestId: string; leftContext: string; rightContext: string;
  }): string;
  retireDictation(modelId: string, requestId: string): void;
}

interface StorageStats {
  retainedBytes: number;
  retainedCapacityBytes: number;
  copiedBytes: number;
}
interface Options {
  modelId: string;
  requestId: string;
  conn: DictationConn;
  fetch?: (url: string, init: RequestInit) => Promise<Response>;
  /** Test observation only: byte counts, never PCM or capability contents. */
  observeStorage?: (stats: StorageStats) => void;
}

const CHUNK_BYTES = 16_000;
interface Page { bytes: Uint8Array; used: number; read: number }

/** Owns one capability upload. PCM enters fixed-size owned pages, while a
 * single promise chain ensures numbered bodies can never overtake each other. */
export class DictationTransport {
  private readonly fetcher: (url: string, init: RequestInit) => Promise<Response>;
  private token: string | null = null;
  private pages: Page[] = [];
  private pageAt = 0;
  private pendingBytes = 0;
  private retainedBytes = 0;
  private retainedCapacityBytes = 0;
  private copiedBytes = 0;
  private acceptedBytes = 0;
  private seq = 0;
  private chain: Promise<void> = Promise.resolve();
  private readyResolve!: (ready: boolean) => void;
  private readonly ready: Promise<boolean>;
  private state: DictationTransportState = 'recording';
  private begun = false;
  private aborter = new AbortController();
  private finishPromise: Promise<void> | null = null;
  private cancelPromise: Promise<void> | null = null;
  private deletePromise: Promise<void> | null = null;
  private failureCleanup: Promise<void> | null = null;
  private uploadError: DictationTransportError | null = null;

  constructor(private readonly options: Options) {
    this.fetcher = options.fetch ?? ((url, init) => fetch(url, init));
    this.ready = new Promise((resolve) => { this.readyResolve = resolve; });
    this.noteStorage();
  }

  begin(leftContext: string, rightContext: string): string {
    if (this.begun || this.state !== 'recording') throw new DictationTransportError('state');
    const nonce = this.options.conn.sendDictateBegin({
      modelId: this.options.modelId, requestId: this.options.requestId, leftContext, rightContext,
    });
    this.begun = true;
    return nonce;
  }

  acceptReady(token: string): void {
    if (!this.begun || (this.state !== 'recording' && this.state !== 'finalizing')
      || this.token !== null || token === '') return;
    this.token = token;
    this.readyResolve(true);
    this.queueFullChunks();
  }

  append(input: Uint8Array): void {
    if (!this.begun) throw new DictationTransportError('state');
    if (this.state === 'cancelled') return;
    if (this.state !== 'recording') throw new DictationTransportError('state');
    if (this.acceptedBytes + input.byteLength > MAX_PCM_BYTES) {
      const error = new DictationTransportError('ceiling');
      void this.recordFailure(error);
      throw error;
    }
    let at = 0;
    while (at < input.length) {
      let page = this.pages.length > this.pageAt ? this.pages[this.pages.length - 1] : undefined;
      if (!page || page.used === CHUNK_BYTES) {
        page = { bytes: new Uint8Array(CHUNK_BYTES), used: 0, read: 0 };
        this.pages.push(page);
        this.retainedCapacityBytes += page.bytes.buffer.byteLength;
      }
      const count = Math.min(input.length - at, CHUNK_BYTES - page.used);
      page.bytes.set(input.subarray(at, at + count), page.used);
      page.used += count;
      at += count;
    }
    this.pendingBytes += input.length;
    this.retainedBytes += input.length;
    this.acceptedBytes += input.length;
    this.copiedBytes += input.length;
    this.noteStorage();
    if (this.token) this.queueFullChunks();
  }

  finish(): Promise<void> {
    if (this.finishPromise) return this.finishPromise;
    if (!this.begun) return Promise.reject(new DictationTransportError('state'));
    if (this.state === 'cancelled') {
      this.finishPromise = Promise.reject(new DictationTransportError('cancelled'));
    } else if (this.state === 'failed') {
      this.finishPromise = (this.failureCleanup ?? Promise.resolve())
        .then(() => { throw this.uploadError ?? new DictationTransportError('network'); });
    } else if (this.state !== 'recording') {
      this.finishPromise = Promise.reject(new DictationTransportError('state'));
    } else {
      // Freeze accepted PCM before the first await. Every later append sees
      // `finalizing` and is refused.
      this.state = 'finalizing';
      this.finishPromise = this.runFinish();
    }
    void this.finishPromise.catch(() => {});
    return this.finishPromise;
  }

  /** Correlated ASR final/failure arrived. The server has already made the
   * capability terminal, so clearing it must not send DELETE. */
  settle(): void {
    this.state = 'finished';
    this.readyResolve(false);
    this.aborter.abort();
    this.dropPending();
    this.token = null;
    this.options.conn.retireDictation(this.options.modelId, this.options.requestId);
  }

  cancel(): Promise<void> {
    if (this.cancelPromise) return this.cancelPromise;
    if (this.state === 'failed') return this.failureCleanup ?? Promise.resolve();
    this.state = 'cancelled';
    this.readyResolve(false);
    this.aborter.abort();
    this.dropPending();
    this.options.conn.retireDictation(this.options.modelId, this.options.requestId);
    this.cancelPromise = this.deleteCapability();
    return this.cancelPromise;
  }

  private async runFinish(): Promise<void> {
    try {
      const becameReady = await this.ready;
      if (!becameReady || this.state === 'cancelled') throw new DictationTransportError('cancelled');
      if (!this.token) throw new DictationTransportError('state');
      this.queueFullChunks();
      if (this.pendingBytes > 0) this.enqueueChunk(this.take(this.pendingBytes));
      await this.chain;
      if (this.uploadError) throw this.uploadError;
      if (this.aborter.signal.aborted || !this.token) throw new DictationTransportError('cancelled');
      const response = await this.fetcher(
        `/dictation/${encodeURIComponent(this.token)}/finish/${this.seq}`,
        { method: 'POST', body: new ArrayBuffer(0), cache: 'no-store', signal: this.aborter.signal },
      );
      // An injected fetch, and some browser races, may resolve despite abort.
      // A terminal controller decision made while it was pending must win.
      if (this.state !== 'finalizing') throw new DictationTransportError('cancelled');
      if (response.status !== 204) throw new DictationTransportError('http');
      this.state = 'finished';
    } catch (cause) {
      const error = cause instanceof DictationTransportError
        ? cause : new DictationTransportError('network');
      if (this.state === 'cancelled' || this.state === 'finished') throw error;
      await this.recordFailure(error);
      throw error;
    }
  }

  private queueFullChunks(): void {
    while (this.pendingBytes >= CHUNK_BYTES) this.enqueueChunk(this.take(CHUNK_BYTES));
  }

  private take(length: number): Uint8Array {
    const first = this.pages[this.pageAt];
    if (!first || length !== first.used - first.read) throw new DictationTransportError('state');
    // Transfer the page's backing store to the request. A short final body is
    // an exact view, so it neither allocates a second tail nor exposes padding.
    const body = first.bytes.subarray(first.read, first.used);
    this.pages[this.pageAt++] = { bytes: new Uint8Array(0), used: 0, read: 0 };
    this.pendingBytes -= length;
    this.compactPages();
    this.noteStorage();
    return body;
  }

  private compactPages(): void {
    if (this.pageAt > 128 && this.pageAt * 2 >= this.pages.length) {
      this.pages = this.pages.slice(this.pageAt);
      this.pageAt = 0;
    }
  }

  private enqueueChunk(body: Uint8Array): void {
    const seq = this.seq++;
    const operation = this.chain.then(
      async () => {
        try {
          await this.sendChunk(seq, body);
        } finally {
          this.releaseChunk(body);
        }
      },
      (cause: unknown) => {
        this.releaseChunk(body);
        throw cause;
      },
    );
    this.chain = operation.catch(async (cause) => {
      const error = cause instanceof DictationTransportError
        ? cause : new DictationTransportError('network');
      if (this.state !== 'cancelled' && this.state !== 'finished') await this.recordFailure(error);
      throw error;
    });
    void this.chain.catch(() => {});
  }

  private async sendChunk(seq: number, body: Uint8Array): Promise<void> {
    if (this.state === 'cancelled' || this.state === 'failed' || !this.token) {
      throw this.uploadError ?? new DictationTransportError('cancelled');
    }
    const url = `/dictation/${encodeURIComponent(this.token)}/chunk/${seq}`;
    let response: Response;
    try {
      response = await this.fetcher(url, {
        method: 'POST', headers: { 'Content-Type': 'application/octet-stream' },
        body, cache: 'no-store', signal: this.aborter.signal,
      });
    } catch {
      if (this.aborter.signal.aborted) {
        throw new DictationTransportError('cancelled');
      }
      try {
        response = await this.fetcher(url, {
          method: 'POST', headers: { 'Content-Type': 'application/octet-stream' },
          body, cache: 'no-store', signal: this.aborter.signal,
        });
      } catch {
        throw new DictationTransportError('network');
      }
    }
    if (response.status !== 204) throw new DictationTransportError('http');
  }

  private releaseChunk(body: Uint8Array): void {
    this.retainedBytes -= body.byteLength;
    this.retainedCapacityBytes -= body.buffer.byteLength;
    this.noteStorage();
  }

  private recordFailure(error: DictationTransportError): Promise<void> {
    if (this.failureCleanup) return this.failureCleanup;
    this.uploadError = error;
    this.state = 'failed';
    this.readyResolve(false);
    this.aborter.abort();
    this.dropPending();
    this.options.conn.retireDictation(this.options.modelId, this.options.requestId);
    this.failureCleanup = this.deleteCapability();
    return this.failureCleanup;
  }

  private dropPending(): void {
    this.retainedBytes -= this.pendingBytes;
    for (let i = this.pageAt; i < this.pages.length; i += 1) {
      this.retainedCapacityBytes -= this.pages[i]!.bytes.buffer.byteLength;
    }
    this.pages = [];
    this.pageAt = 0;
    this.pendingBytes = 0;
    this.noteStorage();
  }

  private deleteCapability(): Promise<void> {
    if (this.deletePromise) return this.deletePromise;
    const token = this.token;
    this.token = null;
    if (!token) {
      this.deletePromise = Promise.resolve();
      return this.deletePromise;
    }
    this.deletePromise = new Promise<void>((resolve) => {
      const controller = new AbortController();
      const timer = setTimeout(() => { controller.abort(); resolve(); }, 2_000);
      this.fetcher(`/dictation/${encodeURIComponent(token)}`, {
        method: 'DELETE', cache: 'no-store', signal: controller.signal,
      }).then(() => resolve(), () => resolve()).finally(() => clearTimeout(timer));
    });
    return this.deletePromise;
  }

  private noteStorage(): void {
    this.options.observeStorage?.({
      retainedBytes: this.retainedBytes,
      retainedCapacityBytes: this.retainedCapacityBytes,
      copiedBytes: this.copiedBytes,
    });
  }
}
