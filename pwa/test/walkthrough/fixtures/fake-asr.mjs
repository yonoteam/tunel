#!/usr/bin/env node
// Deterministic peer for the real local ASR socket. It speaks the exact
// length-prefixed protocol used by proto::dictation and journals metadata only.
import net from 'node:net';
import { appendFileSync, existsSync, unlinkSync } from 'node:fs';

function arg(name) { const at = process.argv.indexOf(name); return at >= 0 ? process.argv[at + 1] : undefined; }
const socketPath = arg('--socket');
const controlPath = arg('--control');
const journalPath = arg('--journal');
const MODES = new Set(['ordinary', 'no-speech', 'busy', 'hung-final', 'held', 'ignore-cancel']);
let nextMode = arg('--mode') ?? 'ordinary';
if (!socketPath || !controlPath || !journalPath || !MODES.has(nextMode)) {
  console.error('[fake-asr] --socket, --control, --journal and a valid --mode are required');
  process.exit(2);
}
for (const path of [socketPath, controlPath]) if (existsSync(path)) unlinkSync(path);

const active = new Map();
const closed = new Map();
const acceptedSockets = new Set();
function journal(entry) { appendFileSync(journalPath, `${JSON.stringify({ at: Date.now(), ...entry })}\n`); }
function send(socket, header) {
  const envelope = Buffer.from(JSON.stringify({ header, body_len: 0 }));
  const prefix = Buffer.alloc(4); prefix.writeUInt32BE(envelope.length);
  socket.write(Buffer.concat([prefix, envelope]));
}
function exactKeys(value, names) {
  return value && typeof value === 'object'
    && Object.keys(value).sort().join(',') === [...names].sort().join(',');
}
function partial(session) {
  if (session.partialSent || session.closed) return false;
  session.partialSent = true;
  send(session.socket, { op: 'partial', ingress_id: session.ingress, revision: 1,
    text: 'x squared plus y squared', audio_through_ms: Math.floor(session.bytes / 32) });
  journal({ mode: session.mode, ingress_id: session.ingress, kind: 'partial-sent',
    sequence: session.nextSeq, bytes: session.bytes, active_count: active.size });
  return true;
}
function final(session, late = false) {
  if (session.closed || session.socket.destroyed || !session.socket.writable) return false;
  send(session.socket, { op: 'final', ingress_id: session.ingress,
    revision: session.partialSent ? 2 : 1, text: 'x squared plus y squared equals r squared' });
  journal({ mode: session.mode, ingress_id: session.ingress,
    kind: late ? 'late-sent' : 'final-sent', sequence: session.nextSeq, bytes: 0,
    active_count: active.size });
  return true;
}

