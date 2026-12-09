// @vitest-environment jsdom
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { launchFromTheApp } from './flows.js';
import { expect, test } from 'vitest';
import { Phone } from './phone.js';
import { walkthroughCanRun } from './prerequisites.js';
import { binariesBuilt } from './server.js';
import { story } from './story.js';

const run = test.runIf(walkthroughCanRun(binariesBuilt, process.env.TUNEL_REQUIRE_WALKTHROUGH === '1'));

run('the diagnostics switch updates the link indicator in Workspaces and Chat', async () => {
  await story('diagnostics-indicator', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const model = await stack.startResident('worker');
    await phone.until('the worker is listed', () => phone.$(`[data-model="${model}"]`));

    for (const [on, label] of [[true, 'Linked, recording diagnostics'], [false, 'Linked']] as const) {
      phone.tap('[data-open-settings]');
      const input = phone.$('[data-diagnostics-switch]') as HTMLInputElement;
      expect(input.checked).toBe(!on);
      input.checked = on;
      input.dispatchEvent(new Event('change'));
      await phone.until('the switch reflects the recording state', () => input.checked === on);
      phone.tap('[data-settings-back]');
      await phone.until('the Workspaces indicator follows the switch',
        () => phone.$('[data-link-state]')?.getAttribute('aria-label') === label);
      phone.openResident(model);
      await phone.until('the conversation indicator follows the switch',
        () => on ? phone.$('[data-session] [data-link-state]')?.getAttribute('aria-label') === label
          : phone.$('[data-session] [data-link-slot]')?.hasAttribute('hidden'));
      phone.tap('[data-back]');
    }
  });
}, 60_000);

run('secrets_typed_while_recording_reach_no_stored_piece', async () => {
  await story('diagnostics-secret-exclusions', async (stack) => {
    const phone = new Phone(stack);
    await phone.open();
    const pin = '739146';
    const secret = 'SECRET-4417';
    const ordinary = 'plain answer 3308';
    const draft = 'ordinary draft 5521';

    const enterAndBlur = (selector: string, value: string) => {
      const field = phone.$(selector) as HTMLInputElement | HTMLTextAreaElement;
      expect(field).not.toBeNull();
      expect(field.disabled).toBe(false);
      field.focus();
      expect(field.ownerDocument.activeElement).toBe(field);
      phone.typeInto(selector, value);
      expect(field.value).toBe(value);
      field.blur();
      expect(field.ownerDocument.activeElement).not.toBe(field);
    };
    const recording = async (on: boolean) => {
      const input = phone.$('[data-diagnostics-switch]') as HTMLInputElement;
      input.checked = on;
      input.dispatchEvent(new Event('change'));
      await phone.until('the recording switch applies', () => input.checked === on);
    };

    phone.tap('[data-open-settings]');
    await recording(true);
    phone.tap('[data-deploy-enroll-toggle]');
    enterAndBlur('[data-deploy-enroll-pin]', pin);
    enterAndBlur('[data-deploy-enroll-pin2]', pin);
    phone.tap('[data-deploy-enroll-submit]');
    await phone.until('the enrolment fingerprint is ready', () => phone.$('[data-deploy-enroll-fp-value]'));
    phone.tap('[data-settings-back]');
    const { requestId } = await stack.stageDeployCard({ claimed_commit: 'abc123ef' });
    await phone.until('the deploy card is ready', () => phone.$(`[data-deploy-request="${requestId}"] [data-deploy-slide]`));
    phone.slide('[data-deploy-slide]');
    enterAndBlur('[data-deploy-pin]', pin);

    await launchFromTheApp(phone, 'diagnostics-codex', 'codex');
    for (const [command, words, type] of [['ask-secret', secret, 'password'], ['ask-text', ordinary, 'text']] as const) {
      phone.typeInto('[data-chat]', command);
      phone.slide('[data-send]');
      const card = '[data-approval]:not([data-approval-settled])';
      const selector = `${card} input[data-answer-text][type="${type}"]`;
      await phone.until('the question offers an answer field', () => phone.$(selector));
      const request = phone.$(card)!.getAttribute('data-approval')!;
      enterAndBlur(selector, words);
      phone.tap(`[data-approval="${request}"] [data-answer]`);
      await phone.until('the answer settles', () => phone.$(`[data-approval="${request}"][data-approval-settled="answered"]`));
    }

    const pairing = stack.pairUrl();
    const fragment = pairing.split('#pair=')[1]!;
    const token = (JSON.parse(Buffer.from(fragment, 'base64url').toString('utf8')) as { token: string }).token;
    enterAndBlur('[data-chat]', pairing);
    enterAndBlur('[data-chat]', draft);
    phone.tap('[data-back]');
    phone.tap('[data-open-settings]');
    await recording(false);

    const files = () => {
      const dir = stack.diagnosticsDir();
      return existsSync(dir) ? readdirSync(dir).filter((file) => file.endsWith('.jsonl'))
        .map((file) => readFileSync(join(dir, file), 'utf8')) : [];
    };
    await phone.until('the final diagnostics piece reaches the store', () => files().some((text) => text.includes('"last":true')));
    const stored = files();
    for (const prohibited of [pin, secret, pairing, fragment, token]) {
      expect(stored.some((text) => text.includes(prohibited)), 'a disallowed value was stored').toBe(false);
    }
    const rows = stored.flatMap((text) => text.trimEnd().split('\n').map((line) => JSON.parse(line)));
    const pieces = rows.filter((row) => row.piece !== undefined);
    expect(pieces.at(-1)?.last).toBe(true);
    expect(pieces.map((piece) => piece.server.invalid_events)).toEqual(pieces.map(() => 0));
    const recordedText = pieces.flatMap((piece) => piece.events)
      .filter((event) => event.kind === 'focus' && event.change === 'lost').map((event) => event.text);
    expect(recordedText).toEqual(expect.arrayContaining([ordinary, draft]));
  });
}, 120_000);
