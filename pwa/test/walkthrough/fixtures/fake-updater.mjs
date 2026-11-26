#!/usr/bin/env node
// The fake updater — a stand-in for the root-owned `tunel-updated` daemon,
// on the same footing `fake-harness.sh` stands in for `claude`: real
// sockets, a real NDJSON wire (matching `crates/tunel-updated/src/card.rs`'s
// `UpdaterToTun`/`TunToUpdater`), and real ed25519 verification against
// whatever the phone actually signed — but no root, no quarantine
// filesystem, no tar bundles, and no desk `trust` ceremony.
//
// It binds two sockets:
//
//   --card-socket   The real `card.sock` protocol `tunneld`'s `cardlink.rs`
//                    dials. Everything on this socket matches the shape the
//                    Rust daemon produces and consumes.
//   --stage-socket  A TEST-ONLY control channel, not the real
//                    `stage.sock` a resident's `tunel-stage.sh` speaks
//                    (`crates/tunel-updated/src/stage.rs`'s tar-bundle
//                    wire). Nothing on the phone or in `tunneld` ever
//                    dials this — only the walkthrough's own `Stack`
//                    helpers do, to author a `DeployCard` without staging
//                    a real 24 MB tar bundle through `validate_bundle` for
//                    every story. One JSON line in, one JSON line out.
//
// What is real: the wire shapes on `card.sock`, the inner-signature
// reconstruction (`deployInnerString`, byte-for-byte against
// `proto::update::deploy_inner_string` and `pwa/src/deploy-identity.ts`),
// and the ed25519 verification itself (Node's own `crypto.verify`, not a
// hand-rolled check) — so a story asserting `outcome: "installed"` is
// asserting a signature that actually verified, not a fake that always says
// yes.
//
// What is fake, deliberately, and named here rather than left to be
// discovered: there is no desk `trust <fingerprint>` step. Every
// `deploy_enroll` this process sees is trusted immediately — the ceremony's
// ONE security property (the operator only proceeds from a fingerprint they
// were actually shown) is the phone side's job and is exactly what the
// `deploy-ceremony` story exercises; re-implementing an interactive desk CLI
// here would test this script's own stand-in for a human, not the product.
// There is also no `pinned_signers` persistence across a process restart —
// this script's whole state is one in-memory object, gone the moment it
// exits, matching the fact that nothing in these stories restarts it.
//
// The watchdog, as far as the stories need it and no further. A card staged
// with `watchdog: true` and a `candidate_build` is, once approved, held as
// `awaiting_commit` WITHOUT being published: the real updater publishes that
// state only after it has restarted both daemons, so the first connection
// that can carry it is the restarted `tunneld`'s redial — which is what a
// story's `restartTunnel()` produces here. Until that restart a story holds
// the gap between the approval and the first published word for as long as
// it likes, which is where the phone's own "Checking the new build…" is
// asserted. Every later word (`installed`,
// `rolled_back`, `rollback_failed`) is said only on command from the story,
// over the stage socket, because this process has no timer and installs
// nothing. Commits are recorded, and `confirm` publishes `installed` only
// for a request a commit has actually arrived for, as the real updater
// accepts a commit only while it is awaiting one. A failed rollback is a
// flag kept apart from the latest result and carried on every card and
// result published after it, until a confirmed install clears it.
import { createServer } from 'node:net';
import crypto from 'node:crypto';
import { unlinkSync, existsSync } from 'node:fs';

