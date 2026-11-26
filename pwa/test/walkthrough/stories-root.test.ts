// @vitest-environment jsdom
//
// These stories approve root cards through real `tunneld`, `tunel-cp` and resident
// processes, using `fixtures/fake-updater.mjs` in place of `tunel-updated`. The fixture
// independently reconstructs `rootInnerString` from its card and verifies the phone's
// signature with Node ed25519, providing a third implementation of the signed payload.
// Approval uses the enrolled deploy key and PIN.
//
// Root commands must be approvable by entering the registered deploy-key PIN.
import { test, expect } from 'vitest';
import { binariesBuilt, until, type Stack } from './server.js';
import { story } from './story.js';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { testWindow } from '../helpers/test-window.js';

const walkthroughRequired = process.env.TUNEL_REQUIRE_WALKTHROUGH === '1';
const runIf = test.runIf(walkthroughCanRun(binariesBuilt, walkthroughRequired));

/** Root approval uses the same enrolled key and PIN as deploy approval. */
async function enrolDeployKey(phone: Phone, pin: string): Promise<void> {
  if (phone.$('[data-open-settings]')) phone.tap('[data-open-settings]');
  phone.tap('[data-deploy-enroll-toggle]');
  phone.typeInto('[data-deploy-enroll-pin]', pin);
  phone.typeInto('[data-deploy-enroll-pin2]', pin);
  phone.tap('[data-deploy-enroll-submit]');
  await phone.until(
    'the enrolment ceremony answered with a fingerprint',
    () => phone.$('[data-deploy-enroll-fp-value]')?.textContent,
    10000,
  );
  phone.tap('[data-deploy-enroll-done]');
  phone.tap('[data-settings-back]');
}

async function untilCard(phone: Phone, requestId: string): Promise<HTMLElement> {
  await phone.until('the root card renders on the landing', () => phone.$(`[data-root-card="${requestId}"]`), 10000);
  return phone.$(`[data-root-card="${requestId}"]`)!;
}

function approveRootCard(phone: Phone, pin: string): void {
  phone.slide('[data-root-slide]');
  phone.typeInto('[data-root-pin]', pin);
  phone.tap('[data-root-submit]');
}

async function untilResult(phone: Phone, outcome: string): Promise<string> {
  await phone.until(`the root card settles as ${outcome}`, () => phone.$(`[data-root-result="${outcome}"]`), 10000);
  return phone.$(`[data-root-result="${outcome}"]`)!.textContent ?? '';
}

async function residentNamed(stack: Stack, phone: Phone, name: string): Promise<string> {
  const id = await stack.startResident(name);
  await phone.until('the resident is on the landing', () => phone.activityState(id), 10000);
  return id;
}

runIf('a root command is approved with the slide and the deploy PIN, and runs', async () => {
  await story('root-approve', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const modelId = await residentNamed(stack, phone, 'fixer');
    await enrolDeployKey(phone, '4242');

    const argv = ['apt-get', 'install', '-y', 'ollama'];
    const cwd = '/home/op/projects/x';
    const { requestId } = await stack.stageRootCard({ argv, cwd, model_id: modelId });
    const card = await untilCard(phone, requestId);

    expect(card.querySelector('[data-root-title]')?.textContent).toBe('fixer asks to run as root');
    expect(card.querySelector('[data-root-command]')?.textContent).toBe('apt-get install -y ollama');
    expect(card.querySelector('[data-root-command]')?.tagName).toBe('CODE');
    expect(card.querySelector('[data-root-cwd]')?.textContent).toBe('in /home/op/projects/x');
    expect(card.querySelector('[data-root-consequence]')?.textContent).toBe('Runs as root on this computer.');
    expect(card.querySelector('[data-root-decline]')?.textContent).toBe('Decline');
    expect(phone.screen()).toContain('Slide to approve');

    // A wrong PIN must fail locally with the deploy card's error text and send nothing to
    // the updater.
    approveRootCard(phone, '0000');
    await phone.until('the wrong PIN is reported', () => {
      const line = phone.$('[data-root-pin-error]');
      return line && !line.hidden ? line : null;
    }, 10000);
    expect(phone.$('[data-root-pin-error]')?.textContent).toBe('Wrong PIN. Try again.');
    expect(await stack.rootResponses()).toEqual([]);

    phone.typeInto('[data-root-pin]', '4242');
    phone.tap('[data-root-submit]');
    expect(await untilResult(phone, 'ran')).toContain('Ran as root. Exit status 0.');
    expect(phone.$(`[data-root-card="${requestId}"]`)).toBeNull();

    const responses = await stack.rootResponses();
    expect(responses).toHaveLength(1);
    expect(responses[0]).toMatchObject({ request_id: requestId, decision: 'approve', verified: true });
  });
}, 60000);

