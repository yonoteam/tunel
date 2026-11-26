export class CryptoUnsupportedError extends Error {}

export function assertCrypto(): void {
  if (typeof WebSocket === 'undefined') throw new CryptoUnsupportedError('WebSocket unavailable');
  if (typeof indexedDB === 'undefined') throw new CryptoUnsupportedError('IndexedDB unavailable');
  if (typeof crypto === 'undefined' || !crypto.getRandomValues) {
    throw new CryptoUnsupportedError('secure RNG unavailable');
  }
}