function argVal(name) {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

const cardSocketPath = argVal('--card-socket');
const stageSocketPath = argVal('--stage-socket');
if (!cardSocketPath || !stageSocketPath) {
  console.error('[fake-updater] --card-socket and --stage-socket are both required');
  process.exit(1);
}
for (const p of [cardSocketPath, stageSocketPath]) {
  if (existsSync(p)) unlinkSync(p);
}

function log(...args) {
  // Flushed synchronously enough for `server.ts`'s own log-line polling —
  // `console.log` on a file-backed stdout is unbuffered line writes on
  // Linux, the same assumption `cpLinkCount()` already rests on for the
  // Rust daemons' own `tracing` output into the identical file.
  console.log('[fake-updater]', ...args);
}

// ---------------------------------------------------------------------------
// The inner signature: `proto::update::DEPLOY_INNER_ACTION` and
// `deploy_inner_string`, reproduced byte-for-byte — see that Rust function's
// own doc comment on why the field order (alphabetical: action,
// bundle_sha256, request_id, serial) and the compact, no-whitespace
// formatting both have to match exactly for a verifier's own reconstruction
// to agree with what a signer actually signed.
const DEPLOY_INNER_ACTION = 'tunel.deploy.inner/1';
function deployInnerString(requestId, bundleSha256, serial) {
  return `{"action":"${DEPLOY_INNER_ACTION}","bundle_sha256":${JSON.stringify(bundleSha256)},"request_id":${JSON.stringify(requestId)},"serial":${serial}}`;
}

/** The eight-hex-character fingerprint the desk compares by eye —
 *  `crates/tunel-updated/src/store.rs`'s `fingerprint_of`: the first four
 *  bytes of SHA-256 over the key's own hex TEXT (not its decoded bytes). */
function fingerprintOf(deployPubHex) {
  const digest = crypto.createHash('sha256').update(Buffer.from(deployPubHex, 'utf8')).digest();
  return digest.subarray(0, 4).toString('hex');
}

/** Real ed25519 verification, via Node's own `crypto.verify` — not a
 *  hand-rolled check, and not the same code path the client (`pwa/src/
 *  deploy-identity.ts`, noble curves) or the real server
 *  (`crates/tunel-updated/src/verify.rs`, ed25519-dalek) use, which is the
 *  point: three independent implementations of the same primitive agreeing
 *  is a stronger claim than one codebase checking its own signature. Returns
 *  `false` for anything malformed rather than throwing — a hostile or simply
 *  wrong `deploy_pub`/`deploy_sig` is exactly the input this function has to
 *  survive. */
function verifyEd25519(pubHex, message, sigB64) {
  try {
    const pubBytes = Buffer.from(pubHex, 'hex');
    if (pubBytes.length !== 32) return false;
    const keyObj = crypto.createPublicKey({
      key: { kty: 'OKP', crv: 'Ed25519', x: pubBytes.toString('base64url') },
      format: 'jwk',
    });
    const sig = Buffer.from(sigB64, 'base64');
    if (sig.length !== 64) return false;
    return crypto.verify(null, Buffer.from(message, 'utf8'), keyObj, sig);
  } catch {
    return false;
  }
}

// ---------------------------------------------------------------------------
// State. One quarantine slot, exactly like the real `Store`'s own
// at-most-one-pending invariant (`crates/tunel-updated/src/store.rs`) —
// staging a second card while one is already pending replaces it, which is
// what a cancel-and-restage looks like on the real daemon too.
let pendingCard = null;
let lastResult = null;
let serialCounter = 0;
/** device_id -> deploy_pub hex. Trusted the instant an `Enroll` arrives —
 *  see the module comment above on why there is no desk step here. */
const trustedKeys = new Map();
const spentRequestIds = new Set();
/** request_id -> the build a watchdog install of it carries. Kept beside
 *  the card rather than on it: `candidate_build` is not a card field. */
const candidateBuilds = new Map();
/** Every `commit` tunneld forwarded, oldest first. */
const commits = [];
/** A failed rollback still outstanding; see the module comment. */
let rollbackFailureOutstanding = false;

// Root requests. One at a time, as the real updater holds them. A card the
// story stages is answered by the phone's `root_response`, verified here
// against `rootInnerString` rebuilt from THIS process's own copy of the
// card — the command and folder it offered — never from anything the phone
// sent back, the same rule the deploy verifier keeps. Nothing runs: an
// approval that verifies is answered `ran` with exit status 0.
//
// A card staged with `hold: true` answers as the current updater does: a
// verified approval publishes `running` at once, and `ran` only when the story
// sends `root_finish`. Without it the fixture answers as an updater from
// before `running` existed, straight to `ran`, so every other root story is
// the older updater's path, which the phone must still handle.
let pendingRoot = null;
/** Whether the pending card was staged with `hold`. Not a card field, so
 *  kept beside it, never on it (a replay would send it to tunneld). */
let pendingRootHold = false;
/** Whether the pending card was staged with `quiet`: a held approval that
 *  verifies publishes nothing until the story sends `root_start`, so a story
 *  can look at the phone between its answer going out and the updater's. */
let pendingRootQuiet = false;
/** A verified quiet approval whose `running` the story has not released. */
let quietRoot = null;
/** The request a held approval is running, until `root_finish`. */
let runningRoot = null;
let lastRootResult = null;
/** Every root answer that arrived, oldest first, with whether its signature
 *  verified over the card's own argv and cwd. */
const rootResponses = [];

/** `proto::update::root_inner_string`, rebuilt independently: the four keys
 *  in alphabetical order, as `serde_json` writes them. */
const ROOT_INNER_ACTION = 'tunel.root.inner/1';
function rootInnerString(requestId, argv, cwd) {
  return JSON.stringify({ action: ROOT_INNER_ACTION, argv, cwd, request_id: requestId });
}

function publishRootResult(result) {
  lastRootResult = result;
  broadcastCard({ op: 'root_result', ...result });
}

// ---------------------------------------------------------------------------
// card.sock — tunneld dials in and stays connected.
const cardConns = new Set();

function sendCardLine(sock, obj) {
  try {
    sock.write(JSON.stringify(obj) + '\n');
  } catch (err) {
    log('card.sock: write failed', String(err));
  }
}

function broadcastCard(obj) {
  for (const sock of cardConns) sendCardLine(sock, obj);
}

/** The card or result as published now: the outstanding-failure flag rides
 *  on whichever goes out, and is omitted when false, as the wire omits it. */
function withFlag(frame) {
  if (!rollbackFailureOutstanding) return frame;
  return frame.op === 'card'
    ? { ...frame, previous_rollback_failed: true }
    : { ...frame, outstanding_rollback_failure: true };
}

function currentStateFrame() {
  if (pendingCard) return withFlag({ op: 'card', ...pendingCard });
  if (lastResult) return withFlag({ op: 'result', ...lastResult });
  return null;
}

const cardServer = createServer((sock) => {
  cardConns.add(sock);
  log('connected to the updater'); // tunneld's own cardlink.rs logs the identical phrase from its side; this is this process's mirror of the same event, for a log-line reader that cannot see across the socket.
  const initial = currentStateFrame();
  if (initial) sendCardLine(sock, initial);
  // The real updater re-sends its root state on every card connection too,
  // but only a waiting card or a result that is still `running`: a finished
  // result is never sent again (`card.rs`, the root block of the connection
  // greeting). Sending it here would hide the very replays a story is after.
  // A waiting card, or else a running result, never both.
  if (pendingRoot) sendCardLine(sock, { op: 'root_card', ...pendingRoot });
  else if (lastRootResult && lastRootResult.outcome === 'running') sendCardLine(sock, { op: 'root_result', ...lastRootResult });

  let buf = '';
  sock.on('data', (chunk) => {
    buf += chunk.toString('utf8');
    let idx;
    while ((idx = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, idx);
      buf = buf.slice(idx + 1);
      if (line.trim().length === 0) continue;
      handleTunToUpdater(sock, line);
    }
  });
  sock.on('close', () => {
    cardConns.delete(sock);
    log('card link closed');
  });
  sock.on('error', (err) => log('card.sock connection error', String(err)));
});

function handleTunToUpdater(sock, line) {
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    log('card.sock: a line from tunneld did not parse as JSON; ignoring it:', line);
    return;
  }
  switch (msg.op) {
    case 'enroll': {
      const { device_id: deviceId, deploy_pub: deployPub, nonce } = msg;
      if (typeof deployPub !== 'string' || deployPub.length === 0) {
        log('enroll refused: empty deploy_pub');
        return;
      }
      trustedKeys.set(deviceId, deployPub);
      const fingerprint = fingerprintOf(deployPub);
      log('enroll trusted', deviceId, 'fingerprint', fingerprint);
      sendCardLine(sock, { op: 'fingerprint', device_id: deviceId, fingerprint, nonce });
      break;
    }
    case 'response': {
      const result = verifyAndConsume(msg.payload ?? {});
      lastResult = result;
      log('response ->', result.outcome, 'for', result.request_id, result.message);
      // Held, not published: see the module comment on why `awaiting_commit`
      // first reaches a phone through the restarted tunnel's redial.
      if (result.outcome !== 'awaiting_commit') broadcastCard(withFlag({ op: 'result', ...result }));
      break;
    }
    case 'root_response': {
      const payload = msg.payload ?? {};
      const requestId = typeof payload.request_id === 'string' ? payload.request_id : '';
      const decision = payload.decision;
      if (!pendingRoot || pendingRoot.request_id !== requestId) {
        rootResponses.push({ request_id: requestId, decision, verified: false, device_id: msg.device_id });
        publishRootResult({ request_id: requestId, outcome: 'refused', message: 'Not run: the request is no longer waiting.' });
        break;
      }
      if (decision === 'decline') {
        rootResponses.push({ request_id: requestId, decision, verified: false, device_id: msg.device_id });
        pendingRoot = null;
        publishRootResult({ request_id: requestId, outcome: 'declined', message: '' });
        break;
      }
      const inner = rootInnerString(pendingRoot.request_id, pendingRoot.argv, pendingRoot.cwd);
      const sig = typeof payload.root_sig === 'string' ? payload.root_sig : '';
      let verified = false;
      for (const pub of trustedKeys.values()) {
        if (verifyEd25519(pub, inner, sig)) { verified = true; break; }
      }
      rootResponses.push({ request_id: requestId, decision, verified, device_id: msg.device_id });
      log('root_response', decision, 'for', requestId, 'verified', verified);
      if (!verified) {
        publishRootResult({ request_id: requestId, outcome: 'refused', message: 'Not run: the approval could not be read.' });
        break;
      }
      const held = pendingRootHold;
      pendingRoot = null;
      if (held) {
        runningRoot = requestId;
        if (pendingRootQuiet) { quietRoot = requestId; break; }
        publishRootResult({ request_id: requestId, outcome: 'running', message: '' });
        break;
      }
      publishRootResult({ request_id: requestId, outcome: 'ran', exit_code: 0, message: '' });
      break;
    }
    case 'commit': {
      commits.push({ device_id: msg.device_id, request_id: msg.request_id, at: Date.now() });
      log('commit received for', msg.request_id, 'from', msg.device_id);
      break;
    }
    default:
      log('card.sock: unrecognised op', msg.op);
  }
}

