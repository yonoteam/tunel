#!/usr/bin/env node

// `deploy/*.service` is a pile of claims that nothing executes.
//
// `make check` boots no root unit -- it cannot, root is not available to it --
// so every hardening line in those files is unproven until an install runs,
// and the first install is where they get read for the first time. That is not
// hypothetical: `tunel-wg-helper.service` shipped with
// `CapabilityBoundingSet=CAP_NET_ADMIN CAP_DAC_READ_SEARCH`, which grants read
// and traverse but never write, so the helper's own `bind` returned EACCES on
// every start of the first real install and the journal said
// `Permission denied (os error 13)` and nothing else.
//
// Most of what those units claim needs a booted unit to check. Some of it does
// not: whether the line is still there, and still says what the comment beside
// it says it says. That is what this gate checks -- a table of
// `(unit, directive, expectation)` rows, each with a comment naming the
// failure it would have caught. It is a textual check on purpose, the same
// shape as `check-model-purity.mjs` and `check-registry-closures.mjs`: no
// argv, one summary line, `file:line: rule: detail` per violation, exit 1.
//
// What it deliberately does NOT do is re-derive the right answer from the unit
// it is checking. A row here is a *second* statement of an intention, written
// where an edit to the unit file has to disagree with it. A checker that read
// the capability set out of the unit and then asserted the unit had that set
// would pass against any edit at all.
//
// The root half of this claim -- that the shipped bounding set is actually
// enough to bind a socket in a 0710 directory root neither owns nor is in the
// group of -- is in `smoke-root.sh`, which needs root and a namespace. Neither
// half replaces the other: this one catches an edit, that one catches a wrong
// reading of what a capability grants.

import { readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const repoRoot = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const deployDir = join(repoRoot, 'deploy');

// ---------------------------------------------------------------------------
// Expectations. Each returns { ok, detail } given the list of values a
// directive was assigned in one unit file (systemd allows repeats; see
// `parseUnit`).
// ---------------------------------------------------------------------------

/** The directive appears exactly once, with exactly this value. */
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
 * The whitespace-separated tokens across every assignment of the directive are
 * exactly this set, order-independent.
 *
 * Order-independent because systemd does not care. Set-exact rather than
 * "contains" because the interesting failures here are additions: a third
 * `ReadWritePaths` entry, a fourth capability. A `contains` check would pass
 * against a unit that had grown the whole filesystem back.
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
 * The directive is absent from the whole file.
 *
 * Half this table is absences, and they are not filler. A setting deliberately
 * left out reads to the next person exactly like a setting nobody thought of,
 * so "someone helpfully adds it" is the likeliest edit these files will ever
 * see -- and in several cases below the added line is worse than useless.
 */
const absent = () => ({
  describe: 'is absent',
  test: (values) => ({
    ok: values.length === 0,
    detail: `expected no assignment, found ${values.map((v) => `\`${v}\``).join(', ')}`,
  }),
});

// ---------------------------------------------------------------------------
// The table. One comment per row, naming the failure it would have caught.
// ---------------------------------------------------------------------------

const HELPER = 'tunel-wg-helper.service';
const TUNNELD = 'tunneld.service';
const CP = 'tunel-cp.service';
const UPDATED = 'tunel-updated.service';

const CLAIMS = [
  // --- tunel-wg-helper.service: the unit whose first real install failed ---

  // Would have caught the bug that commissioned this gate. The unit shipped
  // `CAP_NET_ADMIN CAP_DAC_READ_SEARCH`; the socket is created inside a 0710
  // directory owned by `tunneld`, where root is neither owner nor group, so
  // the create is a capability question and read-and-traverse answers it
  // wrongly -- `UnixListener::bind` returned EACCES on every start. CAP_CHOWN
  // is the syscall right after it: handing the socket to group `tunneld`,
  // which root cannot do without it either.
  {
    unit: HELPER,
    directive: 'CapabilityBoundingSet',
    expect: exactlyTokens('CAP_NET_ADMIN', 'CAP_DAC_OVERRIDE', 'CAP_CHOWN'),
  },

  // Would have caught a half-applied fix: the round that widened the bounding
  // set editing one line and not the other, leaving the unit stating two
  // different capability sets with nothing to say which is the intent. The two
  // are the same set by construction in this unit.
  {
    unit: HELPER,
    directive: 'AmbientCapabilities',
    expect: exactlyTokens('CAP_NET_ADMIN', 'CAP_DAC_OVERRIDE', 'CAP_CHOWN'),
  },

  // Would have caught a relaxation to `full` or `true`. The reach of
  // CAP_DAC_OVERRIDE is bounded above DAC rather than by it -- a capability
  // cannot override a read-only mount -- so `strict` plus the two paths below
  // is the whole boundary on what this process can write. Without it, the one
  // capability the helper needs to create its socket is a capability to
  // rewrite any root-owned file on the machine.
  { unit: HELPER, directive: 'ProtectSystem', expect: equals('strict') },

  // Would have caught a third path added to make some future step work -- the
  // same edit as loosening ProtectSystem, spelled differently. The helper
  // writes exactly two directories: the WireGuard config it rewrites after
  // removing a peer, and the state directory its socket lives in.
  //
  // Would also have caught `/etc/wireguard` narrowed to the file
  // `/etc/wireguard/wg0.conf`. The helper takes the lock every writer of that
  // config shares, `wg0.conf.lock`, which it creates beside the config the
  // first time it runs. With only the file writable, that create fails and
  // every phone revoke answers `conf-failed`, so the entry must be the whole
  // directory.
  {
    unit: HELPER,
    directive: 'ReadWritePaths',
    expect: exactlyTokens('/etc/wireguard', '/etc/tunel/state'),
  },

  // Would have caught this being dropped while the capability set stayed wide.
  // A process holding CAP_DAC_OVERRIDE that can also gain privileges through
  // an exec is a different process from the one this unit describes.
  { unit: HELPER, directive: 'NoNewPrivileges', expect: equals('true') },

  // Would have caught `read-only` creeping in from tunel-updated.service,
  // which needs it and this unit does not. Every resident's working directory
  // is under the operator's home and CAP_DAC_OVERRIDE ignores the mode bits on
  // all of them, so home being invisible here rather than merely unwritable is
  // part of what holds this process to the two paths above.
  { unit: HELPER, directive: 'ProtectHome', expect: equals('true') },

  // Would have caught AF_INET being added. This is the one process on the box
  // holding CAP_NET_ADMIN; AF_NETLINK is how `wg` reaches the kernel and
  // AF_UNIX is this helper's own socket, and nothing here has any business
  // opening a socket to the network itself.
  {
    unit: HELPER,
    directive: 'RestrictAddressFamilies',
    expect: exactlyTokens('AF_UNIX', 'AF_NETLINK'),
  },

  // --- tunneld.service: the network-facing daemon ---

  // Would have caught the `User=`/`Group=` lines being dropped, which is not a
  // failure to start -- it is tunneld running as root. This is the daemon that
  // terminates the phone's Noise session, so it is the process an attacker
  // would want to be, and every other statement about it ("cannot read
  // /etc/wireguard", "cannot open a resident's file, which is why the preview
  // descriptor is handed to it already open") is a statement about this
  // account.
  { unit: TUNNELD, directive: 'User', expect: equals('tunneld') },
  { unit: TUNNELD, directive: 'Group', expect: equals('tunneld') },

  // Would have caught a capability being granted here. The whole reason
  // `tunel-wg-helper` exists as a separate root unit is that tunneld runs
  // without CAP_NET_ADMIN and cannot read /etc/wireguard; a capability line on
  // this unit deletes that reason while leaving the helper in place looking
  // like it still holds.
  { unit: TUNNELD, directive: 'AmbientCapabilities', expect: absent() },
  { unit: TUNNELD, directive: 'CapabilityBoundingSet', expect: absent() },

  // Would have caught `ProtectHome` being relaxed. `tunneld` cannot open a
  // resident's file -- that is why `preview` hands it an already-open
  // descriptor over its own socket rather than a path. Relaxing this line
  // makes the whole descriptor-passing mechanism look like machinery guarding
  // nothing, which is exactly how it would get deleted.
  { unit: TUNNELD, directive: 'ProtectHome', expect: equals('true') },
  { unit: TUNNELD, directive: 'ProtectSystem', expect: equals('strict') },

  // Would have caught the widening to all of the prefix that the unit's own
  // comment says was rejected. The prefix holds root-executed helpers, the CA
  // and the config; only `state/` is the daemon's to write.
  { unit: TUNNELD, directive: 'ReadWritePaths', expect: equals('__PREFIX__/state') },

  // Would have caught the floor under registry.json coming off. That file
  // holds every enrolled device record and every unexpired enrolment token,
  // and a token read out of it can be redeemed for full watch and stop rights.
  // The two sensitive files set 0600 explicitly; this is what stops a *future*
  // file in that directory landing world-readable by default.
  { unit: TUNNELD, directive: 'UMask', expect: equals('0077') },

  // Would have caught `PartOf` being dropped as a duplicate of `BindsTo`. They
  // are not the same claim: BindsTo stops tunneld when the tunnel goes away,
  // PartOf brings it back when the tunnel is *restarted*. Without PartOf a
  // `systemctl restart wg-quick@wg0` leaves the daemon down, and the only
  // route to the machine to notice is the tunnel it is not serving.
  { unit: TUNNELD, directive: 'BindsTo', expect: equals('wg-quick@wg0.service') },
  { unit: TUNNELD, directive: 'PartOf', expect: equals('wg-quick@wg0.service') },

  // --- tunel-cp.service: a USER unit, where the system-unit habits are wrong ---

  // Would have caught `User=`/`Group=` copied down from tunneld.service. A
  // user unit runs as its manager's user by construction and systemd refuses
  // one that names an account -- so this is the control plane, and therefore
  // the kill switch, failing to start at all.
  { unit: CP, directive: 'User', expect: absent() },
  { unit: CP, directive: 'Group', expect: absent() },

  // Would have caught the three mount-namespace settings being added as
  // "hardening". A user manager can only build a mount namespace where
  // unprivileged user namespaces are permitted; where they are not, systemd
  // reports the property on the unit and runs it unconfined. Adding them buys
  // a setting that looks like a boundary and is not -- and this machine needs
  // `kernel.apparmor_restrict_unprivileged_userns=0` set by hand after every
  // reboot, so "where they are not" is its ordinary state.
  { unit: CP, directive: 'ProtectSystem', expect: absent() },
  { unit: CP, directive: 'ProtectHome', expect: absent() },
  { unit: CP, directive: 'PrivateTmp', expect: absent() },

  // Would have caught an `OOMScoreAdjust=-1000` added here in the belief that
  // it protects the stop path. A user unit may raise its own score and may not
  // lower it below its manager's, so the line either does nothing or fails the
  // unit; the inversion is done from the other side, by launching every
  // resident at 1000.
  { unit: CP, directive: 'OOMScoreAdjust', expect: absent() },

  // Would have caught the two settings that keep the kill switch answering
  // while a resident misbehaves being tuned away. MemoryLow is a reclaim
  // floor: under pressure the kernel takes pages from the residents in this
  // slice before it takes them from here, and a control plane that is swapping
  // is a control plane that is not answering the stop. CPUWeight is the other
  // half -- residents are launched below this, and the ratio is what decides
  // who runs when the machine is busy.
  { unit: CP, directive: 'MemoryLow', expect: equals('512M') },
  { unit: CP, directive: 'CPUWeight', expect: equals('200') },

  // Would have caught the trace store and the registry losing their floor.
  // They are as sensitive as the traces they carry; the state directory is
  // 0700 for the same reason.
  { unit: CP, directive: 'UMask', expect: equals('0077') },

  // Would have caught `multi-user.target` copied from the system units. A user
  // manager has no multi-user.target, so the unit would be enabled into
  // nothing: the control plane does not come back after a reboot, and the
  // first anyone knows of it is that the kill switch is down.
  { unit: CP, directive: 'WantedBy', expect: equals('default.target') },

  // --- tunel-updated.service: root, and the one that installs software ---

  // Would have caught the "harden this further" edit its own comment warns
  // about. `ProtectHome=true` makes /run/user EMPTY rather than read-only, and
  // this daemon restarts tunel-cp over the operator's user bus, which lives
  // there. Every install step before that restart would succeed and the one
  // step whose whole job is putting the new code into service would fail --
  // an operator sees "the deploy completed" while tunel-cp keeps running the
  // old binary.
  { unit: UPDATED, directive: 'ProtectHome', expect: equals('read-only') },
  { unit: UPDATED, directive: 'ProtectSystem', expect: equals('strict') },

  // Would have caught a capability added for a step that does not need one --
  // restarting units over D-Bus/logind needs nothing beyond UID 0 itself,
  // which is the usual guess. These four are what writing and renaming
  // root-owned files under ReadWritePaths costs, and nothing more.
  {
    unit: UPDATED,
    directive: 'CapabilityBoundingSet',
    expect: exactlyTokens('CAP_DAC_OVERRIDE', 'CAP_CHOWN', 'CAP_FOWNER', 'CAP_FSETID'),
  },

  // Would have caught the writable set growing past the two install targets
  // the bundle allowlist names. This is a root daemon that takes its
  // instructions from a phone; what it may write is the shape of what a deploy
  // can do.
  {
    unit: UPDATED,
    directive: 'ReadWritePaths',
    expect: exactlyTokens('/usr/local/bin', '__PREFIX__/pwa'),
  },

  // Would have caught AF_INET being added to a root daemon. It binds only Unix
  // sockets, and both its restart commands speak D-Bus over one.
  { unit: UPDATED, directive: 'RestrictAddressFamilies', expect: equals('AF_UNIX') },

  // Would have caught the trust store and the staged bundles becoming readable
  // by another account. `pinned_signers` lives here, and it is what decides
  // whose signature installs software as root.
  { unit: UPDATED, directive: 'StateDirectoryMode', expect: equals('0700') },

  // Would have caught `RuntimeDirectoryMode=0700` added as the natural copy of
  // the line above -- and it is the wrong one here. tunneld must traverse this
  // directory to reach card.sock and the operator must traverse it to reach
  // stage.sock; the per-socket modes are what gate each one. A 0700 runtime
  // directory blocks both traversals before either mode matters, and the
  // failure surfaces only at the desk as "cardlink won't connect".
  { unit: UPDATED, directive: 'RuntimeDirectoryMode', expect: absent() },

  // Would have caught either directory being renamed. This daemon has no toml
  // config: every socket and store path is a CLI flag with a compiled-in
  // default, and those defaults are exactly what StateDirectory= and
  // RuntimeDirectory= resolve to. Renaming one here moves the directory and
  // leaves the daemon looking for its sockets and its trust store at the old
  // path, with the unit reading as though it had been kept in step.
  { unit: UPDATED, directive: 'StateDirectory', expect: equals('tunel-updated') },
  { unit: UPDATED, directive: 'RuntimeDirectory', expect: equals('tunel-updated') },

  // Would have caught a `User=` added to "harden" it. Running as root is what
  // makes this daemon unimpersonable by a resident, which runs as the
  // operator: nothing a resident can start runs as this account. A service
  // account here would be one the operator -- and therefore any resident --
  // could become.
  { unit: UPDATED, directive: 'User', expect: absent() },
  { unit: UPDATED, directive: 'Group', expect: absent() },
];

// ---------------------------------------------------------------------------
// Parsing.
// ---------------------------------------------------------------------------

const MALFORMED = ' malformed'; // a key no directive can have, so it cannot collide

/**
 * Parses one unit file into `key -> [{ value, line, section }]`.
 *
 * Flat across sections, with a check below that no key appears in two of them.
 * These files have no such key today, and if one ever appears the flattening
 * would silently answer a row about `[Service]` with a value from `[Install]`.
 * That is a failure of this gate rather than of the unit, so it is reported in
 * those words rather than as a directive violation.
 *
 * Repeats are kept rather than collapsed. systemd appends for a repeated list
 * directive, and `exactlyTokens` unions them, so a second `ReadWritePaths=`
 * line widening the writable set is caught rather than shadowed by a
 * last-one-wins read.
 */
function parseUnit(text) {
  const directives = new Map();
  const push = (key, entry) => directives.set(key, [...(directives.get(key) ?? []), entry]);
  let section = '';
  const lines = text.split('\n');
  for (let i = 0; i < lines.length; i++) {
    let line = lines[i];
    const lineNo = i + 1;
    // A trailing backslash continues onto the next line, and systemd joins the
    // two with a space. Nothing in deploy/ uses one today; a row asserting an
    // exact set against a continued directive would read only its first line
    // without this, and report the rest of the set missing.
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

// ---------------------------------------------------------------------------
// Run.
// ---------------------------------------------------------------------------

const violations = [];
const report = (file, line, rule, detail) => violations.push({ file, line, rule, detail });

const unitFiles = readdirSync(deployDir)
  .filter((n) => n.endsWith('.service'))
  .sort();

// Every unit file in deploy/ is parsed, whether a row names it or not: an
// unparsable line is a unit systemd will refuse, and the file this gate never
// reads is the file it can never speak about.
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
    // A row naming a file that is not there is a renamed or deleted unit.
    // Skipping it silently is how this table would rot into passing against
    // nothing at all.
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
