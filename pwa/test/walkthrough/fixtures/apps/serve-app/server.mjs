// The walkthrough's `[serve]` app: a page on 127.0.0.1:$PORT that saves on
// SIGTERM, which is how tunel stops an app.
//
//   --delay-ms <n>     wait this long before listening (an app slow to start)
//   --refuse-framing   answer with `X-Frame-Options: DENY`
//
// Once its SIGTERM handler is installed it writes `saved/started.txt`; on
// SIGTERM it writes `saved/stopped.txt` and exits. Both are in its working
// directory (the app folder), so a story can tell an app told to save from one
// killed — and knows when a SIGTERM can be told from a kill at all, since a
// process signalled before node has run this file dies of the default action.
import { createServer } from 'node:http';
import { mkdirSync, writeFileSync } from 'node:fs';

const args = process.argv.slice(2);
const delayAt = args.indexOf('--delay-ms');
const delayMs = delayAt >= 0 ? Number(args[delayAt + 1]) : 0;
const refuseFraming = args.includes('--refuse-framing');
const port = Number(process.env.PORT);

const server = createServer((req, res) => {
  const headers = { 'content-type': 'text/html; charset=utf-8' };
  if (refuseFraming) headers['x-frame-options'] = 'DENY';
  res.writeHead(200, headers);
  res.end('<!doctype html><meta charset="utf-8"><h1>SERVE-FIXTURE-HEADING</h1>');
});

process.on('SIGTERM', () => {
  mkdirSync('saved', { recursive: true });
  writeFileSync('saved/stopped.txt', `stopped at ${new Date().toISOString()}\n`);
  process.exit(0);
});
mkdirSync('saved', { recursive: true });
writeFileSync('saved/started.txt', `started at ${new Date().toISOString()}\n`);

setTimeout(() => server.listen(port, '127.0.0.1'), delayMs);

// Bounded by itself, not only by the stack's teardown: a story that dies
// before teardown must not leave this listening for the rest of the day.
setTimeout(() => process.exit(0), 10 * 60_000).unref();
