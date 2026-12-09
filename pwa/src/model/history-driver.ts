import {
  advanceHistory, historyEdge, historyStatus,
  type HistoryControl, type HistoryControlEvent, type HistoryDirection, type HistoryGeometry,
} from './history.js';

export interface HistoryNote {
  phase: 'asked' | 'cancelled' | 'edge' | 'failed';
  direction: HistoryDirection;
  floor: boolean;
  newest: boolean;
}

interface HistoryDriverDeps {
  changed(): void;
  read(direction: HistoryDirection): void;
  cancelRead(): void;
  later(ms: number, fn: () => void): () => void;
  observe?(note: HistoryNote): void;
}

export class HistoryDriver {
  private control: HistoryControl = { demand: null, floor: false, newest: true };
  private retry: (() => void) | null = null;

  constructor(private readonly deps: HistoryDriverDeps) {}

  get state(): Readonly<HistoryControl> { return this.control; }
  get status(): string | null { return historyStatus(this.control); }

  approach(geometry: HistoryGeometry, intent: HistoryDirection | null, reader: boolean, canRead = true): void {
    const asking = this.control.demand?.direction;
    if (reader && asking && intent && asking !== intent
      && historyEdge(geometry, intent, false) === intent
      && historyEdge(geometry, asking, false) !== asking) {
      this.dispatch({ kind: 'cancel' });
    }
    if (!canRead) return;
    const direction = historyEdge(geometry, intent, this.control.newest && intent !== 'newer');
    if (direction) this.dispatch({ kind: 'approach', direction, rearm: reader });
  }

  committed(floor: boolean, newest: boolean, edge?: 'floor' | 'newest'): void {
    const direction = this.control.demand?.direction;
    this.control = { demand: null, floor, newest };
    if (edge && direction) this.note('edge', direction);
  }

  stop(): void {
    const direction = this.control.demand?.direction;
    this.cancel();
    this.control = { ...this.control, demand: null };
    if (direction) this.note('cancelled', direction);
  }

  dispatch(event: HistoryControlEvent): void {
    const next = advanceHistory(this.control, event);
    if (next.state === this.control) return;
    const prior = this.control.demand;
    this.control = next.state;
    if (event.kind === 'failed' && prior) this.note('failed', prior.direction);
    for (const effect of next.effects) {
      if (effect.kind === 'cancel') {
        this.cancel();
        if (prior) this.note('cancelled', prior.direction);
      } else if (effect.kind === 'read') {
        this.note('asked', effect.direction);
        this.deps.read(effect.direction);
      }
      else {
        this.retry = this.deps.later(effect.delay, () => {
          this.retry = null;
          this.dispatch({ kind: 'retry-due' });
        });
      }
    }
    this.deps.changed();
  }

  private note(phase: HistoryNote['phase'], direction: HistoryDirection): void {
    try { this.deps.observe?.({ phase, direction, floor: this.control.floor, newest: this.control.newest }); }
    catch { /* Observing a transition cannot interfere with history. */ }
  }

  private cancel(): void {
    this.retry?.();
    this.retry = null;
    this.deps.cancelRead();
  }
}
