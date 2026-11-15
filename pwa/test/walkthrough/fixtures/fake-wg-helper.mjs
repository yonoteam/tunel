#!/usr/bin/env node
// The fake WireGuard helper — a stand-in for the root-owned
// `tunel-wg-helper`, on the same footing `fake-updater.mjs` stands in for
// `tunel-updated`: a real unix socket, the real one-line-in-one-line-out
// protocol (`crates/tunel-wg-helper/src/lib.rs`'s `Request` and `Reply`), and
// a real journal of everything it was asked — but no root, no `wg`, no
// `/etc/wireguard`, and no interface anywhere near the machine's own.
//
//   --socket   Where it listens. `wg_helper_socket` in the stack's
//              `tunneld.toml`, and nothing else ever dials it.
//   --journal  A JSONL file it appends every request to, which is how
//              `Stack.helperRequests()` answers what the daemon actually
//              asked for. A story that only watched the screen could not tell
//              a peer removal that happened from one that was skipped.
//   --base     The address prefix this pretend interface holds peers for.
//
// **It touches nothing.** Every reply is composed from the request; there is
// no state, no file but the journal, and no command run. That is the whole
// safety property of this fixture: the real helper's job is to run `wg set`
// against a live interface as root, and a test fixture that could do any part
// of that would be one bad argument away from taking down the operator's own
// tunnel.
//
// What it answers, and why those two:
//
//   `ok`               for an ip under `--base`. Those are the addresses the
//                      daemon's own test knob (`test_tunnel_address_base`)
//                      hands out at enrolment, so this is every device that
//                      paired with this stack.
//   `unknown-address`  for anything else. Not an error and not a fixture
//                      failing to recognise something: it is what the real
//                      helper says when the live interface holds no peer for
//                      that address, and the control plane treats it as the
//                      peer step being already done. A story seeds a device
//                      with an address outside the base precisely to reach
//                      it.
//
// What is fake and named here rather than left to be discovered: **no
// signature is verified**. The real helper re-verifies the phone's signed
// payload against its own copy of the registry — the property that a
// compromised `tunneld` still cannot remove peers at will — and that
// verification is exercised by the helper crate's own tests, against its own
// code. Reimplementing it here would test this script.
import { createServer } from 'node:net';
import { appendFileSync, existsSync, unlinkSync } from 'node:fs';

function argVal(name) {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

const socketPath = argVal('--socket');
const journalPath = argVal('--journal');
const base = argVal('--base');
if (!socketPath || !journalPath || !base) {
  console.error('[fake-wg-helper] --socket, --journal and --base are all required');
  process.exit(1);
}
if (existsSync(socketPath)) unlinkSync(socketPath);

function log(...args) {
  // `console.log` on a file-backed stdout is unbuffered line writes on Linux —
  // the same assumption `server.ts`'s own log-line polling already rests on
  // for `fake-updater.mjs` and for the Rust daemons' `tracing` output into the
  // identical file.
  console.log('[fake-wg-helper]', ...args);
}

/** The reply to one request, by the one thing that decides it: whether this
 *  pretend interface holds a peer at that address. */
function replyTo(request) {
  if (typeof request.ip === 'string' && request.ip.startsWith(base)) {
    return { ok: true, peer_pub: `fake-peer-${request.ip}` };
  }
  return { ok: false, reason: 'unknown-address' };
}

const conns = new Set();
const server = createServer((sock) => {
  conns.add(sock);
  sock.on('close', () => conns.delete(sock));
  let buf = '';
  sock.on('data', (chunk) => {
    buf += chunk.toString();
    let nl;
    // One request per connection is what the daemon sends, but the framing is
    // newline-delimited and this reads it that way rather than assuming the
    // whole line arrived in one chunk.
    while ((nl = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, nl);
      buf = buf.slice(nl + 1);
      if (line.trim().length === 0) continue;
      let request;
      try {
        request = JSON.parse(line);
      } catch {
        // Recorded even though nothing readable can be said back to it: what
        // the daemon sent is the fact a story is asking about, and a line that
        // did not parse is the most interesting kind.
        appendFileSync(journalPath, JSON.stringify({ at: Date.now(), unreadable: line }) + '\n');
        sock.end(JSON.stringify({ ok: false, reason: 'conf-failed' }) + '\n');
        return;
      }
      appendFileSync(journalPath, JSON.stringify({ at: Date.now(), ...request }) + '\n');
      const reply = replyTo(request);
      log('asked about', request.device_id, 'at', request.ip, '->', reply.ok ? 'ok' : reply.reason);
      sock.end(JSON.stringify(reply) + '\n');
    }
  });
  sock.on('error', (err) => log('connection error', String(err)));
});

server.listen(socketPath, () => log('ready'));

/** Close the listener and every socket still open on it, then exit — the same
 *  shape `fake-updater.mjs` uses and for the same reason: exiting straight
 *  from the handler leaves a peer to learn about it as a reset on a socket
 *  nothing is expecting one on, which fails a run that had no failing
 *  assertion in it. The 500 ms fallback is `unref()`'d, so it cannot by itself
 *  keep this process alive. */
function closeThenExit() {
  server.close();
  for (const sock of conns) sock.destroy();
  setTimeout(() => process.exit(0), 500).unref();
}
process.on('SIGTERM', closeThenExit);
process.on('SIGINT', closeThenExit);