/** Verifies a `deploy_response`'s inner signature against every trusted key
 *  and, if one matches, consumes the pending stage — one-shot, the same as
 *  `Store::consume_pending`. The three claimed values that go into the
 *  signed string are read from `pendingCard` (this process's OWN staging
 *  record), never from `payload` — the invariant `deploy_inner_string`'s own
 *  doc states is "the whole feature rests on": a verifier that reconstructs
 *  from what the device *sent* rather than from what was actually staged
 *  would let a forged request_id/bundle_sha256/serial ride a signature that
 *  never covered them. */
function verifyAndConsume(payload) {
  const requestId = typeof payload.request_id === 'string' ? payload.request_id : '';
  const claimedSerial = typeof payload.serial === 'number' ? payload.serial : 0;

  if (!pendingCard || pendingCard.request_id !== requestId) {
    return {
      request_id: requestId,
      serial: claimedSerial,
      outcome: 'refused',
      message: 'no pending stage matches this request_id',
    };
  }
  if (spentRequestIds.has(requestId)) {
    return { request_id: requestId, serial: pendingCard.serial, outcome: 'refused', message: 'already spent' };
  }
  if (Date.now() > pendingCard.expires_at) {
    return { request_id: requestId, serial: pendingCard.serial, outcome: 'refused', message: 'this card has expired' };
  }

  const inner = deployInnerString(pendingCard.request_id, pendingCard.bundle_sha256, pendingCard.serial);
  const sig = typeof payload.deploy_sig === 'string' ? payload.deploy_sig : '';
  let verified = false;
  for (const pub of trustedKeys.values()) {
    if (verifyEd25519(pub, inner, sig)) {
      verified = true;
      break;
    }
  }
  if (!verified) {
    return {
      request_id: requestId,
      serial: pendingCard.serial,
      outcome: 'refused',
      message: 'the inner signature did not verify against any trusted deploy key',
    };
  }

  spentRequestIds.add(requestId);
  const serial = pendingCard.serial;
  const watchdog = pendingCard.watchdog === true;
  pendingCard = null;
  const candidate = candidateBuilds.get(requestId);
  if (watchdog && candidate) {
    return { request_id: requestId, serial, outcome: 'awaiting_commit', message: '', candidate_build: candidate };
  }
  return { request_id: requestId, serial, outcome: 'installed', message: 'installed' };
}

