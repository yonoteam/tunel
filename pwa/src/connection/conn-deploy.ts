import { PROTO_V, type Frame } from '../wire.js';
import { correlate, PendingRequests } from './conn-correlate.js';
import type { ConnCore } from './conn-core.js';
import { signedBody, hex } from '../identity.js';
import { loadDeployKey } from '../store.js';
import { rootCommandOf, sameRootCommand, type RootCommand } from '../model/root.js';
import { unwrapDeployKey, deploySign, deployInnerString, rootInnerString } from '../deploy-identity.js';
import { parseDeployCard, parseDeployFingerprint, parseRootCard, parseRootResult } from '../frame-body.js';

/** Deploy cards, root commands and the deploy key: enrolment, the
 * fingerprint answer, deploy and root responses, and the deploy commit. */
export class ConnDeploy {
  private readonly declines = new PendingRequests<string, string>();
  // Keep only the newest enrolment nonce so an older fingerprint cannot
  // update a new attempt. This connection has no enrolment timer: the
  // app owns its deadline and the ceremony's empty/pending presentation.
  private pendingDeployEnrolls = new Map<string, true>();
  // Retain only the latest deploy card's request id, hash and serial.
  // Sign these received facts in `sendDeployResponse`, rather than trusting
  // a caller to reproduce them. A newer parsed card replaces the whole set.
  private currentDeployCard: { requestId: string; bundleSha256: string; serial: number } | null = null;
  // Retain the received root command and directory for signing. Do not
  // sign caller-modified arguments or the escaped display text.
  private currentRootCard: RootCommand | null = null;
  // Reject the currently recorded request id after conflicting card
  // contents. Neither version can be held or signed while that id is rejected.
  private distrustedRootId: string | null = null;
  // Keep one outstanding root response because a legacy refusal has no
  // nonce and there is at most one root card to answer.
  private pendingRootResponse: { requestId: string; nonce: string } | null = null;
  // Use `approvalAckTimeoutMs` for a pending root decline. An approved
  // command waits for its result without this deadline.
  private rootResponseTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(private readonly core: ConnCore) {}

  async sendDeployDecline(requestId: string): Promise<boolean> {
    if (!this.core.transport || !this.core.session) return false;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    this.declines.arm(nonce, requestId,
      setTimeout(() => this.expireDeployDecline(nonce), this.core.approvalAckTimeoutMs));
    try {
      this.core.txSend({ op: 'send_frame', frame: {
        v: PROTO_V, channel: 'update', seq: 0, ts: this.core.now(),
        type: 'deploy_decline', content_type: 'application/json', body: { request_id: requestId, nonce },
      } });
      return true;
    } catch {
      this.declines.cancel(nonce);
      return false;
    }
  }

  noteDeclineAnswer(frame: Frame): boolean {
    if (frame.channel !== 'update' || frame.type !== 'deploy_decline_answer') return false;
    const b = frame.body as { nonce?: unknown; request_id?: unknown; result?: unknown } | null;
    if (!b || typeof b.nonce !== 'string' || typeof b.request_id !== 'string'
      || (b.result !== 'cancelled' && b.result !== 'refused')) return true;
    const requestId = this.declines.take(b.nonce, id => id === b.request_id);
    if (requestId !== undefined) this.core.emit({ kind: 'deploy-decline-answer', requestId, result: b.result });
    return true;
  }

  expireDeployDecline(nonce: string): boolean {
    const requestId = this.declines.take(nonce);
    if (requestId === undefined) return false;
    this.core.emit({ kind: 'deploy-decline-answer', requestId, result: 'unanswered' });
    return true;
  }

