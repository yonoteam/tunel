import type { Conn } from '../connection/conn.js';
import type { Frame } from '../wire.js';
import { HISTORY_RANGE_RECORDS, type HistoryAsk, type HistoryReply, type HistorySource } from './history.js';

type Reply = HistoryReply<number, Frame>;
type Bounds = { floor: number; newest: number };

const unanswered = { kind: 'failed', reason: 'unanswered' } as const;
const nonadvancing = { kind: 'failed', reason: 'nonadvancing' } as const;

/** The older cursor excludes the oldest held sequence. The newer cursor
 * includes the first sequence still owed. Bounds come from the store. */
export class ResidentHistorySource implements HistorySource<number, Frame> {
  constructor(
    private readonly conn: Pick<Conn, 'readHistoryPage'>,
    private readonly channel: string,
    private readonly bounds: () => Bounds | undefined,
    private readonly liveFrames: () => readonly Frame[] = () => [],
  ) {}

  async read({ direction, at }: HistoryAsk<number>, signal: AbortSignal): Promise<Reply> {
    const bounds = this.bounds();
    if (!bounds || signal.aborted) return unanswered;
    const { floor, newest } = bounds;
    const older = direction === 'older';
    const from = older ? Math.max(floor, at - HISTORY_RANGE_RECORDS) : at;
    let to = older ? at : Math.min(newest + 1, at + HISTORY_RANGE_RECORDS);
    if (older && at <= floor) return { kind: 'edge', edge: 'floor', records: [] };
    if (!older && at > newest) return { kind: 'edge', edge: 'newest', records: [] };

    if (!older) {
      const held = this.liveFrames().filter((frame) => frame.seq >= at && frame.seq < to);
      const firstHeld = held[0];
      if (firstHeld?.seq === at) {
        let count = 1;
        while (count < held.length && held[count]!.seq === at + count) count++;
        const records = held.slice(0, count);
        const next = at + count;
        return next === newest + 1 ? { kind: 'edge', edge: 'newest', records }
          : { kind: 'page', next, records };
      }
      if (firstHeld) to = firstHeld.seq;
      if (at < floor) return { kind: 'page', next: Math.min(floor, to), records: [] };
    }

    const records: Frame[] = [];
    let seq = from;
    let part = 0;
    while (seq < to) {
      const page = await this.conn.readHistoryPage(this.channel, seq, to, part, signal);
      if (page.kind !== 'page') return page.kind === 'nonadvancing' ? nonadvancing : unanswered;
      if (!page.last) {
        if (part > 0) return nonadvancing;
        if (!older && page.correlated && to <= newest) {
          return { kind: 'page', next: to, records };
        }
        if (older && seq === floor && records.length === 0) {
          return page.correlated ? { kind: 'edge', edge: 'floor', records } : nonadvancing;
        }
        break;
      }
      const last = page.last;
      if (part > 0 && !page.frames.some((frame) => frame.seq === seq) && last.seq !== seq) return nonadvancing;
      records.push(...page.frames);
      const nextPart = (last.part ?? 0) + 1;
      if (nextPart < (last.parts ?? 1)) {
        if (last.seq === seq && nextPart <= part) return nonadvancing;
        seq = last.seq;
        part = nextPart;
      } else {
        seq = last.seq + 1;
        part = 0;
      }
    }

    if (!older) {
      if (seq < to) return nonadvancing;
      return to === newest + 1 ? { kind: 'edge', edge: 'newest', records }
        : { kind: 'page', next: to, records };
    }

    const first = records[0]?.seq;
    if (first === floor) return { kind: 'edge', edge: 'floor', records };
    if (first !== undefined && from > floor) return { kind: 'page', next: from, records };

    const before = first ?? at;
    const proof = await this.conn.readHistoryPage(this.channel, floor, before, 0, signal);
    if (proof.kind !== 'page') return proof.kind === 'nonadvancing' ? nonadvancing : unanswered;
    if (!proof.last && proof.correlated) return { kind: 'edge', edge: 'floor', records };
    if (from > floor && proof.last) return { kind: 'page', next: from, records };
    return nonadvancing;
  }
}