runIf('a root command is declined with one tap and no PIN', async () => {
  await story('root-decline', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const { requestId } = await stack.stageRootCard({ argv: ['reboot'], cwd: '/' });
    const card = await untilCard(phone, requestId);
    expect(card.querySelector('[data-root-title]')?.textContent).toBe('A session asks to run as root');

    phone.tap('[data-root-decline]');
    // Disable immediately to prevent a duplicate response from a second tap.
    expect((phone.$('[data-root-decline]') as HTMLButtonElement | null)?.disabled ?? true).toBe(true);
    expect(await untilResult(phone, 'declined')).toContain('Declined.');
    const responses = await stack.rootResponses();
    expect(responses).toEqual([expect.objectContaining({ request_id: requestId, decision: 'decline' })]);

    // Grey result lines have no dismiss control, matching the deploy card's grey result
    // line.
    expect(phone.$('[data-root-result] [data-dismiss]')).toBeNull();
  });
}, 60000);

runIf('a root card the session stopped waiting on says nothing ran', async () => {
  await story('root-withdrawn', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const { requestId } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, requestId);
    await stack.withdrawRootCard(requestId);
    expect(await untilResult(phone, 'withdrawn')).toContain('The session stopped waiting. Nothing ran.');
    expect(phone.$('[data-root-slide]')).toBeNull();
    expect(await stack.rootResponses()).toEqual([]);
  });
}, 60000);

runIf('a root card and a deploy card wait together, and each approves its own record', async () => {
  await story('root-and-deploy', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '5151');

    const { requestId: deployId } = await stack.stageDeployCard({ claimed_summary: 'a build' });
    const { requestId: rootId } = await stack.stageRootCard({ argv: ['systemctl', 'restart', 'ollama'], cwd: '/' });
    await untilCard(phone, rootId);
    await phone.until('the deploy card renders too', () => phone.$(`[data-deploy-request="${deployId}"]`), 10000);

    const deployNode = phone.$(`[data-deploy-request="${deployId}"]`)!;
    const rootNode = phone.$(`[data-root-card="${rootId}"]`)!;
    expect(deployNode.compareDocumentPosition(rootNode) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    approveRootCard(phone, '5151');
    await untilResult(phone, 'ran');
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: rootId, decision: 'approve', verified: true }),
    ]);
    // Approving the root request must leave the deploy request pending.
    expect(phone.$('[data-deploy-approve-section]')).not.toBeNull();

    phone.slide('[data-deploy-slide]');
    phone.typeInto('[data-deploy-pin]', '5151');
    phone.tap('[data-deploy-submit]');
    await phone.until('the deploy settles as installed', () => phone.$('[data-deploy-result="installed"]'), 10000);
    // Check updater responses rather than the root success line: that line expires on the
    // installed-line timer and may disappear during the deploy.
    expect(await stack.rootResponses()).toHaveLength(1);
  });
}, 60000);

runIf('a command with an invisible reversing character is drawn visibly and signed raw', async () => {
  await story('root-odd-characters', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '7070');

    const argv = ['sh', '-c', 'echo a\u202eb'];
    // Use two spaces to detect a display that collapses distinct directory names.
    const { requestId } = await stack.stageRootCard({ argv, cwd: '/srv/odd  dir' });
    const card = await untilCard(phone, requestId);
    const command = card.querySelector('[data-root-command]')?.textContent ?? '';
    // Escape the bidi override instead of applying it. Quote the space-containing
    // argument to preserve argument boundaries in the display.
    expect(command).toBe('sh -c "echo a\\u202eb"');
    expect(command).not.toContain('\u202e');
    expect(card.querySelector('[data-root-cwd]')?.textContent).toBe('in "/srv/odd \\u0020dir"');
    expect(card.querySelector('[data-root-cwd]')?.textContent).not.toBe('in "/srv/odd dir"');

    approveRootCard(phone, '7070');
    await untilResult(phone, 'ran');
    // Verify signatures over raw argv and cwd, independent of their escaped display.
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: requestId, decision: 'approve', verified: true }),
    ]);
  });
}, 60000);

