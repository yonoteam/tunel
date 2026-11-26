/**
 * Share frames only when callers require the same sequence and timestamp.
 * Keep frames with different numbering or timing beside their tests.
 */
import type { Frame } from '../../src/wire.js';

export function modelsFrame(models: readonly object[]): Frame {
  return {
    v: 1, channel: 'control', seq: 1, ts: 1_700_000_000_000, type: 'models',
    content_type: 'application/json', body: { models },
  };
}