  /** Send a deploy commit only when the model's `commitSaw` permits it.
   * This unsigned body names the request, while `tunneld` stamps the
   * authenticated device from the session. Return false without a link. */
  sendDeployCommit(requestId: string): boolean {
    if (!this.core.transport || !this.core.session) return false;
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.core.now(),
      type: 'deploy_commit', content_type: 'application/json', body: { request_id: requestId },
    };
    this.core.txSend({ op: 'send_frame', frame });
    return true;
  }

  /** Consume fingerprint replies on update before sequence operations.
   * They use sequence zero with no log position. Check channel and kind:
   * the server's update-channel restriction does not justify trusting a
   * control-plane-forgeable `deploy_fingerprint` on control or another
   * subscribed channel.
   * Require the enrolment nonce echo, which existed from this kind's
   * introduction in cardlink.rs. There is no legacy nonce-less server to
   * accept. Ignore unmatched fingerprints rather than updating whichever
   * enrolment is visible. */
  noteFingerprintAnswer(frame: Frame): boolean {
    if (frame.channel !== 'update' || frame.type !== 'deploy_fingerprint') return false;
    const parsed = parseDeployFingerprint(frame.body);
    if (!parsed.ok) return true;
    const r = correlate(this.pendingDeployEnrolls, parsed.value.nonce);
    if (!r.entry) return true;
    this.pendingDeployEnrolls = r.pending as typeof this.pendingDeployEnrolls;
    this.core.emit({ kind: 'deploy-fingerprint', fingerprint: parsed.value.fingerprint, nonce: parsed.value.nonce });
    return true;
  }

  /** The deploy-card parser keeps the latest parsed identity for signing
   * received hash and serial rather than caller-supplied values. */
  noteDeployCard(frame: Frame): void {
    const parsed = parseDeployCard(frame.body);
    if (!parsed.ok) return;
    this.currentDeployCard = {
      requestId: parsed.value.request_id, bundleSha256: parsed.value.bundle_sha256, serial: parsed.value.serial,
    };
  }

  /** The root-card parser retains a parsed root command and directory.
   * Conflicting contents under the current
   * request id invalidate both versions and reject that id, matching the
   * model's removal of the card from view. */
  noteRootCard(frame: Frame): void {
    const parsed = parseRootCard(frame.body);
    if (!parsed.ok) return;
    const card = rootCommandOf(parsed.value);
    if (card.request_id === this.distrustedRootId) return;
    const held = this.currentRootCard;
    if (held && held.request_id === card.request_id && !sameRootCommand(held, card)) {
      this.currentRootCard = null;
      this.distrustedRootId = card.request_id;
      return;
    }
    this.currentRootCard = card;
  }

  private holdsRootCommand(command: RootCommand): boolean {
    const held = this.currentRootCard;
    return held !== null && command.request_id !== this.distrustedRootId && sameRootCommand(held, command);
  }

  noteRootResult(frame: Frame): void {
    const parsed = parseRootResult(frame.body);
    if (!parsed.ok) return;
    if (this.pendingRootResponse?.requestId === parsed.value.request_id) this.settleRootResponse();
  }

  private settleRootResponse(): void {
    this.pendingRootResponse = null;
    if (this.rootResponseTimer !== null) clearTimeout(this.rootResponseTimer);
    this.rootResponseTimer = null;
  }

  noteDirectRootResult(frame: Frame): boolean {
    if (frame.channel !== 'update' || frame.type !== 'root_result' || frame.seq !== 0) return false;
    this.noteRootResult(frame);
    this.core.emit({ kind: 'frame', frame });
    return true;
  }

  /** A control-channel refusal naming `root_response` settles this
   * device's sole outstanding root response without a nonce echo. */
  noteRootRefusal(f: Frame): void {
    const pending = this.pendingRootResponse;
    if (!pending) return;
    if (f.channel !== 'control' || f.type !== 'refused') return;
    if (typeof f.body !== 'object' || f.body === null) return;
    if ((f.body as { command?: unknown }).command !== 'root_response') return;
    this.settleRootResponse();
    this.core.emit({ kind: 'root-not-sent', requestId: pending.requestId, nonce: pending.nonce });
  }

  /** Sign only the root-command snapshot displayed by the caller and
   * matching the held card. Approval unwraps the PIN-protected deploy
   * key and signs `rootInnerString` over request, argv and directory.
   * Check the card before and after the slow unwrap because it can change.
   * Decline requires neither PIN nor inner signature. Both responses
   * carry the enrolment-key outer signature.
   * Return the sent nonce, or null for changed card, missing key or failed
   * unwrap. The `answerRoot` method distinguishes those failures. */
  async sendRootResponse(
    command: RootCommand, decision: 'approve' | 'decline', pin?: string,
  ): Promise<string | null> {
    const sent = await this.answerRoot(command, decision, pin);
    return 'nonce' in sent ? sent.nonce : null;
  }

  /** Distinguish a changed card, missing deploy key and wrong PIN. Only
   * `wrong-pin` should be presented as a PIN failure. */
  async answerRoot(
    command: RootCommand, decision: 'approve' | 'decline', pin?: string,
  ): Promise<{ nonce: string } | { notSent: 'changed' | 'no-key' | 'wrong-pin' }> {
    if (!this.holdsRootCommand(command)) return { notSent: 'changed' };
    const requestId = command.request_id;
    let rootSig: string | undefined;
    if (decision === 'approve') {
      if (pin === undefined) return { notSent: 'wrong-pin' };
      const wrapped = await loadDeployKey();
      if (!wrapped) return { notSent: 'no-key' };
      const deployPriv = await unwrapDeployKey(wrapped, pin);
      if (!deployPriv) return { notSent: 'wrong-pin' };
      if (!this.holdsRootCommand(command)) return { notSent: 'changed' };
      rootSig = deploySign(deployPriv, rootInnerString(command.request_id, [...command.argv], command.cwd));
    }
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const body = signedBody(this.core.keys, {
      action: 'root_response',
      request_id: requestId,
      decision,
      ...(rootSig !== undefined ? { root_sig: rootSig } : {}),
      nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.core.now(),
      type: 'root_response', content_type: 'application/json', body,
    };
    this.settleRootResponse();
    this.pendingRootResponse = { requestId, nonce };
    // Time out declines only. Approval may have started a long command,
    // whose updater result must settle the card. Re-enabling it earlier
    // would allow another answer while that command is running.
    if (decision === 'decline') {
      this.rootResponseTimer = setTimeout(() => { this.expireRootResponse(nonce); }, this.core.approvalAckTimeoutMs);
    }
    this.core.txSend({ op: 'send_frame', frame });
    return { nonce };
  }

  /** Register the deploy public key with the updater under the ordinary
   * enrolment signature. The operator must still pin it at the desk
   * before inner deploy signatures are trusted. The `DeployEnroll`
   * action in crates/proto/src/action.rs uses the same signed boundary
   * as stop and launch. A new send supersedes the previous fingerprint
   * request. Return the nonce echoed by the fingerprint reply. */
  sendDeployEnroll(deployPub: string): string {
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    this.pendingDeployEnrolls = new Map([[nonce, true]]);
    const body = signedBody(this.core.keys, {
      action: 'deploy_enroll', deploy_pub: deployPub, nonce, issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.core.now(),
      type: 'deploy_enroll', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    return nonce;
  }

  /** Unwrap the PIN-protected deploy key and sign `deployInnerString`,
   * then sign the outer envelope with the enrolment key. These are
   * separate identities and signature layers, as described by
   * `proto::action::Deploy`.
   * Return null for no matching card, no stored key or failed PIN unwrap.
   * Those causes share a return value, so callers must use their displayed
   * card state when deciding how to present failure.
   * Capture request, hash and serial from the received `currentDeployCard`,
   * never caller values or a recomputed digest. That snapshot supplies
   * the values signed after unwrap. */
  async sendDeployResponse(requestId: string, pin: string): Promise<string | null> {
    const card = this.currentDeployCard;
    if (!card || card.requestId !== requestId) return null;
    const wrapped = await loadDeployKey();
    if (!wrapped) return null;
    const deployPriv = await unwrapDeployKey(wrapped, pin);
    if (!deployPriv) return null;
    const nonce = hex(crypto.getRandomValues(new Uint8Array(8)));
    const inner = deployInnerString(requestId, card.bundleSha256, card.serial);
    const deploySig = deploySign(deployPriv, inner);
    const body = signedBody(this.core.keys, {
      action: 'deploy',
      request_id: requestId,
      bundle_sha256: card.bundleSha256,
      serial: card.serial,
      deploy_sig: deploySig,
      nonce,
      issued_at: Date.now(),
    });
    const frame: Frame = {
      v: PROTO_V, channel: 'update', seq: 0, ts: this.core.now(),
      type: 'deploy_response', content_type: 'application/json', body,
    };
    this.core.txSend({ op: 'send_frame', frame });
    return nonce;
  }

  /** Only declines expire. Consume generic refusals for approvals but
   * keep waiting for the updater's result: a command may already be
   * running for minutes, and re-enabling answers would be unsafe. */
  expireRootResponse(nonce: string): boolean {
    const pending = this.pendingRootResponse;
    if (pending?.nonce !== nonce) return false;
    if (this.rootResponseTimer === null) return true;
    this.settleRootResponse();
    this.core.emit({ kind: 'root-unanswered', requestId: pending.requestId, nonce });
    return true;
  }

  /** The app owns enrolment deadlines. Report the matching attempt
   * here and let the app apply that unanswered outcome. */
  expireDeployEnroll(nonce: string): boolean {
    if (!this.pendingDeployEnrolls.has(nonce)) return false;
    this.pendingDeployEnrolls.delete(nonce);
    this.core.emit({ kind: 'deploy-enroll-unanswered', nonce });
    return true;
  }

  dispose(): void {
    this.declines.cancelAll();
    this.settleRootResponse();
    this.pendingDeployEnrolls.clear();
  }
}
