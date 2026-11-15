export class CryptoUnsupportedError extends Error {}

/** Throw if the browser lacks a primitive the secure client needs. */
export function assertCrypto(): void {
  if (typeof WebSocket === 'undefined') throw new CryptoUnsupportedError('WebSocket unavailable');
  if (typeof indexedDB === 'undefined') throw new CryptoUnsupportedError('IndexedDB unavailable');
  if (typeof crypto === 'undefined' || !crypto.getRandomValues) {
    throw new CryptoUnsupportedError('secure RNG unavailable');
  }
}
