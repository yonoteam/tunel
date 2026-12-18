import type { FoundCursor, FoundCursorKind } from '../connection/conn.js';
import type { FoundAnswer } from './found-follow.js';
import type { FoundTranscript } from './types.js';
import type { HistoryAsk, HistoryReply, HistorySource } from './history.js';

type Reply = HistoryReply<number, FoundTranscript>;
type Read = {
  ask: HistoryAsk<number>;
  finish(reply: Reply): void;
  nonce: string | null;
};

const unanswered = { kind: 'failed', reason: 'unanswered' } as const;

export class FoundHistorySource implements HistorySource<number, FoundTranscript> {
  private request: Read | null = null;
  private abandonedNonce: string | null = null;

  constructor(
    private readonly send: (kind: FoundCursorKind, cursor: FoundCursor) => string | null,
    private readonly pending: () => boolean,
  ) {}

  read(ask: HistoryAsk<number>, signal: AbortSignal): Promise<Reply> {
    if (signal.aborted || this.request) return Promise.resolve(unanswered);
    return new Promise((resolve) => {
      const finish = (reply: Reply) => {
        signal.removeEventListener('abort', abort);
        this.request = null;
        resolve(reply);
      };
      const abort = () => {
        this.abandonedNonce = this.request?.nonce ?? null;
        finish(unanswered);
      };
      this.request = { ask, finish, nonce: null };
      signal.addEventListener('abort', abort, { once: true });
      this.ready();
    });
  }

  ready(): void {
    const request = this.request;
    if (!request || request.nonce !== null || this.pending()) return;
    const { direction, at } = request.ask;
    const nonce = direction === 'older' ? this.send('before', { before: at }) : this.send('after', { after: at });
    if (nonce === null) request.finish(unanswered);
    else request.nonce = nonce;
  }

  answer(answer: FoundAnswer): boolean {
    if (answer.nonce === this.abandonedNonce) {
      this.abandonedNonce = null;
      this.ready();
      return true;
    }
    const request = this.request;
    if (!request || request.nonce !== answer.nonce) return false;
    const { ask, finish } = request;
    const { page } = answer;
    if (page.refused !== undefined) finish({ kind: 'failed', reason: 'refused' });
    else if (ask.direction === 'older' && page.end === ask.at && page.from < page.end) {
      finish(page.from === 0 ? { kind: 'edge', edge: 'floor', records: [page] }
        : { kind: 'page', next: page.from, records: [page] });
    } else if (ask.direction === 'newer' && page.from === ask.at && page.end >= page.from) {
      finish(page.end === page.from ? { kind: 'edge', edge: 'newest', records: [] }
        : { kind: 'page', next: page.end, records: [page] });
    } else finish({ kind: 'failed', reason: 'nonadvancing' });
    return true;
  }

  timeout(): boolean {
    if (this.abandonedNonce !== null) {
      this.abandonedNonce = null;
      this.ready();
      return true;
    }
    if (this.request?.nonce == null) return false;
    this.request.finish(unanswered);
    return true;
  }
}
