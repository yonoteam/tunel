// @vitest-environment jsdom
//
// A server whose sandbox helper is missing or out of date, seen from the
// phone. Every place a launch can be refused for it says the same sentence:
// a resident launched from the app, an app opened from the explorer, a
// stopped session picked up, and a session restarted to take a write grant.
//
// Each story turns the failure on through the debug build's own switch
// (`Stack.refuseSandbox`), so what reaches the phone is what the control plane
// writes for the real failure. None of them writes a record by hand.
import { test, expect } from 'vitest';
import { cpSync, existsSync, mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';

// Each test is named for its story; the stack directories carry shorter names
// because a socket path under them must fit the host's AF_UNIX limit.
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

/** The server's sentence, as the operator approved it. Written out rather
 *  than imported, so a change to the app's copy fails here too. */
const SANDBOX = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';

const APP_FIXTURES = path.join(__dirname, 'fixtures', 'apps');

/** Fills an open folder picker with a new folder and launches Claude Code
 *  into it. */
function fillAndLaunch(phone: Phone, folder: string): void {
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap('[data-harness="claude-code"]');
  phone.tap('[data-create-launch]');
}

/** The launch line the phone is showing, wherever the refusal landed: on the
 *  picker it was asked from, or on the landing. */
function launchLine(phone: Phone): string | undefined {
  return (phone.$('[data-browse-notice]') ?? phone.$('[data-launch-notice]'))?.textContent ?? undefined;
}

runIf('launch-refused-sandbox-out-of-date: a launch on a server without its sandbox says so, and starts nothing', async () => {
  await story('sandbox-launch', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    stack.refuseSandbox(true);
    phone.tap('[data-new-resident]');
    await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
    fillAndLaunch(phone, 'reporter');
    await phone.until('the launch is answered', () => launchLine(phone)?.includes('sandbox'), 30000);
    // The sentence whole, not cut into a clause after "not started:".
    expect(launchLine(phone)).toBe(SANDBOX);
    expect(phone.$('[data-chat]')).toBeNull();
    // Nothing ran, so no row is left holding the name.
    const registry = path.join(stack.dir, 'residents.json');
    const rows = existsSync(registry)
      ? Object.values(JSON.parse(readFileSync(registry, 'utf8')) as Record<string, { name?: string; state?: string }>) : [];
    expect(rows.filter((r) => r.name === 'reporter')).toEqual([]);
  });
}, 60000);

runIf('pick-up-refused-sandbox-out-of-date: picking a stopped session up without a sandbox says so, and it stays stopped', async () => {
  await story('sandbox-pick-up', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    phone.tap('[data-new-resident]');
    await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
    fillAndLaunch(phone, 'delta');
    await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
    const modelId = phone.$('[data-session]')?.getAttribute('data-session');
    if (!modelId) throw new Error(`the launched session has no model id; screen: ${phone.screen().slice(0, 400)}`);
    await phone.untilTakesMessages(modelId);

    phone.slide('[data-stop]');
    await phone.until('the server confirms the stop', () => phone.$('[data-stop-result="stopped"]'), 25000);
    await phone.until('the session offers to be picked up', () => phone.$('[data-pick-up]'), 10000);

    stack.refuseSandbox(true);
    phone.tap('[data-pick-up]');
    await phone.until('the pick-up is answered for the sandbox',
      () => phone.$('[data-resume-result="sandbox-unavailable"]'), 30000);
    const line = phone.$('[data-resume-result="sandbox-unavailable"]')!;
    expect(line.textContent).toBe(SANDBOX);
    // Red, like every refusal that names something to go and do.
    expect(line.classList.contains('is-halt')).toBe(true);
    // Not brought back, and still the stopped session it was.
    expect(stack.registryState(modelId)).toBe('stopped');
  });
}, 90000);

/** Seats the phone's document on the stack's own origin, as
 *  `stories-apps.test.ts` does and for its reason. */
function seatOnStack(stack: Stack): void {
  const u = new URL(stack.httpsUrl);
  Object.assign(window.location, {
    href: `${u.origin}/`, origin: u.origin, protocol: u.protocol,
    host: u.host, hostname: u.hostname, port: u.port, pathname: '/',
  });
}