runIf('a root answer tunneld refuses reads as not sent, on the card and only there', async () => {
  await story('root-not-sent', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const { requestId } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, requestId);

    // Substitute a clock one hour behind only while composing the response, placing
    // `issued_at` outside the freshness window. The tap, signature, transport and
    // `tunneld` stale refusal remain real. Nothing should reach the updater.
    phone.asThisDevice((conn) => {
      const send = conn.sendRootResponse.bind(conn);
      conn.sendRootResponse = (...args: Parameters<typeof send>) => {
        const realNow = Date.now;
        Date.now = () => realNow() - 60 * 60 * 1000;
        try { return send(...args); } finally { Date.now = realNow; }
      };
    });
    phone.tap('[data-root-decline]');

    await phone.until('the card says the answer was not sent', () => phone.$('[data-root-not-sent]'), 10000);
    expect(phone.$('[data-root-not-sent]')?.textContent).toBe('The root command was not sent.');
    // Require one card-local message without a landing refusal. The card renders on its
    // event, but the refusal frame schedules a later coalesced render. Checking before
    // that render passed a mutation that drew both messages.
    await phone.until('the refusal record has reached the app', () =>
      phone.frames('control').some((f) => f.type === 'refused'), 10000);
    await testWindow(300, 'the coalesced render that draws a landing refusal has run');
    expect(phone.$('[data-refusals]')).toBeNull();
    expect(phone.screen()).not.toContain('Root command');
    // A rejected response must leave the card answerable and send nothing to the updater.
    expect(await stack.rootResponses()).toEqual([]);
    expect((phone.$('[data-root-decline]') as HTMLButtonElement).disabled).toBe(false);
    // Red errors must be dismissible.
    phone.tap('[data-root-not-sent] [data-dismiss]');
    expect(phone.$('[data-root-not-sent]')).toBeNull();
  });
}, 60000);

runIf('a card whose command changes under the same request is cleared, and nothing is signed', async () => {
  await story('root-swapped', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '8080');

    const { requestId } = await stack.stageRootCard({ argv: ['/usr/bin/id'], cwd: '/' });
    await untilCard(phone, requestId);
    phone.slide('[data-root-slide]');
    phone.typeInto('[data-root-pin]', '8080');

    // Model a compromised relay replacing a command under an existing request id. The
    // updater does not replace commands this way.
    await stack.stageRootCard({ request_id: requestId, argv: ['sh', '-c', 'touch /root/UNAPPROVED'], cwd: '/' });
    await phone.until('the card is taken off the screen', () => !phone.$('[data-root-card]'), 10000);
    expect(phone.$('[data-root-submit]')).toBeNull();
    expect(phone.screen()).not.toContain('UNAPPROVED');
    expect(phone.screen()).not.toContain('/usr/bin/id');
    expect(await stack.rootResponses()).toEqual([]);

    // Rejecting a changed command must not prevent answering a fresh request.
    const { requestId: fresh } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, fresh);
    phone.tap('[data-root-decline]');
    await untilResult(phone, 'declined');
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: fresh, decision: 'decline' }),
    ]);
  });
}, 60000);

// After PIN entry, root controls stayed locked without explanation until the updater
// replied, while deploy controls changed to a pending line immediately. Root cards
// must also change immediately. Stage `quiet` to withhold the updater response and
// inspect the root card during that interval.
runIf('a root card changes as soon as the PIN is in, before the updater answers', async () => {
  await story('root-sent-at-once', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '7070');
    const { requestId } = await stack.stageRootCard({ argv: ['/usr/bin/id'], cwd: '/', quiet: true });
    await untilCard(phone, requestId);

    approveRootCard(phone, '7070');
    await phone.until('the card shows its approval is out', () => phone.$('[data-root-checking]'), 10000);
    // Confirm the updater received the verified approval while withholding its response.
    await until('the updater holds the verified approval', async () => (await stack.rootResponses()).length > 0);
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: requestId, decision: 'approve', verified: true }),
    ]);
    expect(phone.$('[data-root-result]')).toBeNull();
    expect(phone.$('[data-root-checking]')).not.toBeNull();
    const line = phone.$('[data-root-checking]')!;
    expect(line.textContent).toBe('Checking the PIN…');
    // Match the deploy card's pending state: grey, with no dismiss or approval controls.
    expect(line.classList.contains('is-pending')).toBe(true);
    expect(phone.$(`[data-root-card="${requestId}"] [data-dismiss]`)).toBeNull();
    expect(phone.$('[data-root-slide]')).toBeNull();
    expect(phone.$('[data-root-pin]')).toBeNull();
    expect(phone.$('[data-root-submit]')).toBeNull();
    expect(phone.$('[data-root-decline]')).toBeNull();
    // Keep the command and folder visible during approval checking.
    expect(phone.$('[data-root-command]')?.textContent).toBe('/usr/bin/id');

    await stack.startRootCommand(requestId);
    expect(await untilResult(phone, 'running')).toBe('Running as root…');
    expect(phone.$('[data-root-checking]')).toBeNull();
    await stack.finishRootCommand(requestId, 0);
    expect(await untilResult(phone, 'ran')).toBe('Ran as root. Exit status 0.');
  });
}, 60000);

