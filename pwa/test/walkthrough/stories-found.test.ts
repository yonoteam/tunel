// @vitest-environment jsdom
//
// A Claude Code a resident started with a shell command, end to end: a real
// control plane and tunnel, a real resident shim, and the fake harness
// starting a process whose argv is Claude Code's shape. Nothing is injected:
// the stack runs `--no-systemd`, so the rows come from the production scanner
// and classifier reading real processes through the launcher's
// `unit_processes`, and the conversation from a transcript file the control
// plane opens itself.
//
// Its own file rather than more of `stories.test.ts`, because vitest runs
// files in parallel.
import { test, expect } from 'vitest';
import { appendFileSync, existsSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, FOUND_SCAN_MS, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import type { Conn, ConnEvent } from '../../src/conn.js';
import { walkthroughCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';
import { FOUND_LABEL, FOUND_READ_ONLY, FOUND_REFUSAL } from '../../src/model/found-words.js';
import { FOUND_REFRESH_MS } from '../../src/views/found-conversation.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

const FIXTURE = path.join(__dirname, 'fixtures', 'found-transcript.jsonl');
const SESSION = '3b9f2c1e-7a4d-4e8b-9c0f-5a6b7c8d9e01';
// Words only the fixture's transcript carries, so their presence on screen is
// the conversation drawn and nothing else.
const ASSISTANT_TEXT = 'Listing the tests before timing any of them.';
const TOOL_COMMAND = 'ls found-fixture-tests';
const PROMPT_TEXT = 'Find the slow test in this folder.';
const APPENDED_TEXT = 'Written while the screen was open.';
// Written while the first open of a reopened screen had its ask out, so only
// the reopened screen's own first page can carry it.
const REOPEN_TEXT = 'Written between leaving the screen and opening it again.';
// A finished background task the harness fed into its own conversation: folded
// as context, never drawn as a prompt.
const NOTIFICATION_TEXT = 'found-fixture background task finished';

/** How long a found row may take to appear or go: a scan runs every
 *  `FOUND_SCAN_MS` on these stacks, and the rest is margin for a machine
 *  running every gate at once. */
const FOUND_ROW_WAIT_MS = FOUND_SCAN_MS * 30;
/** How long an opened found screen may take to draw its first answer: asked
 *  at once, and asked again every `FOUND_REFRESH_MS` while nothing has
 *  landed. */
const FOUND_ANSWER_WAIT_MS = FOUND_REFRESH_MS * 3;

/** Every control a resident's own screen carries and a found one must not:
 *  the composer, the stop slider, the context gauge, the model chevron, an
 *  approval card's answers, a pick-up, and a selection box. */
const CONTROLS = [
  '[data-chat]', '.composer', '[data-send]', '[data-stop]', '.stop-slot',
  '[data-context-gauge]', '[data-context-slot]', '[data-title-chevron]', '[data-model-picker]',
  '[data-approve]', '[data-decline]', '[data-pick-up]', '[data-bulk-select]', '[data-edit-residents]',
];

/** The process the fake harness started for this story, and its children
 *  (the bounded `sleep`), killed however the story ends. Each kills itself
 *  after `sleep 300` anyway; this is so a story leaves nothing behind. */
function killFound(pidfile: string): void {
  if (!existsSync(pidfile)) return;
  const pid = Number(readFileSync(pidfile, 'utf8').trim());
  if (!Number.isInteger(pid) || pid <= 0) return;
  let children: number[] = [];
  try {
    children = readFileSync(`/proc/${pid}/task/${pid}/children`, 'utf8')
      .split(/\s+/).filter(Boolean).map(Number);
  } catch { /* already gone */ }
  for (const p of [pid, ...children]) {
    try { process.kill(p, 'SIGKILL'); } catch { /* already gone */ }
  }
}

/** Where the harness would have filed this conversation. The directory name
 *  is arbitrary on purpose: the control plane looks a transcript up by its
 *  session id in every project directory and never derives the name. */
function writeTranscript(stack: Stack, residentDir: string, uuid: string): string {
  const project = path.join(stack.dir, 'projects', '-x-y');
  mkdirSync(project, { recursive: true });
  const file = path.join(project, `${uuid}.jsonl`);
  const cwd = realpathSync(residentDir);
  const text = readFileSync(FIXTURE, 'utf8')
    .replaceAll('"__RESIDENT_DIR__"', JSON.stringify(cwd))
    .replaceAll('__SESSION_ID__', uuid);
  writeFileSync(file, text);
  return file;
}

function appendedLine(
  uuid: string, residentDir: string, text = APPENDED_TEXT, recordUuid = '914fbe72-5d6f-4ac2-9cae-4f5061728394',
): string {
  return JSON.stringify({
    parentUuid: '803fad61-4c5e-4fb1-8b9d-3e4f50617283',
    isSidechain: false,
    userType: 'external',
    cwd: realpathSync(residentDir),
    sessionId: uuid,
    version: '2.1.226',
    gitBranch: 'main',
    message: {
      id: 'msg_found_2', type: 'message', role: 'assistant', model: 'claude-opus-5',
      content: [{ type: 'text', text }], stop_reason: 'end_turn',
    },
    type: 'assistant',
    uuid: recordUuid,
    timestamp: '2026-10-27T09:14:09.510Z',
  });
}

/** Holds back from the app the answers to the next two found-transcript asks
 *  it sends, in the order they arrive, until `release()` hands both over in
 *  that order. Answers to any other ask pass. The answers are really sent and
 *  really arrive; they are only kept from the app for a while, which is what
 *  a slow answer looks like from inside it. */
function holdNextTwoFoundAnswers(phone: Phone): { held(): number; release(): void } {
  const asked: string[] = [];
  const held: ConnEvent[] = [];
  let deliver: ((e: ConnEvent) => void) | null = null;
  phone.asThisDevice((conn) => {
    const c = conn as unknown as {
      askFoundTranscript: Conn['askFoundTranscript']; emit: (e: ConnEvent) => void;
    };
    const ask = c.askFoundTranscript.bind(conn);
    c.askFoundTranscript = (foundId, cursor) => {
      const nonce = ask(foundId, cursor);
      if (nonce !== null && asked.length < 2) asked.push(nonce);
      return nonce;
    };
    const emit = c.emit.bind(conn);
    deliver = emit;
    c.emit = (e) => {
      if (e.kind === 'found-transcript' && asked.includes(e.nonce) && deliver !== null && held.length < 2) {
        held.push(e);
        return;
      }
      emit(e);
    };
  });
  return {
    held: () => held.length,
    release: () => { for (const e of held.splice(0)) deliver!(e); deliver = null; },
  };
}

function occurrences(haystack: string, needle: string): number {
  return haystack.split(needle).length - 1;
}

/** The found row under `ownerId`, read off the Spawned pane. */
function foundRowId(phone: Phone, ownerId: string): string | undefined {
  return phone.all('[data-spawned-child]')
    .find((row) => row.getAttribute('data-spawned-child')?.startsWith(`found/${ownerId}/`)
      && (row.textContent ?? '').includes(FOUND_LABEL))
    ?.getAttribute('data-spawned-child') ?? undefined;
}

// Operator, 2026-10-25: "notice how the resident isatools has launched several Claude Code processes
// as part of the experiments and they are not detected by tunel." 2026-10-27: "(5) let’s try then."
// Quantities: presence of the row under its resident; controls on the opened screen; the conversation
// drawn; a line appended while open drawn exactly once; absence after exit.
runIf('a Claude Code started inside a resident shows under it, read-only, follows live, and goes when it exits', async () => {
  let pidfile = '';
  try {
    await story('found-claude', async (stack) => {
      const ownerId = await stack.startResident('isatools');
      const residentDir = path.join(stack.dir, 'work', 'isatools');
      pidfile = path.join(stack.dir, 'found-1.pid');
      const transcript = writeTranscript(stack, residentDir, SESSION);

      const phone = new Phone(stack);
      await phone.open();
      await phone.until('the session is listed', () => phone.$(`[data-model="${ownerId}"]`), 10000);
      phone.openResident(ownerId);
      await phone.until('the session screen is open', () => phone.$('[data-chat]'));

      await phone.untilTakesMessages(ownerId);
      await stack.emitRecord(ownerId, `found ${SESSION} ${pidfile}`);
      await phone.until('the harness started the Claude Code process', () => existsSync(pidfile), 10000);

      phone.tap('[data-session-pane="spawned"]');
      await phone.until('a found row appears under the resident', () => foundRowId(phone, ownerId), FOUND_ROW_WAIT_MS);
      const foundId = foundRowId(phone, ownerId)!;
      // The row is named for the folder the process works in.
      const row = phone.all('[data-spawned-child]').find((r) => r.getAttribute('data-spawned-child') === foundId)!;
      expect(row.textContent).toContain('isatools');

      phone.tap(`[data-open-found="${foundId}"]`);
      await phone.until('the found conversation is drawn',
        () => phone.$(`[data-found="${foundId}"]`) && phone.screen().includes(ASSISTANT_TEXT), FOUND_ANSWER_WAIT_MS);
      expect(phone.screen()).toContain(TOOL_COMMAND);
      // Operator, 2026-10-27: "A conversation, drawn like a session". The typed
      // prompt draws as a prompt; the task notification folds as context, as
      // the session view folds it. Quantities: the prompt row and the folded
      // notification's place.
      const prompts = phone.all('[data-found-tail] .is-found-prompt').map((r) => r.textContent ?? '');
      expect(prompts.some((t) => t.includes(PROMPT_TEXT))).toBe(true);
      expect(prompts.some((t) => t.includes(NOTIFICATION_TEXT))).toBe(false);
      expect(phone.all('[data-found-tail] [data-tool="context"]')
        .some((r) => (r.textContent ?? '').includes(NOTIFICATION_TEXT))).toBe(true);
      expect(phone.$('[data-found-read-only]')?.textContent).toBe(FOUND_READ_ONLY);
      for (const selector of CONTROLS) {
        expect(phone.$(selector), `the opened found screen carries ${selector}`).toBeNull();
      }

      // Half a line, as the harness is mid-write: nothing of it may draw.
      const line = appendedLine(SESSION, residentDir);
      const half = Math.floor(line.length / 2);
      appendFileSync(transcript, line.slice(0, half));
      await testWindow(FOUND_REFRESH_MS * 2, 'a partial line must not draw');
      expect(phone.screen()).not.toContain(APPENDED_TEXT);
      appendFileSync(transcript, `${line.slice(half)}\n`);
      await phone.until('the completed line is drawn',
        () => phone.screen().includes(APPENDED_TEXT), FOUND_REFRESH_MS * 3);
      // Another refresh goes by before counting, so a line drawn twice has
      // had its chance to be.
      await testWindow(FOUND_REFRESH_MS * 2, 'a refresh after the line landed must not draw it again');
      expect(occurrences(phone.screen(), APPENDED_TEXT)).toBe(1);
      expect(occurrences(phone.screen(), ASSISTANT_TEXT)).toBe(1);

      // Left and reopened while the first open's ask is still out: only the
      // reopened screen's own first page is drawn. The first open's answer
      // was read before REOPEN_TEXT was written and arrives first; were it
      // taken for the reopened screen's, the screen would lack REOPEN_TEXT
      // until a later refresh.
      phone.tap('[data-back]');
      await phone.until('Back returns to the Spawned pane',
        () => phone.$(`[data-open-found="${foundId}"]`), 10000);
      const hold = holdNextTwoFoundAnswers(phone);
      phone.tap(`[data-open-found="${foundId}"]`);
      await phone.until('the first open\'s answer has arrived and is held', () => hold.held() === 1, FOUND_ANSWER_WAIT_MS);
      appendFileSync(transcript, `${appendedLine(SESSION, residentDir, REOPEN_TEXT, 'a25fcf83-6e7b-4bd3-8dbf-5f6172839405')}\n`);
      phone.tap('[data-back]');
      await phone.until('Back returns to the Spawned pane again',
        () => phone.$(`[data-open-found="${foundId}"]`), 10000);
      phone.tap(`[data-open-found="${foundId}"]`);
      await phone.until('the reopened screen\'s answer has arrived and is held', () => hold.held() === 2, FOUND_ANSWER_WAIT_MS);
      expect(phone.screen()).not.toContain(ASSISTANT_TEXT);
      hold.release();
      // Read at once: the answers were handed over synchronously, and no
      // refresh has had a turn to ask again.
      expect(phone.screen()).toContain(REOPEN_TEXT);
      expect(occurrences(phone.screen(), ASSISTANT_TEXT)).toBe(1);
      expect(occurrences(phone.screen(), APPENDED_TEXT)).toBe(1);

      killFound(pidfile);
      await phone.until('the found row leaves the activity map',
        () => phone.activityState(foundId) === undefined, FOUND_ROW_WAIT_MS);
      await phone.until('the open screen says the process is no longer running',
        () => phone.$('[data-found-refusal="gone"]')?.textContent?.includes(FOUND_REFUSAL.gone), FOUND_REFRESH_MS * 3);
      // What was drawn stays.
      expect(phone.screen()).toContain(ASSISTANT_TEXT);
      expect(phone.screen()).toContain(APPENDED_TEXT);

      phone.tap('[data-back]');
      await phone.until('Back returns to the resident',
        () => phone.$(`[data-session="${ownerId}"] [data-session-pane="spawned"]`), 10000);
      expect(foundRowId(phone, ownerId)).toBeUndefined();
    }, { foundScan: true });
  } finally {
    if (pidfile) killFound(pidfile);
  }
}, 120000);

// Operator, 2026-10-27: "(5) let’s try then." Quantity: the sentence drawn when a found
// Claude Code names no session, so its conversation cannot be looked up.
runIf('a found Claude Code with no session id opens to a sentence saying so', async () => {
  let pidfile = '';
  try {
    await story('found-no-session', async (stack) => {
      const ownerId = await stack.startResident('nosession');
      pidfile = path.join(stack.dir, 'found-2.pid');
      const phone = new Phone(stack);
      await phone.open();
      await phone.until('the session is listed', () => phone.$(`[data-model="${ownerId}"]`), 10000);
      phone.openResident(ownerId);
      await phone.until('the session screen is open', () => phone.$('[data-chat]'));

      await phone.untilTakesMessages(ownerId);
      await stack.emitRecord(ownerId, `found - ${pidfile}`);
      await phone.until('the harness started the Claude Code process', () => existsSync(pidfile), 10000);
      phone.tap('[data-session-pane="spawned"]');
      await phone.until('a found row appears under the resident', () => foundRowId(phone, ownerId), FOUND_ROW_WAIT_MS);
      const foundId = foundRowId(phone, ownerId)!;

      phone.tap(`[data-open-found="${foundId}"]`);
      await phone.until('the screen says there is no session id',
        () => phone.$('[data-found-refusal="no_session_id"]')?.textContent?.includes(FOUND_REFUSAL.no_session_id), FOUND_ANSWER_WAIT_MS);
      for (const selector of CONTROLS) {
        expect(phone.$(selector), `the opened found screen carries ${selector}`).toBeNull();
      }
    }, { foundScan: true });
  } finally {
    if (pidfile) killFound(pidfile);
  }
}, 90000);
