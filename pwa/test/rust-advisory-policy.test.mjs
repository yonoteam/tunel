import { describe, expect, test } from 'vitest';
import {
  evaluateRustAdvisoryPolicy,
  formatRustAdvisoryWarning,
} from '../../scripts/rust-advisory-policy.mjs';

const CRATES_IO_SOURCE = 'registry+https://github.com/rust-lang/crates.io-index';
const TUNNELD_ID = 'path+file:///workspace/crates/tunneld#0.1.0';
const WEB_PUSH_ID = `${CRATES_IO_SOURCE}#web-push@0.10.4`;
const JWT_SIMPLE_ID = `${CRATES_IO_SOURCE}#jwt-simple@0.11.9`;
const RSA_ID = `${CRATES_IO_SOURCE}#rsa@0.7.2`;
const id = (name, version) => `${CRATES_IO_SOURCE}#${name}@${version}`;
const K256_ID = id('k256', '0.13.4');
const P256_ID = id('p256', '0.13.2');
const P384_ID = id('p384', '0.13.1');
const ECDSA_ID = id('ecdsa', '0.16.9');
const PRIMEORDER_ID = id('primeorder', '0.13.6');
const ELLIPTIC_CURVE_ID = id('elliptic-curve', '0.13.8');
const BIGINT_ID = id('crypto-bigint', '0.5.5');

const normal = (pkg) => ({ pkg, dep_kinds: [{ kind: null, target: null }] });

const RSA_ADVISORY = {
  advisory: { id: 'RUSTSEC-2023-0071', title: 'Marvin Attack: potential key recovery through timing sidechannels' },
  package: { name: 'rsa', version: '0.7.2' },
};
const BIGINT_ADVISORY = {
  advisory: { id: 'RUSTSEC-2026-0387', title: 'Multiple timing variability issues in operations intended to be constant-time' },
  package: { name: 'crypto-bigint', version: '0.5.5' },
};

// The first three nodes keep their positions: several tests below reach the
// chain by index.
const accepted = {
  metadata: {
    packages: [
      { id: TUNNELD_ID, name: 'tunneld', version: '0.1.0', source: null },
      { id: WEB_PUSH_ID, name: 'web-push', version: '0.10.4', source: CRATES_IO_SOURCE },
      { id: JWT_SIMPLE_ID, name: 'jwt-simple', version: '0.11.9', source: CRATES_IO_SOURCE },
      { id: RSA_ID, name: 'rsa', version: '0.7.2', source: CRATES_IO_SOURCE },
      { id: K256_ID, name: 'k256', version: '0.13.4', source: CRATES_IO_SOURCE },
      { id: P256_ID, name: 'p256', version: '0.13.2', source: CRATES_IO_SOURCE },
      { id: P384_ID, name: 'p384', version: '0.13.1', source: CRATES_IO_SOURCE },
      { id: ECDSA_ID, name: 'ecdsa', version: '0.16.9', source: CRATES_IO_SOURCE },
      { id: PRIMEORDER_ID, name: 'primeorder', version: '0.13.6', source: CRATES_IO_SOURCE },
      { id: ELLIPTIC_CURVE_ID, name: 'elliptic-curve', version: '0.13.8', source: CRATES_IO_SOURCE },
      { id: BIGINT_ID, name: 'crypto-bigint', version: '0.5.5', source: CRATES_IO_SOURCE },
    ],
    resolve: { nodes: [
      { id: TUNNELD_ID, deps: [normal(WEB_PUSH_ID), {
        pkg: P256_ID, dep_kinds: [{ kind: null, target: null }, { kind: 'dev', target: null }],
      }] },
      { id: WEB_PUSH_ID, deps: [normal(JWT_SIMPLE_ID)] },
      { id: JWT_SIMPLE_ID, deps: [normal(RSA_ID), normal(K256_ID), normal(P256_ID), normal(P384_ID)] },
      { id: RSA_ID, deps: [] },
      { id: K256_ID, deps: [normal(ECDSA_ID), normal(ELLIPTIC_CURVE_ID)] },
      { id: P256_ID, deps: [normal(ECDSA_ID), normal(ELLIPTIC_CURVE_ID), normal(PRIMEORDER_ID)] },
      { id: P384_ID, deps: [normal(ECDSA_ID), normal(ELLIPTIC_CURVE_ID), normal(PRIMEORDER_ID)] },
      { id: ECDSA_ID, deps: [normal(ELLIPTIC_CURVE_ID)] },
      { id: PRIMEORDER_ID, deps: [normal(ELLIPTIC_CURVE_ID)] },
      { id: ELLIPTIC_CURVE_ID, deps: [normal(BIGINT_ID)] },
      { id: BIGINT_ID, deps: [] },
    ] },
  },
  audit: {
    vulnerabilities: { found: true, count: 2, list: [
      structuredClone(BIGINT_ADVISORY),
      structuredClone(RSA_ADVISORY),
    ] },
    warnings: {},
  },
};

