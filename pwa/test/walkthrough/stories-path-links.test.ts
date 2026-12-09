// @vitest-environment jsdom
import { expect, test } from 'vitest';
import { mkdirSync, renameSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { walkthroughCanRun } from './prerequisites.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { DAEMON_PATH, HELD_PATH, OPERATOR_REPLY, seedPathLinks } from './path-links-fixture.js';

const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

async function open(stack: Stack): Promise<{ phone: Phone; modelId: string; work: string }> {
  const work = seedPathLinks(stack.dir);
  const modelId = await stack.startResident('path-links');
  const phone = new Phone(stack);
  await phone.open();
  await phone.until('the session is listed', () => phone.$(`[data-resident-open="${modelId}"]`));
  phone.openResident(modelId);
  await phone.until('the conversation opens', () => phone.$('[data-chat]'));
  await phone.untilTakesMessages(modelId);
  return { phone, modelId, work };
}

async function backToChat(phone: Phone): Promise<void> {
  // A file opened from a reply is in the editor, and Back returns to the chat.
  if (phone.$('[data-file-back]')) {
    expect(phone.$('[data-file-back]')!.textContent).toBe('Chat');
    phone.tap('[data-file-back]');
    await phone.until('the conversation returns', () => phone.$('[data-chat]'));
    return;
  }
  while (!phone.$('[data-files-back="chat"]')) {
    phone.tap('[data-files-back]');
    await phone.until('the parent folder is listed', () => phone.$('[data-entry]') || phone.$('[data-files-back="chat"]'));
  }
  phone.tap('[data-files-back="chat"]');
  await phone.until('the conversation returns', () => phone.$('[data-chat]'));
}

runIf('path-links-operator-case', async () => {
  await story('path-links-operator-case', async (stack) => {
    const { phone, modelId } = await open(stack);
    await stack.emitRecord(modelId, 'Which files did you change?');
    await phone.until('the two existing regular files link', () => phone.all('[data-path-link]').length === 2);
    expect(phone.all('[data-path-link]').map((b) => [b.textContent, b.getAttribute('data-path-link')])).toEqual([
      ['held_import.rs', HELD_PATH], ['crates/tunel-cp/src/daemon/mod.rs:326', DAEMON_PATH],
    ]);
    expect(phone.$('.is-model .md')?.textContent).toBeDefined();
    for (const [file, mark] of [[HELD_PATH, 'HELD-IMPORT-FILE'], [DAEMON_PATH, 'DAEMON-MODULE-FILE']]) {
      phone.tap(`[data-path-link="${file}"]`);
      await phone.until('the tapped file is in the editor', () => phone.screen().includes(mark!));
      expect((phone.$('[data-file-path]') as HTMLInputElement).value).toBe(file);
      await backToChat(phone);
    }
  });
}, 120000);

runIf('path-links-codex', async () => {
  await story('path-links-codex', async (stack) => {
    const work = seedPathLinks(stack.dir, 'codex-path-links');
    const phone = new Phone(stack);
    await phone.open();
    phone.tap('[data-new-resident]');
    await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'));
    phone.tap('[data-dir="codex-path-links"] .rowhit');
    await phone.until('the existing folder is open', () => phone.$('[data-launch-here]')
      && phone.$('[data-crumb][aria-current="page"]')?.textContent === 'codex-path-links');
    phone.typeInto('[data-resident-name]', 'codex-path-links');
    phone.tap('[data-harness="codex"]');
    phone.tap('[data-launch-here]');
    await phone.until('the Codex conversation opens', () => phone.$('[data-chat]'), 30000);
    const modelId = phone.$('[data-session]')!.getAttribute('data-session')!;
    await phone.untilTakesMessages(modelId);
    await stack.emitRecord(modelId, `See [implementation ledger](${work}/ledger.md:12).`);
    await phone.until('the word label links the resolved file', () => phone.$('[data-path-link="ledger.md"]'));
    expect(phone.$('[data-path-link]')?.textContent).toBe('implementation ledger');
    phone.tap('[data-path-link="ledger.md"]');
    await phone.until('the ledger opens', () => phone.screen().includes('IMPLEMENTATION-LEDGER'));
    expect((phone.$('[data-file-path]') as HTMLInputElement).value).toBe('ledger.md');
  });
}, 120000);

runIf('path-links-unanswered', async () => {
  await story('path-links-unanswered', async (stack) => {
    const { phone, modelId } = await open(stack);
    let unanswered = 0;
    let asks = 0;
    phone.asThisDevice((conn) => {
      // Suppress only outgoing resolve frames. Reads, chat, trace delivery and the
      // connection deadline still run production code.
      const hook = conn as unknown as { txSend(msg: { op: string; frame?: { type: string } }): void; resolveAnswerTimeoutMs: number };
      const send = hook.txSend.bind(conn);
      hook.txSend = (msg) => { if (msg.frame?.type === 'resolve_paths') { asks++; return; } send(msg); };
      hook.resolveAnswerTimeoutMs = 0;
      conn.on((e) => { if (e.kind === 'resolve-paths-unanswered') unanswered++; });
    });
    await stack.emitRecord(modelId, OPERATOR_REPLY);
    await phone.until('the actual connection deadline signalled silence', () => unanswered > 0);
    // A later trace/status render can retry after the deadline. The app event test
    // separately excludes a render caused by the deadline itself.
    expect(asks).toBeGreaterThan(0);
    expect(phone.all('[data-path-link]')).toEqual([]);
    expect(phone.screen()).toContain('held_import.rs');
    expect(phone.$('[data-files-error], .alert, .error')).toBeNull();
  });
}, 120000);

runIf('path-links-unique-then-ambiguous', async () => {
  await story('path-links-unique-then-ambiguous', async (stack) => {
    const { phone, modelId, work } = await open(stack);
    mkdirSync(path.join(work, 'first'), { recursive: true });
    writeFileSync(path.join(work, 'first', 'notes.md'), 'FIRST-NOTES\n');
    let answers = 0;
    phone.asThisDevice((conn) => conn.on((e) => { if (e.kind === 'resolve-paths') answers++; }));
    await stack.emitRecord(modelId, 'Message one: `notes.md`');
    await phone.until('message one has its unique file link', () => phone.$('[data-path-link="first/notes.md"]'));
    const first = phone.$('[data-path-link="first/notes.md"]')!;
    mkdirSync(path.join(work, 'other'), { recursive: true });
    writeFileSync(path.join(work, 'other', 'notes.md'), 'SECOND-NOTES\n');
    const before = answers;
    await stack.emitRecord(modelId, 'Message two: `notes.md`');
    await phone.until('message two has been checked against the changed disk', () => answers > before);
    const second = phone.all('.is-model .tbubble').find((b) => b.textContent?.includes('Message two:'))!;
    expect(second.querySelector('[data-path-link]')).toBeNull();
    expect(first.isConnected).toBe(true);
    expect(phone.all('[data-path-link]')).toHaveLength(1);
  });
}, 120000);

runIf('path-links-deleted-after', async () => {
  await story('path-links-deleted-after', async (stack) => {
    const { phone, modelId, work } = await open(stack);
    mkdirSync(path.join(work, 'a', 'b'), { recursive: true });
    writeFileSync(path.join(work, 'a', 'b', 'gone.md'), 'GONE-FILE\n');
    writeFileSync(path.join(work, 'a', 'b', 'sibling.md'), 'SIBLING\n');
    await stack.emitRecord(modelId, 'Read `a/b/gone.md`');
    await phone.until('the existing file has resolved', () => phone.$('[data-path-link="a/b/gone.md"]'));
    // Move the file to model deletion after resolution while retaining its contents in
    // the story's scratch directory.
    renameSync(path.join(work, 'a', 'b', 'gone.md'), path.join(stack.dir, 'retired-gone.md'));
    phone.tap('[data-path-link="a/b/gone.md"]');
    await phone.until('the nearest folder and the read error are both visible', () =>
      phone.$('[data-entry="sibling.md"]') && phone.$('[data-files-error]'));
    expect((phone.$('[data-files-path]') as HTMLInputElement).value).toBe('a/b');
    expect(phone.$('[data-files-error]')?.textContent).toBeTruthy();
  });
}, 120000);
