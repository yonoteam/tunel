// @vitest-environment jsdom
//
// Run a real resident shim whose fake harness starts a Claude-shaped process.
// Under `--no-systemd`, production scanning and classification read its real
// processes through `unit_processes`. The control plane opens the transcript
// file itself. Keep this file separate for vitest concurrency.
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
// Use transcript-only text so a screen match establishes conversation rendering.
const ASSISTANT_TEXT = 'Listing the tests before timing any of them.';
const TOOL_COMMAND = 'ls found-fixture-tests';
const PROMPT_TEXT = 'Find the slow test in this folder.';
const APPENDED_TEXT = 'Written while the screen was open.';
// Append while the first open's response is held. Only the reopened
// screen's first page contains this text.
const REOPEN_TEXT = 'Written between leaving the screen and opening it again.';
// Render completed background-task notifications as context rather than prompts.
const NOTIFICATION_TEXT = 'found-fixture background task finished';

/** The wait bound allows scans at `FOUND_SCAN_MS` plus scheduling delays under full gate load. */
const FOUND_ROW_WAIT_MS = FOUND_SCAN_MS * 30;
/** The wait bound allows the immediate first request and retries every `FOUND_REFRESH_MS`. */
const FOUND_ANSWER_WAIT_MS = FOUND_REFRESH_MS * 3;

/** Found conversations are read-only. Exclude resident input, lifecycle,
 * model, approval and selection controls. */
const CONTROLS = [
  '[data-chat]', '.composer', '[data-send]', '[data-stop]', '.stop-slot',
  '[data-context-gauge]', '[data-context-slot]', '[data-title-chevron]', '[data-model-picker]',
  '[data-approve]', '[data-decline]', '[data-pick-up]', '[data-bulk-select]', '[data-edit-residents]',
];

/** Kill the found process and its bounded sleep child on every story exit.
 * The fixture also limits itself to `sleep 300` if teardown is interrupted. */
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

/** Choose an arbitrary project-directory name so lookup must search by
 * session ID rather than derive a folder name from the resident path. */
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

/** Withhold the responses to the next two transcript requests from app
 * dispatch, preserving arrival order for `release()`. Other responses pass
 * through. The real connection receives both, reproducing delayed answers
 * without changing the server or request path. */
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

function foundRowId(phone: Phone, ownerId: string): string | undefined {
  return phone.all('[data-spawned-child]')
    .find((row) => row.getAttribute('data-spawned-child')?.startsWith(`found/${ownerId}/`)
      && (row.textContent ?? '').includes(FOUND_LABEL))
    ?.getAttribute('data-spawned-child') ?? undefined;
}

// Several Claude Code processes launched inside a resident during experiments were
// not detected. They must appear under that resident as found sessions.
// Check detection under the owner, read-only controls, live transcript
// updates exactly once, and row removal after process exit. Resident-launched
// Claude processes were missing from the phone during those experiments.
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
      // Use the process working directory for its displayed name.
      const row = phone.all('[data-spawned-child]').find((r) => r.getAttribute('data-spawned-child') === foundId)!;
      expect(row.textContent).toContain('isatools');

      phone.tap(`[data-open-found="${foundId}"]`);
      await phone.until('the found conversation is drawn',
        () => phone.$(`[data-found="${foundId}"]`) && phone.screen().includes(ASSISTANT_TEXT), FOUND_ANSWER_WAIT_MS);
      expect(phone.screen()).toContain(TOOL_COMMAND);
      // Found conversations must use the session view's presentation.
      // Render the typed prompt as a prompt and fold task notifications
      // as context, matching session conversation presentation.
      const prompts = phone.all('[data-found-tail] .is-found-prompt').map((r) => r.textContent ?? '');
      expect(prompts.some((t) => t.includes(PROMPT_TEXT))).toBe(true);
      expect(prompts.some((t) => t.includes(NOTIFICATION_TEXT))).toBe(false);
      expect(phone.all('[data-found-tail] [data-tool="context"]')
        .some((r) => (r.textContent ?? '').includes(NOTIFICATION_TEXT))).toBe(true);
      expect(phone.$('[data-found-read-only]')?.textContent).toBe(FOUND_READ_ONLY);
      for (const selector of CONTROLS) {
        expect(phone.$(selector), `the opened found screen carries ${selector}`).toBeNull();
      }

      // A partial transcript append must not render before its line completes.
      const line = appendedLine(SESSION, residentDir);
      const half = Math.floor(line.length / 2);
      appendFileSync(transcript, line.slice(0, half));
      await testWindow(FOUND_REFRESH_MS * 2, 'a partial line must not draw');
      expect(phone.screen()).not.toContain(APPENDED_TEXT);
      appendFileSync(transcript, `${line.slice(half)}\n`);
      await phone.until('the completed line is drawn',
        () => phone.screen().includes(APPENDED_TEXT), FOUND_REFRESH_MS * 3);
      // Allow another refresh before counting to detect duplicate rendering.
      await testWindow(FOUND_REFRESH_MS * 2, 'a refresh after the line landed must not draw it again');
      expect(occurrences(phone.screen(), APPENDED_TEXT)).toBe(1);
      expect(occurrences(phone.screen(), ASSISTANT_TEXT)).toBe(1);

      // Hold the first open's response before appending `REOPEN_TEXT`, then
      // reopen and release both answers in order. Accepting the old response
      // for the new screen would omit the appended text until another refresh.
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
      // Read synchronously after release before a refresh can repair stale data.
      expect(phone.screen()).toContain(REOPEN_TEXT);
      expect(occurrences(phone.screen(), ASSISTANT_TEXT)).toBe(1);
      expect(occurrences(phone.screen(), APPENDED_TEXT)).toBe(1);

      killFound(pidfile);
      await phone.until('the found row leaves the activity map',
        () => phone.activityState(foundId) === undefined, FOUND_ROW_WAIT_MS);
      await phone.until('the open screen says the process is no longer running',
        () => phone.$('[data-found-refusal="gone"]')?.textContent?.includes(FOUND_REFUSAL.gone), FOUND_REFRESH_MS * 3);
      // Retain already rendered conversation after the process exits.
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

// Found-session detection must also cover processes without a session ID.
// Without a session ID, explain why transcript lookup is unavailable.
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
