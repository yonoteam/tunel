// Flows several stories files walk the same way. This is a plain module, so
// importing it never runs another file's stories a second time.
import type { Phone } from './phone.js';

/** Read the assigned id from the session screen instead of asking the server directly.
 * Stop stories must launch through the app: outside systemd, the launcher can stop only a
 * process it launched and retained a handle for. A separate `tunel-cp start` process has
 * already exited and leaves the daemon reporting nothing to stop: a CLI-launched resident
 * returned "Nothing was running to stop." in the pick-up scenario. Production systemd
 * launch paths do not have that distinction. The CLI supports `--harness`, but using it
 * here would bypass the screen under test. */
export async function launchFromTheApp(
  phone: Phone, folder: string, harness: 'claude-code' | 'codex' = 'claude-code',
): Promise<string> {
  phone.tap('[data-new-resident]');
  await phone.until('the folder picker is listing', () => phone.$('[data-launch-here]'), 10000);
  phone.typeInto('[data-resident-name]', folder);
  phone.typeInto('[data-new-dir]', folder);
  phone.tap(`[data-harness="${harness}"]`);
  phone.tap('[data-create-launch]');
  await phone.until('the new session opens', () => phone.$('[data-chat]'), 30000);
  const modelId = phone.$('[data-session]')?.getAttribute('data-session');
  if (!modelId) throw new Error(`the launched session's screen carries no model id; it reads: ${phone.screen().slice(0, 400)}`);
  await settleLaunch(phone, modelId);
  return modelId;
}

/** A chat field establishes navigation but not end-to-end trace delivery. The daemon
 * spawns before publishing the launch acknowledgement, so the from-zero subscribe can
 * race the spawn. The shim may also not have connected yet, when chat is refused as not
 * connected and is not queued. Wait for `running`, then require a visible message and
 * reply. For Codex the reply also establishes the handshake, `thread/start` and turn
 * execution. */
export async function settleLaunch(phone: Phone, modelId: string): Promise<void> {
  await phone.untilTakesMessages(modelId);
  phone.typeInto('[data-chat]', 'still there');
  phone.slide('[data-send]');
  await phone.until('the resident answers on the newly opened session',
    () => phone.screen().includes('echo: still there'), 20000);
}

/** Open files through the real session header. The control exists only when
 * `onOpenFiles` is wired, so this catches a missing app-to-view handler that
 * a direct view test would supply by hand. */
export async function openTheFiles(phone: Phone, modelId: string): Promise<void> {
  await phone.until('the session is listed', () => phone.$(`[data-model="${modelId}"]`), 15000);
  phone.openResident(modelId);
  await phone.until('the conversation is open', () => phone.$('[data-chat]'), 10000);
  phone.tap(`[data-open-files="${modelId}"]`);
  await phone.until('the explorer is on screen', () => phone.$('[data-files-shell]'), 10000);
}
