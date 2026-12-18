// @vitest-environment jsdom
//
// A message the phone could not join is asked for again when the operator
// returns to its chat, and the recovered message replaces the note. Runs
// against the real daemons and the connection's real refetch: the record is
// larger than one frame, so the server splits it and each history page
// carries one piece of it.
//
// Keep helpers in this file or a plain module. Importing a test file would
// register its stories again.
import { test, expect } from 'vitest';
import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { conversationChannel } from '../../src/model/workspaces.js';
import { LEGACY_UNJOINED_TEXT } from '../../src/connection/conn-rejoin.js';
import type { ClientMsg, Frame } from '../../src/wire.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

/** What the phone writes now for a record it could not join. */
const NEW_NOTE = { unjoined: true, omitted_bytes: 200_000 };
/** What an earlier build wrote, still held in phones' caches. */
const LEGACY_NOTE = { text: LEGACY_UNJOINED_TEXT, omitted_bytes: 200_000 };

function seed(stack: Stack, resident: string, files: Record<string, string>): void {
  const dir = path.join(stack.dir, 'work', resident);
  for (const [name, body] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    writeFileSync(path.join(dir, name), body);
  }
}

type Ask = { channel: string; from: number; to: number; part: number };

function recordAsks(phone: Phone): Ask[] {
  const asks: Ask[] = [];
  phone.asThisDevice((conn) => {
    const c = conn as unknown as { txSend(msg: ClientMsg): void };
    const send = c.txSend.bind(c);
    c.txSend = (msg) => {
      if (msg.op === 'range_request') {
        asks.push({ channel: msg.channel, from: msg.from_seq, to: msg.to_seq, part: msg.from_part });
      }
      send(msg);
    };
  });
  return asks;
}

const enormous = (f: Frame): boolean => JSON.stringify(f.body).includes('BEGIN-');

runIf('unjoined-reloads-on-return: Back, forward and reopening each ask again for a message that could not be joined', async () => {
  await story('unjoined-reloads-on-return', async (stack) => {
    seed(stack, 'kappa', { 'plan.txt': 'PLAN-TEXT\n' });
    const modelId = await stack.startResident('kappa');
    const channel = conversationChannel(modelId);
    const phone = new Phone(stack);
    await phone.open();
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
    await phone.untilTakesMessages(modelId);
    await stack.emitRecord(modelId, 'say-something-enormous See `plan.txt`.');
    await phone.until('the enormous message is drawn whole',
      () => phone.screen().includes('BEGIN-') && phone.screen().includes('-END'), 30000);
    await phone.until('the reply links the file', () => phone.$('[data-path-link="plan.txt"]'), 15000);
    const seq = phone.frames(channel).find(enormous)!.seq;
    const asks = recordAsks(phone);
    const asksFor = () => asks.filter((a) => a.channel === channel && a.from === seq && a.to === seq + 1);
    let pings = 0;

    const unjoin = async (note: unknown): Promise<void> => {
      phone.holdInCache(channel, seq, note);
      pings += 1;
      await stack.emitRecord(modelId, `ping-${pings}`);
      await phone.until('the chat draws the note in place of the message',
        () => phone.screen().includes(`echo: ping-${pings}`) && phone.$('[data-unjoined]'), 15000);
      expect(phone.screen()).not.toContain('BEGIN-');
    };
    const recovered = async (route: string): Promise<void> => {
      await phone.until(`${route}: the recovered message replaces the note`,
        () => !phone.$('[data-unjoined]') && phone.screen().includes('BEGIN-') && phone.screen().includes('-END'), 30000);
      expect(enormous(phone.frames(channel).find((f) => f.seq === seq)!)).toBe(true);
    };

    await unjoin(NEW_NOTE);
    phone.tap('[data-path-link="plan.txt"]');
    await phone.until('the file is open', () => phone.$('[data-file-back]'), 15000);
    expect(asksFor(), 'leaving the chat asks nothing').toEqual([]);
    phone.tap('[data-file-back]');
    await recovered('Back from a file');
    // One walk: it starts at the first piece once and continues past a page
    // boundary, each later piece asked for once.
    const walk = asksFor();
    expect(walk.filter((a) => a.part === 0)).toHaveLength(1);
    expect(walk.length).toBeGreaterThan(1);
    expect(new Set(walk.map((a) => a.part)).size).toBe(walk.length);

    const before = asks.length;
    phone.tap('[data-open-last-file]');
    await phone.until('the file is open again', () => phone.$('[data-file-back]'), 15000);
    phone.tap('[data-file-back]');
    await phone.until('the chat is back', () => phone.$('[data-chat]'), 15000);
    expect(asks.slice(before), 'a return with nothing to recover sends nothing').toEqual([]);

    await unjoin(LEGACY_NOTE);
    asks.length = 0;
    phone.tap('[data-open-last-file]');
    await phone.until('the forward bracket opens the file', () => phone.$('[data-file-back]'), 15000);
    phone.tap('[data-file-back]');
    await recovered('forward and Back');
    expect(asksFor().filter((a) => a.part === 0)).toHaveLength(1);

    await unjoin(NEW_NOTE);
    asks.length = 0;
    phone.tap(`[data-open-files="${modelId}"]`);
    await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
    phone.tap('[data-files-back="chat"]');
    await recovered('the explorer closed');
    expect(asksFor().filter((a) => a.part === 0)).toHaveLength(1);

    await unjoin(LEGACY_NOTE);
    asks.length = 0;
    phone.tap('[data-back]');
    await phone.until('the session list is back', () => phone.$(`[data-model="${modelId}"] .rowhit`), 10000);
    phone.openResident(modelId);
    await recovered('reopened');
    expect(asksFor().filter((a) => a.part === 0)).toHaveLength(1);
  });
}, 240000);
