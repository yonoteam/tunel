import type { DeviceKeys } from '../identity.js';
import type { encodeClient } from '../wire.js';
import type { ConnEvent } from './conn.js';

/** What a request family may reach in `Conn`. Every member is read at call
 * time, so a hook that replaces `txSend` or a deadline on the `Conn`
 * reaches the families too. */
export interface ConnCore {
  readonly keys: DeviceKeys;            // files, deploy, lifecycle (signedBody)
  readonly session: unknown;            // presence only: files, deploy, lifecycle
  readonly transport: unknown;          // presence only: files, deploy, lifecycle
  readonly readAnswerTimeoutMs: number;         // files
  readonly writeAnswerTimeoutMs: number;        // files
  readonly previewAnswerTimeoutMs: number;      // files
  readonly appOpenTimeoutMs: number;            // files
  readonly foundTranscriptTimeoutMs: number;    // files
  readonly launchModelsAnswerTimeoutMs: number; // files
  readonly approvalAckTimeoutMs: number;        // deploy (root), lifecycle (approvals)
  readonly launchAckTimeoutMs: number;          // lifecycle
  readonly stopAckTimeoutMs: number;            // lifecycle
  now(): number;
  txSend(msg: Parameters<typeof encodeClient>[0]): void;
  emit(e: ConnEvent): void;
}
