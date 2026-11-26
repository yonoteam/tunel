/** The nonce identifies a pending request. An optional `accept` check
 * requires additional answer identity. A mismatch must leave the entry
 * pending because that answer did not settle the request. */
export function correlate<T>(
  pending: ReadonlyMap<string, T>,
  nonce: string,
  accept?: (entry: T) => boolean,
): { entry: T | undefined; pending: ReadonlyMap<string, T> } {
  const entry = pending.get(nonce);
  if (entry === undefined) return { entry: undefined, pending };
  if (accept && !accept(entry)) return { entry: undefined, pending };
  const next = new Map(pending);
  next.delete(nonce);
  return { entry, pending: next };
}

export interface PendingEntry<T> {
  readonly value: T;
  readonly timer: ReturnType<typeof setTimeout>;
}

/** Manage injected deadlines and retire each accepted request at most once. */
export class PendingRequests<K, T> {
  private readonly pending = new Map<K, PendingEntry<T>>();

  /** Duplicate keys leave the existing entry intact and cancel the rejected timer. */
  arm(key: K, value: T, timer: ReturnType<typeof setTimeout>): void {
    if (this.pending.has(key)) {
      clearTimeout(timer);
      throw new Error('pending request key already exists');
    }
    this.pending.set(key, { value, timer });
  }

  take(key: K, accept?: (value: T) => boolean): T | undefined {
    const entry = this.pending.get(key);
    if (entry === undefined || (accept && !accept(entry.value))) return undefined;
    this.pending.delete(key);
    clearTimeout(entry.timer);
    return entry.value;
  }

  cancel(key: K): T | undefined { return this.take(key); }

  cancelAll(): void {
    for (const { timer } of this.pending.values()) clearTimeout(timer);
    this.pending.clear();
  }

  has(key: K): boolean { return this.pending.has(key); }

  *entries(): IterableIterator<readonly [K, T]> {
    for (const [key, { value }] of this.pending) yield [key, value];
  }
}