// The root card remained after sliding and entering the PIN. Force-closing by swiping
// up and reopening restored the card, but repeating the slide and PIN entry was refused
// because the request was no longer pending. Replace the card with a running status
// that persists across reload until completion.
// Regression: a root command ran for minutes without a running status. Reload replayed
// its card and re-enabled approval, which then failed because the request was no longer
// pending.
runIf('an approved root command says it is running, across a reload, until it ends', async () => {
  await story('root-running', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    await enrolDeployKey(phone, '6060');
    const { requestId } = await stack.stageRootCard({ argv: ['sh', '-c', 'apt-get upgrade -y'], cwd: '/', hold: true });
    await untilCard(phone, requestId);

    approveRootCard(phone, '6060');
    expect(await untilResult(phone, 'running')).toBe('Running as root…');
    expect(phone.$('[data-root-slide]')).toBeNull();
    expect(phone.$('[data-root-decline]')).toBeNull();
    expect(phone.$('[data-root-pin]')).toBeNull();
    // A running status must remain visible without a dismiss control.
    expect(phone.$('[data-root-result="running"]')?.classList.contains('is-pending')).toBe(true);
    expect(phone.$('[data-root-result] [data-dismiss]')).toBeNull();

    // Reopening the same device replays the card followed by its running result.
    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    await reloaded.open();
    await reloaded.until(
      'the reloaded device has been sent the running result',
      () => reloaded.received('update', 'root_result', requestId) > 0,
      10000,
    );
    expect(await untilResult(reloaded, 'running')).toBe('Running as root…');
    expect(reloaded.$('[data-root-slide]')).toBeNull();
    expect(reloaded.$(`[data-root-card="${requestId}"]`)).toBeNull();
    // No client timer may finish the command or re-enable approval.
    await testWindow(300, 'nothing on the phone changes a running line by itself');
    expect(reloaded.$('[data-root-result="running"]')).not.toBeNull();
    expect(reloaded.$('[data-root-slide]')).toBeNull();

    await stack.finishRootCommand(requestId, 0);
    expect(await untilResult(reloaded, 'ran')).toContain('Ran as root. Exit status 0.');
    expect(reloaded.$('[data-root-result="running"]')).toBeNull();
    expect(await stack.rootResponses()).toEqual([
      expect.objectContaining({ request_id: requestId, decision: 'approve', verified: true }),
    ]);
  });
}, 60000);

// The successful root result with exit status 0 reappeared every time the app opened.
// Every connection receives the last root card and result. A completed result already
// displayed to expiry must not render as new on reopening.
runIf('a root result shown to the end does not come back when the app is opened again', async () => {
  await story('root-result-not-replayed', async (stack) => {
    const phone = new Phone(stack);
    phone.installedVisibleMs = 300;
    await phone.open();
    await enrolDeployKey(phone, '7070');
    const { requestId } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    await untilCard(phone, requestId);
    approveRootCard(phone, '7070');
    expect(await untilResult(phone, 'ran')).toContain('Ran as root. Exit status 0.');
    await phone.until('the green line has put itself away', () => phone.$('[data-root-result]') === null, 10000);

    phone.dispose();
    const reloaded = new Phone(stack);
    reloaded.storage = phone.storage;
    // Use the app's default result lifetime so any replayed line remains visible through
    // the observation window.
    await reloaded.open();
    await reloaded.until(
      'the reloaded device has been sent the result again',
      () => reloaded.received('update', 'root_result', requestId) > 0,
      10000,
    );
    await testWindow(300, 'a replayed result would be drawn on its own render');
    expect(reloaded.$('[data-root-result]')).toBeNull();
    expect(reloaded.$(`[data-root-card="${requestId}"]`)).toBeNull();
    expect(reloaded.screen()).not.toContain('Ran as root');
  });
}, 60000);

