/**
 * Frames the app tests build alike. A frame belongs here only when every
 * caller wants the same signature. One that numbers or times its frames
 * differently stays beside the tests that need it.
 */
import type { Frame } from '../../src/wire.js';

/** An activity map, as the control plane publishes it. */
export function modelsFrame(models: readonly object[]): Frame {
  return {
    v: 1, channel: 'control', seq: 1, ts: 1_700_000_000_000, type: 'models',
    content_type: 'application/json', body: { models },
  };
}
