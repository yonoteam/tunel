#!/usr/bin/env node
// The fake Ollama: a stand-in for the Ollama daemon on this computer, answering
// the four requests tunel makes of it (`crates/tunel-cp/src/ollama.rs`).
//
//   GET  /api/tags      the models, in the order given, shaped like a
//                       capture of 9 November 2026. A name ending `:cloud` or `-cloud`
//                       carries a `remote_host`, as the real listing does.
//   POST /api/show      `{"model_info":{"fake.context_length":N}}`
//   POST /api/generate  loads a model: afterwards `/api/ps` lists it
//   GET  /api/ps        the loaded models, each with a `context_length`
//   GET  /catalog/api/tags
//                       Ollama's cloud catalogue (`--catalog`), shaped like
//                       ollama.com's own `/api/tags`: bare names and no
//                       `remote_host`. A story points the catalogue address
//                       here so nothing reaches ollama.com.
//
// `/api/show` answers for a local model and for a catalogue model under its
// run name (`glm-5.3` runs as `glm-5.3:cloud`, `clef:27b` as
// `clef:27b-cloud`), as the real Ollama does for a cloud model it has never
// pulled.
//
// tunel speaks HTTP/1.0 to Ollama and reads a body to the end of the stream,
// so every answer carries a `Content-Length` and closes the connection.
//
// It listens on an ephemeral loopback port and announces it on stdout as
// `[fake-ollama] ready port=<n>`, so the stack learns the address from the
// process that bound it rather than guessing a free one first.
//
// Usage: node fake-ollama.mjs --models '["a","b"]' [--catalog '["c"]'] --journal <path>
import http from 'node:http';
import { appendFileSync } from 'node:fs';

const arg = (name) => {
  const i = process.argv.indexOf(name);
  return i === -1 ? undefined : process.argv[i + 1];
};

const models = JSON.parse(arg('--models') ?? '[]');
const catalog = JSON.parse(arg('--catalog') ?? '[]');
/** The name a catalogue model runs under locally (`ollama::run_name`). */
const runName = (name) => (name.includes(':') ? `${name}-cloud` : `${name}:cloud`);
const known = (name) => models.includes(name) || catalog.some((c) => runName(c) === name);
const journal = arg('--journal');
/** The window every model is served with. Ollama's own default. */
const WINDOW = 4096;
const loaded = new Set();

const isCloud = (name) => name.endsWith(':cloud') || name.endsWith('-cloud');

function tags() {
  return {
    models: models.map((name) => ({
      name,
      model: name,
      ...(isCloud(name) ? { remote_model: name.replace(/[:-]cloud$/, ''), remote_host: 'https://ollama.com' } : {}),
      modified_at: '2026-11-10T00:00:00Z',
      size: 1,
      digest: 'fake',
      details: { parent_model: '', format: '', family: '', families: null, parameter_size: '', quantization_level: '' },
    })),
  };
}

/** The catalogue, as ollama.com answers it: names only, nothing local. */
function catalogue() {
  return {
    models: catalog.map((name) => ({
      name, model: name, modified_at: '2026-11-10T00:00:00Z', size: 1, digest: 'fake',
      details: { parent_model: '', format: '', family: '', families: null, parameter_size: '', quantization_level: '' },
    })),
  };
}

function answer(res, status, body) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    'Content-Type': 'application/json',
    'Content-Length': Buffer.byteLength(text),
    Connection: 'close',
  });
  res.end(text);
}

const server = http.createServer((req, res) => {
  let raw = '';
  req.setEncoding('utf8');
  req.on('data', (chunk) => { raw += chunk; });
  req.on('end', () => {
    if (journal) appendFileSync(journal, `${JSON.stringify({ method: req.method, path: req.url, body: raw })}\n`);
    let ask = {};
    try { ask = raw ? JSON.parse(raw) : {}; } catch { ask = {}; }
    if (req.method === 'GET' && req.url === '/api/tags') return answer(res, 200, tags());
    if (req.method === 'GET' && req.url === '/catalog/api/tags') return answer(res, 200, catalogue());
    if (req.method === 'POST' && req.url === '/api/show') {
      if (!known(ask.model)) return answer(res, 404, { error: `model '${ask.model}' not found` });
      return answer(res, 200, { model_info: { 'fake.context_length': WINDOW } });
    }
    if (req.method === 'POST' && req.url === '/api/generate') {
      if (!models.includes(ask.model)) return answer(res, 404, { error: `model '${ask.model}' not found` });
      loaded.add(ask.model);
      return answer(res, 200, { model: ask.model, done: true });
    }
    if (req.method === 'GET' && req.url === '/api/ps') {
      return answer(res, 200, {
        models: [...loaded].map((name) => ({ name, model: name, context_length: WINDOW })),
      });
    }
    return answer(res, 404, { error: 'not found' });
  });
});

server.listen(0, '127.0.0.1', () => {
  process.stdout.write(`[fake-ollama] ready port=${server.address().port}\n`);
});

const stop = () => server.close(() => process.exit(0));
process.on('SIGTERM', stop);
process.on('SIGINT', stop);
