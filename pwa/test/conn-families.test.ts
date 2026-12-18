import { expect, it } from 'vitest';
import { Conn, type Transport } from '../src/connection/conn.js';
import { TraceCache } from '../src/cache.js';
import { generateDeviceKeys } from '../src/identity.js';
import { PendingRequests } from '../src/connection/conn-correlate.js';

// A request family is any property of the connection that keeps its own
// registry of request owners, so a family added later is checked without
// editing this test.
it('every family registers each of its PendingRequests exactly once', () => {
  const transport: Transport = { send: () => {}, onBinary: () => {}, onText: () => {}, onClose: () => {}, close: () => {} };
  const conn = new Conn({ keys: generateDeviceKeys(), cache: new TraceCache(8), connect: () => transport });
  const families = Object.values(conn as unknown as Record<string, unknown>).filter(
    (value): value is Record<string, unknown> => typeof value === 'object' && value !== null
      && Object.hasOwn(value, 'requestLifetimeOwners')
      && Array.isArray((value as Record<string, unknown>).requestLifetimeOwners),
  );
  expect(families.length).toBeGreaterThan(0);
  for (const family of families) {
    const owners = Object.values(family).filter((value) => value instanceof PendingRequests);
    const registry = family.requestLifetimeOwners as readonly PendingRequests<unknown, unknown>[];
    expect(owners.length).toBeGreaterThan(0);
    expect(registry).toHaveLength(owners.length);
    for (const owner of owners) expect(registry.filter((entry) => entry === owner)).toHaveLength(1);
  }
  conn.dispose();
});