runIf('app-refused-sandbox-out-of-date: an app opened on a server without its sandbox says so after the start failure', async () => {
  await story('sandbox-app', async (stack) => {
    const work = path.join(stack.dir, 'work', 'alpha');
    mkdirSync(work, { recursive: true });
    cpSync(APP_FIXTURES, work, { recursive: true });
    const modelId = await stack.startResident('alpha');
    const phone = new Phone(stack);
    await phone.open();
    seatOnStack(stack);
    await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
    phone.openResident(modelId);
    await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
    phone.tap(`[data-open-files="${modelId}"]`);
    await phone.until('the folder is listed', () => phone.$('[data-entry="static-app"]'), 15000);

    stack.refuseSandbox(true);
    phone.tap('[data-entry="static-app"] .rowhit');
    await phone.until('the manifest is listed', () => phone.$('[data-entry="tunel-app.toml"]'), 15000);
    phone.tap('[data-entry="tunel-app.toml"] .rowhit');
    await phone.until('the open has an outcome', () => {
      const line = phone.$('[data-app-status]');
      return phone.$('iframe[data-app-frame]') !== null
        || (line !== null && line.getAttribute('data-app-state') !== 'pending');
    }, 45000);
    const line = phone.$('[data-app-status]')!;
    expect(line.getAttribute('data-app-state')).toBe('refused');
    expect(line.textContent).toBe(`The app's command could not be started. ${SANDBOX}`);
    expect(phone.$('iframe[data-app-frame]')).toBeNull();
    expect(stack.appProcesses().filter((p) => p.cwd === path.join(work, 'static-app'))).toHaveLength(0);
  }, { appPorts: 4 });
}, 90000);

runIf('approval-replacement-sandbox-out-of-date: a write grant whose restart is refused for the sandbox says so on its row', async () => {
  await story('sandbox-grant', async (stack) => {
    const grantDirectory = path.join(stack.dir, 'work', 'mr-grant-root');
    const phone = new Phone(stack);
    await phone.open();
    phone.tap('[data-new-resident]');
    await phone.until('the folder picker opens', () => phone.$('[data-launch-here]'), 10000);
    phone.typeInto('[data-resident-name]', 'alpha');
    phone.typeInto('[data-new-dir]', 'alpha');
    (phone.$('[data-coordinator]') as HTMLInputElement).click();
    phone.tap('[data-harness="codex"]');
    phone.tap('[data-create-launch]');
    await phone.until('the Codex conversation opens', () => phone.$('[data-chat]'), 30000);
    const ownerId = phone.$('[data-session]')?.getAttribute('data-session');
    if (!ownerId) throw new Error('the Codex conversation has no server-assigned id');
    mkdirSync(grantDirectory, { recursive: true });
    const records = (): Record<string, Record<string, any>> =>
      JSON.parse(readFileSync(path.join(stack.dir, 'residents.json'), 'utf8')) as Record<string, Record<string, any>>;

    await phone.untilTakesMessages(ownerId);
    phone.typeInto('[data-chat]', 'fixture relay readiness');
    phone.slide('[data-send]');
    await phone.until('the Codex resident answers',
      () => phone.screen().includes('echo: fixture relay readiness'), 20000);
    await phone.until('the resident registers its launch authority', () => {
      const authority = records()[ownerId]?.execution?.authority;
      return Boolean(authority?.launch_generation
        && authority.effective_generation === authority.launch_generation);
    }, 10000);

    phone.typeInto('[data-chat]', 'fixture:request-access');
    phone.slide('[data-send]');
    await phone.until('the write-access request reaches its approval card', () => phone.$('[data-write-grant]'), 15000);
    const requestId = phone.$('[data-write-grant]')?.closest('[data-approval]')?.getAttribute('data-approval');
    if (!requestId?.startsWith('grant-')) throw new Error('the write-grant card has no operation identity');
    const operationId = requestId.slice('grant-'.length);

    // The resident was launched; the restart that takes the grant is what
    // meets the missing sandbox.
    stack.refuseSandbox(true);
    phone.tap(`[data-approval="${requestId}"] [data-approve]`);
    const row = `[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"]`;
    await phone.until('the grant row says why the restart did not happen',
      () => phone.all(`${row} [data-grant-reason]`).some((r) => r.textContent === SANDBOX), 30000);
    // The row before it, written as the restart began, carries no reason: the
    // sentence is on the one the refusal wrote.
    const reasons = phone.all(row).map((r) => r.querySelector('[data-grant-reason]')?.textContent ?? null);
    expect(reasons).toEqual([null, SANDBOX]);
    // Drawn as the row's own text, like the phase copy, not as evidence.
    const sentence = phone.all(`${row} [data-grant-reason]`).at(-1)!;
    expect(sentence.classList.contains('grant-status-copy')).toBe(true);
    expect(sentence.classList.contains('grant-status-reason')).toBe(false);
  }, { syntheticMcp: true });
}, 120000);
