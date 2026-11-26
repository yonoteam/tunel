#!/usr/bin/env node

// This gate checks unit-file text without booting root units. Runtime checks
// are still needed: the helper's first install failed because
// `CAP_DAC_READ_SEARCH` grants read and traversal, but not the write access
// needed to bind its socket. The journal reported only
// `Permission denied (os error 13)`.
//
// Keep each expectation independent of the checked unit, with a comment
// naming the failure it prevents. Deriving the expected capability set from
// the unit itself would accept every edit, including incorrect ones.
//
// The capability probe in `smoke-root.sh` requires root and a namespace. It
// checks socket creation in a 0710 directory where root is neither owner nor
// group member. That verifies capability behavior. This table detects edits
// that disagree with the intended settings.

import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const deployDir = join(repoRoot, 'deploy');

// Test all assignments of a directive, including repeats, as `{ ok, detail }`.

const equals = (want) => ({
  describe: `= ${want}`,
  test: (values) =>
    values.length === 1 && values[0] === want
      ? { ok: true }
      : {
          ok: false,
          detail: `expected exactly \`${want}\`, found ${
            values.length === 0 ? 'nothing' : values.map((v) => `\`${v}\``).join(', ')
          }`,
        },
});

/**
 * Ignore token order, as systemd does, but require the exact set across all
 * assignments. A contains-only check would accept extra writable paths or
 * capabilities, including access to the whole filesystem.
 */
const exactlyTokens = (...want) => ({
  describe: `= exactly {${want.join(' ')}}`,
  test: (values) => {
    const got = values.flatMap((v) => v.split(/\s+/).filter(Boolean));
    const missing = want.filter((w) => !got.includes(w));
    const extra = got.filter((g) => !want.includes(g));
    if (missing.length === 0 && extra.length === 0 && got.length === want.length) return { ok: true };
    const parts = [];
    if (missing.length) parts.push(`missing ${missing.join(', ')}`);
    if (extra.length) parts.push(`unexpected ${extra.join(', ')}`);
    if (!parts.length) parts.push('a token is assigned more than once');
    return {
      ok: false,
      detail: `${parts.join('; ')} (found {${got.join(' ')}})`,
    };
  },
});

/**
 * Check intentional omissions too. Adding a seemingly useful directive can
 * prevent a unit from starting or imply confinement that systemd cannot apply.
 */
const absent = () => ({
  describe: 'is absent',
  test: (values) => ({
    ok: values.length === 0,
    detail: `expected no assignment, found ${values.map((v) => `\`${v}\``).join(', ')}`,
  }),
});

// Keep a comment per row naming the failure the expectation prevents.

const HELPER = 'tunel-wg-helper.service';
const TUNNELD = 'tunneld.service';
const CP = 'tunel-cp.service';
const UPDATED = 'tunel-updated.service';

const CLAIMS = [
  // Socket creation in `tunneld`'s 0710 directory needs `CAP_DAC_OVERRIDE`
  // because root is neither owner nor group member. Using `CAP_DAC_READ_SEARCH`
  // instead caused `UnixListener::bind` to fail with EACCES on every start.
  // The subsequent group change to `tunneld` also requires `CAP_CHOWN`.
  {
    unit: HELPER,
    directive: 'CapabilityBoundingSet',
    expect: exactlyTokens('CAP_NET_ADMIN', 'CAP_DAC_OVERRIDE', 'CAP_CHOWN'),
  },

  // Require the ambient set to match the bounding set so an edit cannot leave
  // the two capability declarations inconsistent.
  {
    unit: HELPER,
    directive: 'AmbientCapabilities',
    expect: exactlyTokens('CAP_NET_ADMIN', 'CAP_DAC_OVERRIDE', 'CAP_CHOWN'),
  },

  // Reject relaxation to `full` or `true`: `CAP_DAC_OVERRIDE` bypasses file
  // modes but cannot override read-only mounts. Strict protection and the
  // writable-path exceptions prevent writes to other root-owned files.
  { unit: HELPER, directive: 'ProtectSystem', expect: equals('strict') },

  // Reject extra paths that widen write access beyond the WireGuard config
  // and socket directories. Keep `/etc/wireguard` writable as a directory:
  // the helper creates the shared `wg0.conf.lock` beside the config. Allowing
  // only `wg0.conf` makes lock creation fail and revokes answer `conf-failed`.
  {
    unit: HELPER,
    directive: 'ReadWritePaths',
    expect: exactlyTokens('/etc/wireguard', '/etc/tunel/state'),
  },

  // Prevent a process holding `CAP_DAC_OVERRIDE` from gaining more privileges
  // through exec.
  { unit: HELPER, directive: 'NoNewPrivileges', expect: equals('true') },

  // Reject `read-only`, which would expose home contents to reads despite
  // file modes because the helper holds `CAP_DAC_OVERRIDE`. Unlike the
  // updater, this helper needs no user bus or resident files under home.
  { unit: HELPER, directive: 'ProtectHome', expect: equals('true') },

  // Reject network socket families for this `CAP_NET_ADMIN` helper. WireGuard
  // uses `AF_NETLINK` to reach the kernel, and the helper listens on `AF_UNIX`.
  {
    unit: HELPER,
    directive: 'RestrictAddressFamilies',
    expect: exactlyTokens('AF_UNIX', 'AF_NETLINK'),
  },

  // Dropping the user assignment runs the network-facing Noise endpoint as
  // root. Its inability to read WireGuard config or resident files depends
  // on this account and the filesystem restrictions.
  { unit: TUNNELD, directive: 'User', expect: equals('tunneld') },
  // Keep the matching group rather than inheriting a different group's access.
  { unit: TUNNELD, directive: 'Group', expect: equals('tunneld') },

  // Reject ambient grants that bypass the separate root helper's role:
  // `tunneld` must lack `CAP_NET_ADMIN` and access to `/etc/wireguard`.
  { unit: TUNNELD, directive: 'AmbientCapabilities', expect: absent() },
  // Reject a capability grant here for the same separation from the root helper.
  { unit: TUNNELD, directive: 'CapabilityBoundingSet', expect: absent() },

  // Prevent opening resident files directly. Preview passes an already-open
  // descriptor over its socket because `tunneld` cannot open those paths.
  { unit: TUNNELD, directive: 'ProtectHome', expect: equals('true') },
  // Prevent writes outside the daemon's explicit writable paths.
  { unit: TUNNELD, directive: 'ProtectSystem', expect: equals('strict') },

  // Reject write access to the whole prefix, which also holds root-executed
  // helpers, the CA and config. The daemon may write only `state/`.
  { unit: TUNNELD, directive: 'ReadWritePaths', expect: equals('__PREFIX__/state') },

  // Prevent future state files from being world-readable by default, beyond
  // the sensitive files that explicitly set 0600. The `registry.json` contents
  // include enrolled devices and unexpired tokens redeemable for watch and stop rights.
  { unit: TUNNELD, directive: 'UMask', expect: equals('0077') },

  // Stop `tunneld` when the WireGuard unit goes away.
  { unit: TUNNELD, directive: 'BindsTo', expect: equals('wg-quick@wg0.service') },
  // Preserve restart propagation as well as stop propagation. Without `PartOf`,
  // restarting WireGuard leaves the daemon down and the phone cannot reconnect.
  { unit: TUNNELD, directive: 'PartOf', expect: equals('wg-quick@wg0.service') },

  // A user unit already runs as its manager's user. Copying `User=` from a
  // system unit can prevent startup, disabling the control plane and Stop.
  { unit: CP, directive: 'User', expect: absent() },
  // A copied `Group=` has the same user-manager startup risk.
  { unit: CP, directive: 'Group', expect: absent() },

  // User-manager mount confinement requires unprivileged user namespaces.
  // Where those are prohibited, systemd can report these properties while
  // leaving the process unconfined. Do not imply an enforced write boundary.
  // On the development host, permission requires setting
  // `kernel.apparmor_restrict_unprivileged_userns=0` after every reboot.
  { unit: CP, directive: 'ProtectSystem', expect: absent() },
  // Avoid an unenforced home restriction when user namespaces are prohibited.
  { unit: CP, directive: 'ProtectHome', expect: absent() },
  // Avoid an unenforced temporary-directory namespace for the same reason.
  { unit: CP, directive: 'PrivateTmp', expect: absent() },

  // A user unit cannot lower its OOM score below its manager's. A negative
  // adjustment can do nothing or prevent startup. Give residents a score of
  // 1000 instead to make them preferable OOM victims to the Stop process.
  { unit: CP, directive: 'OOMScoreAdjust', expect: absent() },

  // Preserve reclaim protection so resident memory pressure does not force the
  // control plane to swap and delay Stop requests.
  { unit: CP, directive: 'MemoryLow', expect: equals('512M') },
  // Preserve CPU priority over residents: relative weights determine CPU
  // allocation under load and keep Stop responsive.
  { unit: CP, directive: 'CPUWeight', expect: equals('200') },

  // Keep trace-store and registry files private by default, matching the state
  // directory's 0700 protection for sensitive traces.
  { unit: CP, directive: 'UMask', expect: equals('0077') },

  // A user manager has no `multi-user.target`. Copying that system-unit target
  // prevents startup after reboot and leaves Stop unavailable.
  { unit: CP, directive: 'WantedBy', expect: equals('default.target') },

  // The updater restarts `tunel-cp` through the operator's bus under `/run/user`.
  // Setting `ProtectHome=true` hides that bus and makes the restart fail after
  // the files have been installed, leaving old code running until recovery.
  // A deploy can appear complete while `tunel-cp` still runs the old binary.
  // Completion requires restarting `tunel-cp` with the installed binary.
  { unit: UPDATED, directive: 'ProtectHome', expect: equals('read-only') },
  // Keep root writes restricted to install targets and managed state directories.
  { unit: UPDATED, directive: 'ProtectSystem', expect: equals('strict') },

  // Reject capabilities beyond those needed to write and rename root-owned
  // files under `ReadWritePaths`. Unit restarts over D-Bus/logind require UID 0,
  // without an additional service-management capability.
  {
    unit: UPDATED,
    directive: 'CapabilityBoundingSet',
    expect: exactlyTokens('CAP_DAC_OVERRIDE', 'CAP_CHOWN', 'CAP_FOWNER', 'CAP_FSETID'),
  },

  // Reject writable paths beyond the bundle's binary and PWA install targets,
  // limiting what a phone-approved root install can change.
  {
    unit: UPDATED,
    directive: 'ReadWritePaths',
    expect: exactlyTokens('/usr/local/bin', '__PREFIX__/pwa'),
  },

  // Reject network socket families. The updater listens on Unix sockets, and
  // both restart commands use Unix-socket D-Bus connections.
  { unit: UPDATED, directive: 'RestrictAddressFamilies', expect: equals('AF_UNIX') },

  // Prevent other accounts from reading staged bundles or the trust store,
  // whose `pinned_signers` authorize root installs.
  { unit: UPDATED, directive: 'StateDirectoryMode', expect: equals('0700') },

  // Do not copy the state directory's 0700 mode here: `tunneld` must traverse
  // the runtime directory to reach `card.sock`, and the operator must reach
  // `stage.sock`. Their socket modes restrict access separately. Blocking
  // traversal instead prevents cardlink and staging connections.
  { unit: UPDATED, directive: 'RuntimeDirectoryMode', expect: absent() },

  // Do not rename the state directory independently of compiled CLI defaults.
  // There is no TOML config to redirect the daemon to the renamed trust store.
  { unit: UPDATED, directive: 'StateDirectory', expect: equals('tunel-updated') },
  // Keep the runtime directory aligned with compiled socket-path defaults too,
  // or the daemon will look for sockets at the wrong paths.
  { unit: UPDATED, directive: 'RuntimeDirectory', expect: equals('tunel-updated') },

  // Preserve root identity so a resident running as the operator cannot
  // impersonate the updater. Do not substitute a service account that the
  // operator, and therefore residents, can assume.
  { unit: UPDATED, directive: 'User', expect: absent() },
  // Keep the root group rather than substituting a service account's group.
  { unit: UPDATED, directive: 'Group', expect: absent() },
];

const MALFORMED = ' malformed'; // The leading space prevents collision with a trimmed key.

/**
 * Flatten sections only while each key occurs in one section. The caller
 * rejects cross-section keys so a `[Service]` expectation cannot accidentally
 * accept an `[Install]` value. Report that as a checker limitation.
 *
 * Preserve repeated assignments because systemd appends repeated list values.
 * Testing all values catches a second `ReadWritePaths=` line that widens
 * access and would be hidden by a last-assignment-only parser.
 */
function parseUnit(text) {
  const directives = new Map();
  const push = (key, entry) => directives.set(key, [...(directives.get(key) ?? []), entry]);
  let section = '';
  const lines = text.split('\n');
  for (let i = 0; i < lines.length; i++) {
    let line = lines[i];
    const lineNo = i + 1;
    // Join backslash continuations with a space as systemd does. Otherwise an
    // exact-token check would incorrectly report continued values as missing.
    while (line.endsWith('\\') && i + 1 < lines.length) {
      line = `${line.slice(0, -1)} ${lines[++i]}`;
    }
    const trimmed = line.trim();
    if (trimmed === '' || trimmed.startsWith('#') || trimmed.startsWith(';')) continue;
    if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
      section = trimmed.slice(1, -1);
      continue;
    }
    const eq = trimmed.indexOf('=');
    if (eq < 0) {
      push(MALFORMED, { value: trimmed, line: lineNo, section });
      continue;
    }
    push(trimmed.slice(0, eq).trim(), {
      value: trimmed.slice(eq + 1).trim(),
      line: lineNo,
      section,
    });
  }
  return directives;
}

const violations = [];
const report = (file, line, rule, detail) => violations.push({ file, line, rule, detail });

const unitFiles = readdirSync(deployDir)
  .filter((n) => n.endsWith('.service'))
  .sort();

// Parse units without table rows too, so malformed lines and unsupported
// cross-section keys cannot escape checking.
const parsed = new Map();
for (const name of unitFiles) {
  const shown = relative(process.cwd(), join(deployDir, name));
  const directives = parseUnit(readFileSync(join(deployDir, name), 'utf8'));

  for (const m of directives.get(MALFORMED) ?? []) {
    report(
      shown,
      m.line,
      'unparsable-line',
      `neither a comment, a section header nor \`Key=Value\`: \`${m.value}\``,
    );
  }
  directives.delete(MALFORMED);

  for (const [key, entries] of directives) {
    const sections = [...new Set(entries.map((e) => e.section))];
    if (sections.length > 1) {
      report(
        shown,
        entries[1].line,
        'directive-in-two-sections',
        `\`${key}\` appears in [${sections.join('] and [')}]; this gate reads directives flat across ` +
          "sections, so a row about one section would be answered with the other's value. Teach " +
          '`parseUnit` about sections before putting a directive in two of them.',
      );
    }
  }
  parsed.set(name, { shown, directives });
}

