import { mkdirSync, writeFileSync } from 'node:fs';
import path from 'node:path';

/** Literal operator reply from the approved path-link mockup. */
export const OPERATOR_REPLY = 'I changed `held_import.rs` and `crates/tunel-cp/src/daemon/mod.rs:326`. The `.pdf` and `.html` mentions, `this.root` and `cargo test` stay plain. `mod.rs` matches several files.';
export const HELD_PATH = 'crates/tunel-cp/tests/held_import.rs';
export const DAEMON_PATH = 'crates/tunel-cp/src/daemon/mod.rs';

export function seedPathLinks(stackDir: string, name = 'path-links'): string {
  const root = path.join(stackDir, 'work', name);
  for (const [file, content] of [
    [HELD_PATH, 'HELD-IMPORT-FILE\n'],
    [DAEMON_PATH, 'DAEMON-MODULE-FILE\n'],
    ['crates/proto/src/mod.rs', 'OTHER-MODULE-FILE\n'],
    ['ledger.md', '# IMPLEMENTATION-LEDGER\n'],
  ]) {
    mkdirSync(path.dirname(path.join(root, file!)), { recursive: true });
    writeFileSync(path.join(root, file!), content!);
  }
  writeFileSync(path.join(root, '.path-links-reply.json'), JSON.stringify(OPERATOR_REPLY));
  return root;
}