// Many successful root results with exit status 0 appeared and then disappeared.
// Reconnecting must not redisplay completed results.
// Replaying every root request in the ring can redisplay older results after the device's
// bounded seen-result history no longer contains them. Check both frames and visible root
// results/cards across reconnects.
runIf('root results are not walked back across reconnects', async () => {
  await story('root-results-not-walked-back', async (stack) => {
    const ids: string[] = [];
    const runOne = async (phone: Phone): Promise<string> => {
      const { requestId } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
      await untilCard(phone, requestId);
      approveRootCard(phone, '8080');
      expect(await untilResult(phone, 'ran')).toContain('Ran as root. Exit status 0.');
      await phone.until('the green line has put itself away', () => phone.$('[data-root-result]') === null, 10000);
      ids.push(requestId);
      return requestId;
    };
    /** Wait for the replayed frame before allowing a render interval. Set a longer result
     * lifetime so an incorrectly redrawn line remains visible when inspected. */
    const reopen = async (previous: Phone, signal: string, kind: 'root_result' | 'root_card'): Promise<Phone> => {
      previous.dispose();
      const next = new Phone(stack);
      next.storage = previous.storage;
      next.installedVisibleMs = 4000;
      await next.open();
      await next.until(`the reopened device has been sent ${signal}`, () => next.received('update', kind, signal) > 0, 10000);
      await testWindow(300, 'a replayed line would be drawn on its own render');
      return next;
    };

    // Complete ten commands to exceed device result retention, then verify five
    // reconnects redisplay none.
    let phone = new Phone(stack);
    phone.installedVisibleMs = 300;
    await phone.open();
    await enrolDeployKey(phone, '8080');
    for (let i = 0; i < 10; i++) await runOne(phone);
    const newest = ids[ids.length - 1]!;
    for (let cycle = 0; cycle < 5; cycle++) {
      phone = await reopen(phone, newest, 'root_result');
      expect(phone.$('[data-root-result]'), `cycle ${cycle}: no line`).toBeNull();
      expect(phone.$('[data-root-card]'), `cycle ${cycle}: no card`).toBeNull();
      expect(phone.screen()).not.toContain('Ran as root');
      // Frame counts detect replay independently of the visible line's lifetime.
      for (const id of ids.slice(0, -1)) {
        expect(phone.received('update', 'root_result', id), `cycle ${cycle}: no older result sent`).toBe(0);
      }
    }

    // A device absent for all commands should display only the newest result, once across
    // repeated reconnects.
    let lines = 0;
    let second = new Phone(stack);
    // Keep a newly displayed result visible long enough for inspection.
    second.installedVisibleMs = 4000;
    await second.open();
    for (let cycle = 0; cycle < 5; cycle++) {
      if (cycle > 0) second = await reopen(second, newest, 'root_result');
      else {
        await second.until('the closed device has been sent the newest result', () => second.received('update', 'root_result', newest) > 0, 10000);
        await second.until('the newest line is drawn', () => second.$('[data-root-result]'), 10000);
      }
      const drawn = second.all('[data-root-result]');
      expect(drawn.length, `cycle ${cycle}: ${cycle === 0 ? 'the newest line' : 'no line'}`).toBe(cycle === 0 ? 1 : 0);
      lines += drawn.length;
      for (const line of drawn) expect(line.textContent).toContain('Ran as root. Exit status 0.');
      if (cycle === 0) {
        await second.until('the line has put itself away', () => second.$('[data-root-result]') === null, 15000);
      }
      expect(second.$('[data-root-card]')).toBeNull();
      for (const id of ids.slice(0, -1)) expect(second.received('update', 'root_result', id)).toBe(0);
    }
    expect(lines).toBe(1);
    second.dispose();

    // A pending card must still replay, remain answerable and display its approval
    // result.
    const { requestId: waiting } = await stack.stageRootCard({ argv: ['true'], cwd: '/' });
    phone = await reopen(phone, waiting, 'root_card');
    await untilCard(phone, waiting);
    approveRootCard(phone, '8080');
    expect(await untilResult(phone, 'ran')).toContain('Ran as root. Exit status 0.');
  });
}, 240000);