for (const claim of CLAIMS) {
  const unit = parsed.get(claim.unit);
  if (!unit) {
    // Fail on missing units so renames or deletions cannot silently remove
    // coverage from the expectation table.
    report(
      relative(process.cwd(), join(deployDir, claim.unit)),
      1,
      'no-such-unit',
      `a claim names ${claim.unit}, which is not in deploy/`,
    );
    continue;
  }
  const entries = unit.directives.get(claim.directive) ?? [];
  const result = claim.expect.test(entries.map((e) => e.value));
  if (result.ok) continue;
  report(
    unit.shown,
    entries.length > 0 ? entries[0].line : 1,
    claim.directive,
    `${claim.expect.describe}: ${result.detail}` +
      (entries.length > 0 ? '' : ' (the directive is not in the file at all)'),
  );
}

console.log(
  `${unitFiles.length} unit file(s) in ${relative(process.cwd(), deployDir)}, ` +
    `${CLAIMS.length} claim(s) across ${new Set(CLAIMS.map((c) => c.unit)).size} of them ` +
    `(${unitFiles.join(', ')})`,
);

violations.sort((a, b) => a.file.localeCompare(b.file) || a.line - b.line || a.rule.localeCompare(b.rule));

if (violations.length > 0) {
  console.log(`${violations.length} unit-claim violation(s):`);
  for (const v of violations) {
    console.log(`  ${v.file}:${v.line}: ${v.rule}: ${v.detail}`);
  }
  process.exit(1);
}

console.log('every checked unit still carries the lines its own comments claim');
process.exit(0);