// ---------------------------------------------------------------------------
// stage.sock — the walkthrough's own test-control channel. One connection,
// one JSON line in, one JSON line out, then the connection closes.
const stageConns = new Set();
const stageServer = createServer((sock) => {
  stageConns.add(sock);
  sock.on('close', () => stageConns.delete(sock));
  let buf = '';
  let answered = false;
  sock.on('data', (chunk) => {
    if (answered) return;
    buf += chunk.toString('utf8');
    const idx = buf.indexOf('\n');
    if (idx < 0) return;
    answered = true;
    const line = buf.slice(0, idx);
    handleStageCmd(sock, line);
  });
  sock.on('error', (err) => log('stage.sock connection error', String(err)));
});

function handleStageCmd(sock, line) {
  let msg;
  try {
    msg = JSON.parse(line);
  } catch {
    sock.end(JSON.stringify({ ok: false, error: 'not valid JSON' }) + '\n');
    return;
  }
  if (msg.cmd === 'stage') {
    const now = Date.now();
    serialCounter += 1;
    const requestId = typeof msg.request_id === 'string' && msg.request_id.length > 0
      ? msg.request_id
      : crypto.randomBytes(16).toString('hex');
    const bundleSha256 = typeof msg.bundle_sha256 === 'string' && msg.bundle_sha256.length > 0
      ? msg.bundle_sha256
      : crypto.randomBytes(32).toString('hex');
    const ttlMs = typeof msg.ttl_ms === 'number' ? msg.ttl_ms : 15 * 60 * 1000;
    const card = {
      request_id: requestId,
      bundle_sha256: bundleSha256,
      short_hash: bundleSha256.slice(0, 12),
      serial: serialCounter,
      targets: Array.isArray(msg.targets) && msg.targets.length > 0
        ? msg.targets
        : [{ name: 'tunneld', bytes: 4213000 }, { name: 'tunel-cp', bytes: 3117000 }],
      staged_at: now,
      expires_at: now + ttlMs,
      provenance: typeof msg.provenance === 'string' ? msg.provenance : 'fake-updater test fixture',
      ...(typeof msg.claimed_commit === 'string' ? { claimed_commit: msg.claimed_commit } : {}),
      ...(typeof msg.claimed_summary === 'string' ? { claimed_summary: msg.claimed_summary } : {}),
      ...(msg.watchdog === true ? { watchdog: true } : {}),
    };
    if (typeof msg.candidate_build === 'string') candidateBuilds.set(requestId, msg.candidate_build);
    pendingCard = card;
    spentRequestIds.delete(requestId);
    log('staged', requestId, 'serial', card.serial, 'ttl_ms', ttlMs);
    broadcastCard(withFlag({ op: 'card', ...card }));
    sock.end(JSON.stringify({ ok: true, request_id: requestId, serial: card.serial }) + '\n');
  } else if (msg.cmd === 'cancel') {
    // What the real updater does on a cancel: the stage is cleared and the
    // phones are told, in a `withdrawn` result, that the card is gone.
    if (!pendingCard || pendingCard.request_id !== msg.request_id) {
      sock.end(JSON.stringify({ ok: false, error: 'no pending stage matches this request_id' }) + '\n');
      return;
    }
    const gone = pendingCard;
    pendingCard = null;
    log('cancelled', gone.request_id);
    broadcastCard({ op: 'result', request_id: gone.request_id, serial: gone.serial, outcome: 'withdrawn', message: '' });
    sock.end(JSON.stringify({ ok: true }) + '\n');
  } else if (msg.cmd === 'root') {
    const now = Date.now();
    const requestId = typeof msg.request_id === 'string' && msg.request_id.length > 0
      ? msg.request_id
      : `rr-${crypto.randomBytes(8).toString('hex')}`;
    const ttlMs = typeof msg.ttl_ms === 'number' ? msg.ttl_ms : 15 * 60 * 1000;
    pendingRoot = {
      request_id: requestId,
      ...(typeof msg.model_id === 'string' ? { model_id: msg.model_id } : {}),
      argv: Array.isArray(msg.argv) ? msg.argv : ['true'],
      cwd: typeof msg.cwd === 'string' ? msg.cwd : '/',
      requested_at: now,
      expires_at: now + ttlMs,
    };
    pendingRootHold = msg.hold === true || msg.quiet === true;
    pendingRootQuiet = msg.quiet === true;
    log('root card', requestId);
    broadcastCard({ op: 'root_card', ...pendingRoot });
    sock.end(JSON.stringify({ ok: true, request_id: requestId }) + '\n');
  } else if (msg.cmd === 'root_withdraw') {
    if (!pendingRoot || pendingRoot.request_id !== msg.request_id) {
      sock.end(JSON.stringify({ ok: false, error: `no root request ${String(msg.request_id)} is waiting` }) + '\n');
      return;
    }
    pendingRoot = null;
    publishRootResult({ request_id: msg.request_id, outcome: 'withdrawn', message: '' });
    sock.end(JSON.stringify({ ok: true }) + '\n');
  } else if (msg.cmd === 'root_start') {
    if (quietRoot === null || quietRoot !== msg.request_id) {
      sock.end(JSON.stringify({ ok: false, error: `no quiet root approval ${String(msg.request_id)} is held` }) + '\n');
      return;
    }
    quietRoot = null;
    publishRootResult({ request_id: msg.request_id, outcome: 'running', message: '' });
    sock.end(JSON.stringify({ ok: true }) + '\n');
  } else if (msg.cmd === 'root_finish') {
    if (runningRoot === null || runningRoot !== msg.request_id) {
      sock.end(JSON.stringify({ ok: false, error: `no root command ${String(msg.request_id)} is running` }) + '\n');
      return;
    }
    runningRoot = null;
    const exitCode = typeof msg.exit_code === 'number' ? msg.exit_code : 0;
    publishRootResult({ request_id: msg.request_id, outcome: 'ran', exit_code: exitCode, message: '' });
    sock.end(JSON.stringify({ ok: true }) + '\n');
  } else if (msg.cmd === 'root_responses') {
    sock.end(JSON.stringify({ ok: true, responses: rootResponses }) + '\n');
  } else if (msg.cmd === 'cancel') {
    pendingCard = null;
    sock.end(JSON.stringify({ ok: true }) + '\n');
  } else if (msg.cmd === 'refuse') {
    // A refusal of a second approval of a request already installed, published
    // as the real updater does (`refusal_result`). Like the real one it is not
    // kept as state to replay to a later connection; `tunneld`'s ring keeps it.
    const result = {
      request_id: String(msg.request_id), serial: Number(msg.serial), outcome: 'refused',
      message: typeof msg.message === 'string' ? msg.message : '',
    };
    log('refuse ->', result.request_id);
    broadcastCard(withFlag({ op: 'result', ...result }));
    sock.end(JSON.stringify({ ok: true }) + '\n');
  } else if (msg.cmd === 'commits') {
    sock.end(JSON.stringify({ ok: true, commits }) + '\n');
  } else if (msg.cmd === 'confirm' || msg.cmd === 'roll_back' || msg.cmd === 'rollback_failed') {
    // The watchdog's three endings, said for the awaiting install named.
    if (!lastResult || lastResult.outcome !== 'awaiting_commit' || lastResult.request_id !== msg.request_id) {
      sock.end(JSON.stringify({ ok: false, error: `no install of ${String(msg.request_id)} is awaiting a commit` }) + '\n');
      return;
    }
    const base = { request_id: lastResult.request_id, serial: lastResult.serial, candidate_build: lastResult.candidate_build };
    if (msg.cmd === 'confirm') {
      if (!commits.some((c) => c.request_id === msg.request_id)) {
        sock.end(JSON.stringify({ ok: false, error: 'no commit has arrived for this request' }) + '\n');
        return;
      }
      rollbackFailureOutstanding = false;
      lastResult = { ...base, outcome: 'installed', message: 'installed' };
    } else if (msg.cmd === 'roll_back') {
      lastResult = {
        ...base, outcome: 'rolled_back', message: '',
        reason: typeof msg.reason === 'string' ? msg.reason : 'no_device_reached',
      };
    } else {
      // Raised before the result is published, as the real updater writes
      // the flag before it logs the failure.
      rollbackFailureOutstanding = true;
      lastResult = {
        ...base, outcome: 'rollback_failed',
        message: typeof msg.message === 'string' ? msg.message : '',
      };
    }
    log(msg.cmd, '->', lastResult.outcome, 'for', lastResult.request_id);
    broadcastCard(withFlag({ op: 'result', ...lastResult }));
    sock.end(JSON.stringify({ ok: true }) + '\n');
  } else {
    sock.end(JSON.stringify({ ok: false, error: `unrecognised cmd ${String(msg.cmd)}` }) + '\n');
  }
}

// ---------------------------------------------------------------------------
// Boot: both sockets bound before the single readiness line `server.ts`
// polls for, so a story can never race a stage or a card-link connection
// against a socket that has not been created on disk yet.
let readyCount = 0;
function maybeReady() {
  readyCount += 1;
  if (readyCount === 2) log('ready');
}
cardServer.listen(cardSocketPath, maybeReady);
stageServer.listen(stageSocketPath, maybeReady);

/** Close both listeners and every socket still open on them, then exit.
 *  Exiting straight from the handler leaves `tunneld`'s card link, and any
 *  stage connection a story has in flight, to learn about it as a reset on a
 *  socket nothing is expecting one on — which fails the run that killed this
 *  process even though every assertion in it passed. The 500 ms fallback is
 *  for the case where a `close()` callback never comes; it is `unref()`'d, so
 *  it cannot by itself keep this process alive. */
function closeThenExit() {
  cardServer.close();
  stageServer.close();
  for (const sock of [...cardConns, ...stageConns]) sock.destroy();
  setTimeout(() => process.exit(0), 500).unref();
}
process.on('SIGTERM', closeThenExit);
process.on('SIGINT', closeThenExit);
