// @vitest-environment jsdom
//
// These stories use `Stack.refuseSandbox` to trigger the debug build's sandbox failure
// path. The control plane must produce the same approved sentence for resident launch,
// app open, pick-up and a write-grant restart, without manually injected records.
import { test, expect } from 'vitest';
import { cpSync, existsSync, mkdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { binariesBuilt, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { GRANT_PHASE_PREVIEW } from '../../src/model/trace-words.js';

// Keep stack directory names short enough that socket paths fit the host's AF_UNIX limit,
// independently of descriptive test names.
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

/** The server's sandbox sentence, which no line on screen shows verbatim. */
const SANDBOX = 'The sandbox on the server is missing or out of date. Run the installer again at the desk.';
/** Repeat the app's launch line instead of importing it, so a change to the app's words
 * fails this check. */
const LAUNCH_SANDBOX = 'reporter not started: the sandbox is missing or out of date. Run the installer again on the computer.';
/** The app's own words for a pick-up the sandbox refused. */
const PICK_UP_SANDBOX = 'Couldn’t pick it up. The sandbox is missing or out of date. Run the installer again on the computer.';

const APP_FIXTURES = path.join(__dirname, 'fixtures', 'apps');

function fillAndLaunch(phone: Phone, folder: string): void {
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap('[data-harness="claude-code"]');
  phone.tap('[data-create-launch]');
}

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
    // A disk publication in progress would refuse the launch before the sandbox
    // is checked. Hold the admission lease from the tap to the answer.
    const release = await stack.holdDiskAdmissionLease();
    try {
      fillAndLaunch(phone, 'reporter');
      await phone.until('the launch is answered', () => launchLine(phone)?.includes('sandbox'), 30000);
    } finally {
      await release();
    }
    expect(launchLine(phone)).toBe(LAUNCH_SANDBOX);
    expect(phone.screen()).not.toContain(SANDBOX);
    expect(phone.$('[data-chat]')).toBeNull();
    // A refused launch must leave no registry row reserving the name.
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
    const release = await stack.holdDiskAdmissionLease();
    try {
      phone.tap('[data-pick-up]');
      await phone.until('the pick-up is answered for the sandbox',
        () => phone.$('[data-resume-result="sandbox-unavailable"]'), 30000);
    } finally {
      await release();
    }
    const line = phone.$('[data-resume-result="sandbox-unavailable"]')!;
    expect(line.textContent).toBe(PICK_UP_SANDBOX);
    // Use the red refusal style for an error that requires operator action.
    expect(line.classList.contains('is-halt')).toBe(true);
    expect(stack.registryState(modelId)).toBe('stopped');
  });
}, 90000);

/** The helper uses the stack's origin so app-origin validation does not compare its URL
 * against jsdom's localhost origin. The app stories in `stories-apps.test.ts` do the same. */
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
    expect(line.textContent).toBe('The app’s command could not be started. The sandbox is missing or out of date. Run the installer again on the computer.');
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
    const operationId = phone.$('[data-write-grant]')?.getAttribute('data-write-grant');
    if (!requestId?.startsWith('grant-') || !operationId || requestId === 'grant-' + operationId) {
      throw new Error('expected distinct offer and operation identities on the write-grant card');
    }

    // Enable failure after launch so the write-grant restart, rather than the initial
    // launch, encounters the unavailable sandbox.
    stack.refuseSandbox(true);
    phone.tap(`[data-approval="${requestId}"] [data-approve]`);
    const row = `[data-grant-phase="awaiting-registration"][data-grant-operation="${operationId}"]`;
    // The app's own words for the server's sandbox sentence on a write access row.
    const GRANT_SANDBOX = 'The sandbox is missing or out of date. Run the installer again on the computer.';
    const preview = (r: Element) => r.querySelector('[data-record-preview]')?.textContent ?? '';
    await phone.until('the grant row says why the restart did not happen',
      () => phone.all(`${row}[data-grant-reason]`).some((r) => preview(r).endsWith(GRANT_SANDBOX)), 30000);
    // The initial restart row has no reason. The refusal appends the row carrying the
    // sandbox sentence after the phase's own words, beside the title.
    const reasons = phone.all(row).map((r) => (r.hasAttribute('data-grant-reason') ? preview(r) : null));
    expect(reasons).toEqual([null, `${GRANT_PHASE_PREVIEW['awaiting-registration']} ${GRANT_SANDBOX}`]);
  }, { syntheticMcp: true });
}, 120000);