const nodeFor = (metadata, nodeId) => metadata.resolve.nodes.find((node) => node.id === nodeId);

function changed(change) {
  const candidate = structuredClone(accepted);
  change(candidate);
  return candidate;
}

function rejects(label, change, message) {
  test(label, () => {
    const { metadata, audit } = changed(change);
    expect(() => evaluateRustAdvisoryPolicy(metadata, audit)).toThrow(message);
  });
}

function replacePackageIdentity(metadata, name, replacement) {
  const pkg = metadata.packages.find((candidate) => candidate.name === name);
  const oldId = pkg.id;
  pkg.id = replacement.id;
  pkg.source = replacement.source;
  for (const node of metadata.resolve.nodes) {
    if (node.id === oldId) node.id = replacement.id;
    for (const dep of node.deps) {
      if (dep.pkg === oldId) dep.pkg = replacement.id;
    }
  }
}

describe('evaluateRustAdvisoryPolicy', () => {
  test('accepts only the two reviewed advisories and their exact normal dependency graph', () => {
    const result = evaluateRustAdvisoryPolicy(accepted.metadata, accepted.audit);
    expect(result).toEqual({ accepted: true, warnings: [] });
  });

  test('keeps a valid yanked-package warning visible without an advisory', () => {
    const { metadata, audit } = changed(({ audit: report }) => {
      report.warnings = {
        yanked: [{
          kind: 'yanked',
          advisory: null,
          package: { name: 'yanked-package', version: '1.2.3' },
        }],
      };
    });
    expect(evaluateRustAdvisoryPolicy(metadata, audit)).toEqual({
      accepted: true,
      warnings: [{
        kind: 'yanked',
        advisory: null,
        package: { name: 'yanked-package', version: '1.2.3' },
      }],
    });
  });

  test('renders an advisory-less yanked warning without inventing an advisory id', () => {
    expect(formatRustAdvisoryWarning({
      kind: 'yanked',
      advisory: null,
      package: { name: 'yanked-package', version: '1.2.3' },
    })).toBe('RUSTSEC WARNING yanked yanked-package 1.2.3');
  });

  rejects('rejects both advisories disappearing as stale exceptions', ({ audit }) => {
    audit.vulnerabilities = { found: false, count: 0, list: [] };
  }, /stale exception: RUSTSEC-2023-0071/);
  rejects('rejects a third vulnerability', ({ audit }) => {
    audit.vulnerabilities.count = 3;
    audit.vulnerabilities.list.push({
      advisory: { id: 'RUSTSEC-2099-0001', title: 'something new' },
      package: { name: 'other', version: '1.0.0' },
    });
  }, /unaccepted vulnerability RUSTSEC-2099-0001/);
  rejects('rejects a duplicated accepted vulnerability in place of the other', ({ audit }) => {
    audit.vulnerabilities.list[1] = structuredClone(audit.vulnerabilities.list[0]);
  }, /stale exception: RUSTSEC-2023-0071/);

  test('accepts the two advisories in either order', () => {
    const { metadata, audit } = changed(({ audit: report }) => {
      report.vulnerabilities.list.reverse();
    });
    expect(evaluateRustAdvisoryPolicy(metadata, audit)).toEqual({ accepted: true, warnings: [] });
  });

  for (const [label, kept, stale] of [
    ['rsa', BIGINT_ADVISORY, 'RUSTSEC-2023-0071'],
    ['crypto-bigint', RSA_ADVISORY, 'RUSTSEC-2026-0387'],
  ]) {
    test(`names the stale ${label} exception when only the other is still reported`, () => {
      const { metadata, audit } = changed(({ audit: report }) => {
        report.vulnerabilities = { found: true, count: 1, list: [structuredClone(kept)] };
      });
      expect(() => evaluateRustAdvisoryPolicy(metadata, audit)).toThrow(new RegExp(`${stale}.*stale|stale.*${stale}`));
    });
  }

  for (const [field, value] of [
    ['id', 'RUSTSEC-2099-0001'],
    ['package.name', 'other-bigint'],
    ['package.version', '0.5.6'],
    ['package.version', '0.7.6'],
  ]) {
    rejects(`rejects a changed crypto-bigint vulnerability ${field} ${value}`, ({ audit }) => {
      const vulnerability = audit.vulnerabilities.list[0];
      if (field === 'id') vulnerability.advisory.id = value;
      if (field === 'package.name') vulnerability.package.name = value;
      if (field === 'package.version') vulnerability.package.version = value;
    }, /unaccepted vulnerability/);
  }

  for (const [field, value] of [
    ['id', 'RUSTSEC-2099-0001'],
    ['package.name', 'other-rsa'],
    ['package.version', '0.7.3'],
  ]) {
    rejects(`rejects a changed rsa vulnerability ${field}`, ({ audit }) => {
      const vulnerability = audit.vulnerabilities.list[1];
      if (field === 'id') vulnerability.advisory.id = value;
      if (field === 'package.name') vulnerability.package.name = value;
      if (field === 'package.version') vulnerability.package.version = value;
    }, /unaccepted vulnerability/);
  }

  rejects('rejects crypto-bigint at another version in the lock', ({ metadata }) => {
    metadata.packages.find((pkg) => pkg.name === 'crypto-bigint').version = '0.7.6';
  }, /exactly one crypto-bigint 0\.5\.5 package/);
  rejects('rejects a second crypto-bigint package', ({ metadata }) => {
    metadata.packages.push({
      id: id('crypto-bigint', '0.7.6'), name: 'crypto-bigint', version: '0.7.6', source: CRATES_IO_SOURCE,
    });
  }, /exactly one crypto-bigint 0\.5\.5 package/);
  rejects('rejects an extra edge into crypto-bigint from a new package', ({ metadata }) => {
    const extra = id('newcomer', '1.0.0');
    metadata.packages.push({ id: extra, name: 'newcomer', version: '1.0.0', source: CRATES_IO_SOURCE });
    metadata.resolve.nodes.push({ id: extra, deps: [normal(BIGINT_ID)] });
  }, /only unconditional normal references to crypto-bigint are/);
  rejects('rejects an extra edge into crypto-bigint from a reviewed package', ({ metadata }) => {
    nodeFor(metadata, ECDSA_ID).deps.push(normal(BIGINT_ID));
  }, /only unconditional normal references to crypto-bigint are/);
  rejects('rejects a reviewed curve crate gaining a new consumer', ({ metadata }) => {
    nodeFor(metadata, WEB_PUSH_ID).deps.push(normal(P384_ID));
  }, /only unconditional normal references to p384 are/);
  rejects('rejects an elliptic-curve edge moved to a different consumer with the count unchanged', ({ metadata }) => {
    nodeFor(metadata, ECDSA_ID).deps = [];
    nodeFor(metadata, WEB_PUSH_ID).deps.push(normal(ELLIPTIC_CURVE_ID));
  }, /only unconditional normal references to elliptic-curve are/);
  rejects('rejects a dropped curve edge', ({ metadata }) => {
    nodeFor(metadata, K256_ID).deps = [normal(ECDSA_ID)];
  }, /only unconditional normal references to elliptic-curve are/);
  rejects('rejects a build-kind curve edge', ({ metadata }) => {
    nodeFor(metadata, ELLIPTIC_CURVE_ID).deps[0].dep_kinds = [{ kind: 'build', target: null }];
  }, /only unconditional normal references to crypto-bigint are/);
  rejects('rejects a target-specific direct tunneld edge to p256', ({ metadata }) => {
    nodeFor(metadata, TUNNELD_ID).deps[1].dep_kinds = [{ kind: null, target: 'cfg(unix)' }];
  }, /only unconditional normal references to p256 are/);
  rejects('rejects tunneld p256 dev-only (the normal edge is gone)', ({ metadata }) => {
    nodeFor(metadata, TUNNELD_ID).deps[1].dep_kinds = [{ kind: 'dev', target: null }];
  }, /only unconditional normal references to p256 are/);
  rejects('rejects tunneld p256 gaining a build kind', ({ metadata }) => {
    nodeFor(metadata, TUNNELD_ID).deps[1].dep_kinds.push({ kind: 'build', target: null });
  }, /only unconditional normal references to p256 are/);
  rejects('rejects a dev kind on another curve edge', ({ metadata }) => {
    nodeFor(metadata, JWT_SIMPLE_ID).deps[2].dep_kinds.push({ kind: 'dev', target: null });
  }, /only unconditional normal references to p256 are/);
  rejects('rejects tunneld losing its direct p256 edge', ({ metadata }) => {
    nodeFor(metadata, TUNNELD_ID).deps = [normal(WEB_PUSH_ID)];
  }, /only unconditional normal references to p256 are/);

  for (const [name, version] of [
    ['web-push', '0.10.5'],
    ['jwt-simple', '0.12.0'],
    ['rsa', '0.8.0'],
    ['k256', '0.13.5'],
    ['p256', '0.14.0'],
    ['p384', '0.13.2'],
    ['ecdsa', '0.16.10'],
    ['primeorder', '0.13.7'],
    ['elliptic-curve', '0.13.9'],
  ]) {
    rejects(`rejects a changed ${name} version`, ({ metadata }) => {
      metadata.packages.find((pkg) => pkg.name === name).version = version;
    });
    rejects(`rejects a duplicate ${name}`, ({ metadata }) => {
      metadata.packages.push({
        ...metadata.packages.find((pkg) => pkg.name === name),
        id: `registry+duplicate-${name}`,
      });
    });
  }

  rejects('rejects a second normal rsa consumer', ({ metadata }) => {
    metadata.resolve.nodes[0].deps.push({
      pkg: RSA_ID, dep_kinds: [{ kind: null, target: null }],
    });
  });
  rejects('rejects a second normal web-push consumer', ({ metadata }) => {
    metadata.resolve.nodes[2].deps.push({
      pkg: WEB_PUSH_ID, dep_kinds: [{ kind: null, target: null }],
    });
  });
  rejects('rejects an extra target-specific protected-package consumer', ({ metadata }) => {
    metadata.resolve.nodes[0].deps.push({
      pkg: RSA_ID,
      dep_kinds: [{ kind: null, target: 'cfg(target_os = "linux")' }],
    });
  });
  for (const kind of ['build', 'dev']) {
    rejects(`rejects an extra ${kind} protected-package consumer`, ({ metadata }) => {
      metadata.resolve.nodes[0].deps.push({
        pkg: RSA_ID,
        dep_kinds: [{ kind, target: null }],
      });
    });
  }
  rejects('rejects a mixed normal/build protected-package consumer entry', ({ metadata }) => {
    metadata.resolve.nodes[0].deps.push({
      pkg: RSA_ID,
      dep_kinds: [
        { kind: null, target: null },
        { kind: 'build', target: null },
      ],
    });
  });
  rejects('rejects a mixed normal/dev protected-package consumer entry', ({ metadata }) => {
    metadata.resolve.nodes[0].deps.push({
      pkg: RSA_ID,
      dep_kinds: [
        { kind: null, target: null },
        { kind: 'dev', target: null },
      ],
    });
  });
  rejects('rejects a missing expected edge', ({ metadata }) => {
    metadata.resolve.nodes[1].deps = [];
  });
  rejects('rejects a duplicated expected edge', ({ metadata }) => {
    metadata.resolve.nodes[1].deps.push(structuredClone(metadata.resolve.nodes[1].deps[0]));
  });
  rejects('rejects a non-normal expected edge', ({ metadata }) => {
    metadata.resolve.nodes[1].deps[0].dep_kinds = [{ kind: 'dev', target: null }];
  });
  rejects('rejects a target-specific expected edge', ({ metadata }) => {
    metadata.resolve.nodes[1].deps[0].dep_kinds = [{ kind: null, target: 'x86_64-unknown-linux-gnu' }];
  });

  for (const [name, version] of [
    ['web-push', '0.10.4'],
    ['jwt-simple', '0.11.9'],
    ['rsa', '0.7.2'],
    ['k256', '0.13.4'],
    ['p256', '0.13.2'],
    ['p384', '0.13.1'],
    ['ecdsa', '0.16.9'],
    ['primeorder', '0.13.6'],
    ['elliptic-curve', '0.13.8'],
    ['crypto-bigint', '0.5.5'],
  ]) {
    for (const [sourceKind, replacement] of [
      ['path', {
        id: `path+file:///workspace/vendor/${name}#${version}`,
        source: null,
      }],
      ['Git', {
        id: `git+https://github.com/example/${name}?rev=0123456#0123456789abcdef`,
        source: `git+https://github.com/example/${name}?rev=0123456#0123456789abcdef`,
      }],
      ['null', {
        id: `${CRATES_IO_SOURCE}#${name}@${version}`,
        source: null,
      }],
      ['alternate registry', {
        id: `registry+https://registry.example.invalid/index#${name}@${version}`,
        source: 'registry+https://registry.example.invalid/index',
      }],
    ]) {
      test(`rejects a ${sourceKind} source for ${name}`, () => {
        const { metadata, audit } = changed(({ metadata: graph }) => {
          replacePackageIdentity(graph, name, replacement);
        });
        expect(() => evaluateRustAdvisoryPolicy(metadata, audit)).toThrow(/source/i);
      });
    }
  }

  for (const [label, change] of [
    ['metadata', ({ metadata }) => { metadata.packages = null; }],
    ['metadata package entry', ({ metadata }) => { metadata.packages.push({}); }],
    ['resolve nodes', ({ metadata }) => { metadata.resolve.nodes = null; }],
    ['resolve dependency entry', ({ metadata }) => {
      metadata.resolve.nodes.push({ id: 'registry+unrelated#1.0.0', deps: [{}] });
    }],
    ['vulnerability entries', ({ audit }) => { audit.vulnerabilities.list = [{}]; }],
    ['warning data', ({ audit }) => { audit.warnings = { unsound: [{}] }; }],
  ]) {
    rejects(`rejects malformed ${label}`, change);
  }
});
