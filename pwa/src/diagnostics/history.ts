import type { HistoryNote } from '../model/history-driver.js';
import type { HistoryPaint } from '../views/history-window.js';
import { DIAG, type DiagEvent, type HistoryEvent, type HistoryPhase } from './schema.js';

interface Sink {
  record(event: DiagEvent): void;
  paneNumber(node: HTMLElement): number;
  clock(): number;
  lastBatch: number;
}
const sinks = new WeakMap<Document, Sink>();

export function installHistoryDiagnostics(
  doc: Document, record: Sink['record'], paneNumber: Sink['paneNumber'], clock: Sink['clock'],
): () => void {
  const sink = { record, paneNumber, clock, lastBatch: 0 };
  sinks.set(doc, sink);
  return () => { if (sinks.get(doc) === sink) sinks.delete(doc); };
}

type Batch = {
  sink: Sink;
  doc: Document;
  origin: number;
  fields: Pick<HistoryEvent, 'pane_no' | 'batch' | 'at' | 'direction' | 'floor' | 'newest'>;
};

function report(batch: Batch | undefined, phase: HistoryPhase, fields: Partial<HistoryEvent> = {}) {
  if (!batch || sinks.get(batch.doc) !== batch.sink) return;
  try {
    batch.sink.record(DIAG.history({
      t: 0, ...batch.fields, phase,
      since_ask_ms: Math.round(batch.sink.clock() - batch.origin),
      ...fields,
    }));
  } catch { /* Diagnostics cannot interrupt dispatch or drawing. */ }
}

export class HistoryDiagnostics {
  private active?: Batch;
  private draw?: { batch: Batch; bounds: Pick<HistoryEvent, 'floor' | 'newest' | 'seq'> };

  constructor(private readonly tail: () => HTMLElement | null, private readonly at: string) {}

  note(note: HistoryNote): void {
    if (note.phase === 'asked') {
      this.active = undefined;
      const tail = this.tail();
      if (!tail) return;
      const doc = tail.ownerDocument;
      const sink = sinks.get(doc);
      if (!sink) return;
      this.active = {
        doc, sink, origin: sink.clock(), fields: {
          pane_no: sink.paneNumber(tail), batch: ++sink.lastBatch, at: this.at,
          direction: note.direction, floor: note.floor, newest: note.newest,
        },
      };
    }
    const active = this.active;
    report(active, note.phase, { floor: note.floor, newest: note.newest });
    if (note.phase === 'cancelled' || note.phase === 'failed') this.active = undefined;
  }

  reading(): ((phase: 'read-sent' | 'read-answered') => void) | undefined {
    const batch = this.active;
    return batch ? (phase) => report(batch, phase) : undefined;
  }

  committed(bounds: Pick<HistoryEvent, 'floor' | 'newest' | 'seq'>): void {
    if (this.active) this.draw = { batch: this.active, bounds };
    this.active = undefined;
  }

  painting(rows: number): ((paint: HistoryPaint) => void) | undefined {
    const tail = this.tail();
    if (!tail) return undefined;
    const sink = sinks.get(tail.ownerDocument);
    if (!sink) return undefined;
    return (paint) => {
      const committed = this.draw;
      this.draw = undefined;
      if (committed) {
        report(committed.batch, 'committed', {
          ...committed.bounds, rows_added: paint.added, rows_removed: paint.removed, correction: paint.correction ?? 0,
          ...(paint.anchorIndex === undefined ? {} : { part: paint.anchorIndex }),
        });
      } else {
        sink.record(DIAG.render({ t: 0, reason: 'frame', pane_no: sink.paneNumber(tail), at: this.at,
          rows, ...(paint.correction === undefined ? {} : { correction: paint.correction }) }));
      }
    };
  }
}
