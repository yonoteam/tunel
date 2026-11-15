/** Which pending entry an ack answers, and whether it is still outstanding.
 *
 *  The nonce identifies one request. `accept`, when given, checks any extra
 *  identity the answer must match. Rejecting that check leaves the entry
 *  pending rather than retiring a request the answer did not settle. */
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

/** Owns injected deadlines and retires each accepted entry at most once. */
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