function connection(socket) {
  acceptedSockets.add(socket);
  let buffered = Buffer.alloc(0);
  let session = null;
  const fail = () => {
    journal({ mode: session?.mode ?? nextMode, ingress_id: session?.ingress,
      kind: 'protocol-error', active_count: active.size });
    socket.destroy(new Error('malformed ASR command'));
  };
  const packet = (header, body) => {
    const op = header?.op;
    if (op === 'start') {
      if (session || body.length !== 0 || !exactKeys(header,
        ['op', 'ingress_id', 'audio_format', 'language', 'left_context', 'right_context', 'vocabulary'])
        || typeof header.ingress_id !== 'string' || header.ingress_id.length === 0
        || header.audio_format !== 'pcm_s16le_16khz_mono' || header.language !== 'en'
        || typeof header.left_context !== 'string' || typeof header.right_context !== 'string'
        || !Array.isArray(header.vocabulary)) return fail();
      // The control mode is consumed and snapshotted here. Later mode changes
      // choose another request and cannot rewrite this request's behavior.
      session = { socket, ingress: header.ingress_id, mode: nextMode, nextSeq: 0,
        bytes: 0, partialSent: false, finished: false, pendingFinal: false, closed: false };
      active.set(session.ingress, session);
      journal({ mode: session.mode, ingress_id: session.ingress, kind: 'start',
        sequence: null, bytes: 0, active_count: active.size });
      if (session.mode === 'busy') {
        send(socket, { op: 'failed', ingress_id: session.ingress, stage: 'admission', reason: 'busy' });
      }
      return;
    }
    if (!session || header?.ingress_id !== session.ingress) return fail();
    if (op === 'cancel') {
      if (!exactKeys(header, ['op', 'ingress_id']) || body.length !== 0) return fail();
      journal({ mode: session.mode, ingress_id: session.ingress, kind: 'cancel',
        sequence: null, bytes: 0, active_count: active.size });
      if (session.mode !== 'ignore-cancel') socket.end();
      return;
    }
    if (session.finished) return fail();
    if (op === 'append') {
      if (!exactKeys(header, ['op', 'ingress_id', 'chunk_seq'])
        || header.chunk_seq !== session.nextSeq || body.length === 0 || body.length % 2 !== 0) return fail();
      session.nextSeq += 1; session.bytes += body.length;
      journal({ mode: session.mode, ingress_id: session.ingress, kind: 'append',
        sequence: header.chunk_seq, bytes: body.length, active_count: active.size });
      if (!session.partialSent && session.bytes >= 16_000
        && !['busy', 'held'].includes(session.mode)) partial(session);
      return;
    }
    if (op === 'finish') {
      if (!exactKeys(header, ['op', 'ingress_id']) || body.length !== 0) return fail();
      session.finished = true;
      journal({ mode: session.mode, ingress_id: session.ingress, kind: 'finish',
        sequence: session.nextSeq, bytes: 0, active_count: active.size });
      if (session.mode === 'no-speech') {
        send(socket, { op: 'failed', ingress_id: session.ingress, stage: 'final', reason: 'no_speech' });
      } else if (session.mode === 'ordinary') {
        final(session);
      } else if (session.mode === 'held') {
        session.pendingFinal = true;
      }
      return;
    }
    fail();
  };
  socket.on('data', (chunk) => {
    buffered = Buffer.concat([buffered, chunk]);
    for (;;) {
      if (buffered.length < 4) return;
      const headerLen = buffered.readUInt32BE(0);
      if (headerLen === 0 || headerLen > 49_152) return fail();
      if (buffered.length < 4 + headerLen) return;
      let envelope;
      try { envelope = JSON.parse(buffered.subarray(4, 4 + headerLen).toString('utf8')); } catch { return fail(); }
      if (!exactKeys(envelope, ['header', 'body_len']) || !Number.isInteger(envelope.body_len)
        || envelope.body_len < 0 || envelope.body_len > 65_536) return fail();
      const end = 4 + headerLen + envelope.body_len;
      if (buffered.length < end) return;
      const body = buffered.subarray(4 + headerLen, end);
      buffered = buffered.subarray(end);
      packet(envelope.header, body);
      if (socket.destroyed) return;
    }
  });
  const close = () => {
    acceptedSockets.delete(socket);
    if (!session || session.closed) return;
    session.closed = true; active.delete(session.ingress); closed.set(session.ingress, session.mode);
    journal({ mode: session.mode, ingress_id: session.ingress, kind: 'closed',
      sequence: session.nextSeq, bytes: 0, active_count: active.size });
  };
  socket.on('close', close);
  socket.on('error', () => {});
}

function controlReply(socket, value) { socket.end(`${JSON.stringify(value)}\n`); }
function controlCommand(command, socket) {
  if (command.cmd === 'set-mode' && MODES.has(command.mode)) {
    nextMode = command.mode; return controlReply(socket, { ok: true });
  }
  if (command.cmd === 'state') {
    return controlReply(socket, { ok: true, next_mode: nextMode,
      active: [...active.values()].map((s) => ({ ingress_id: s.ingress, mode: s.mode, finished: s.finished })),
      closed: [...closed.keys()] });
  }
  const session = typeof command.ingress_id === 'string' ? active.get(command.ingress_id) : undefined;
  if (command.cmd === 'release' && session?.pendingFinal) {
    session.pendingFinal = false; return controlReply(socket, { ok: final(session) });
  }
  if (command.cmd === 'send-partial' && session) return controlReply(socket, { ok: partial(session) });
  if (command.cmd === 'send-late') {
    journal({ mode: session?.mode ?? closed.get(command.ingress_id) ?? nextMode, ingress_id: command.ingress_id,
      kind: session ? 'late-attempt' : 'late-rejected', active_count: active.size });
    return controlReply(socket, { ok: session ? final(session, true) : false, closed: closed.has(command.ingress_id) });
  }
  controlReply(socket, { ok: false });
}

const service = net.createServer(connection);
const control = net.createServer((socket) => {
  acceptedSockets.add(socket);
  let input = '';
  socket.on('data', (chunk) => {
    input += chunk.toString('utf8');
    const newline = input.indexOf('\n');
    if (newline < 0) return;
    let command;
    try { command = JSON.parse(input.slice(0, newline)); } catch { controlReply(socket, { ok: false }); return; }
    if (command.cmd === 'test-fragmented') {
      socket.write('{"ok":true,');
      setImmediate(() => socket.end('"fragmented":true}\n'));
      return;
    }
    if (command.cmd === 'test-refused') { controlReply(socket, { ok: false }); return; }
    if (command.cmd === 'test-eof') { socket.end(); return; }
    if (command.cmd === 'test-stall') return;
    controlCommand(command, socket);
  });
  socket.on('close', () => acceptedSockets.delete(socket));
  socket.on('error', () => {});
});

service.listen(socketPath, () => control.listen(controlPath, () => console.log('[fake-asr] ready')));
function close() {
  for (const socket of acceptedSockets) socket.destroy();
  service.close(); control.close();
  for (const path of [socketPath, controlPath]) if (existsSync(path)) unlinkSync(path);
}
process.on('SIGTERM', close);
process.on('SIGINT', close);
