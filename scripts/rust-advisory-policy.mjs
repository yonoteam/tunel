const REVIEWED_PACKAGES = [
  ['tunneld', '0.1.0'],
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
];

// Every normal, unconditional edge among the reviewed packages. For each
// dependency named here, the consumers listed are the only packages in the
// whole resolve graph that may reference it, once each.
const REVIEWED_EDGES = [
  ['tunneld', 'web-push'],
  ['web-push', 'jwt-simple'],
  ['jwt-simple', 'rsa'],
  ['jwt-simple', 'k256'],
  ['jwt-simple', 'p256'],
  ['jwt-simple', 'p384'],
  // tunneld also lists p256 as a dev-dependency (its tests build keys with it),
  // so this one edge carries exactly a normal and a dev kind. Nothing else may.
  ['tunneld', 'p256', { alsoDev: true }],
  ['k256', 'ecdsa'],
  ['p256', 'ecdsa'],
  ['p384', 'ecdsa'],
  ['k256', 'elliptic-curve'],
  ['p256', 'elliptic-curve'],
  ['p384', 'elliptic-curve'],
  ['ecdsa', 'elliptic-curve'],
  ['primeorder', 'elliptic-curve'],
  ['p256', 'primeorder'],
  ['p384', 'primeorder'],
  ['elliptic-curve', 'crypto-bigint'],
];

const ACCEPTED_VULNERABILITIES = [
  ['RUSTSEC-2023-0071', 'rsa', '0.7.2'],
  ['RUSTSEC-2026-0387', 'crypto-bigint', '0.5.5'],
];

const CRATES_IO_SOURCE = 'registry+https://github.com/rust-lang/crates.io-index';

function fail(invariant) {
  throw new Error(`Rust advisory policy violation: ${invariant}`);
}

function object(value, invariant) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) fail(invariant);
  return value;
}

function string(value, invariant) {
  if (typeof value !== 'string' || value.length === 0) fail(invariant);
  return value;
}

function array(value, invariant) {
  if (!Array.isArray(value)) fail(invariant);
  return value;
}

function normalEdge(dep, invariant, alsoDev = false) {
  object(dep, invariant);
  string(dep.pkg, `${invariant} package id`);
  const kinds = array(dep.dep_kinds, `${invariant} dependency kinds`);
  for (const kind of kinds) object(kind, `${invariant} dependency kind`);
  if (kinds.some((kind) => kind.target !== null)) return false;
  const found = kinds.map((kind) => kind.kind).sort((a, b) => String(a).localeCompare(String(b)));
  const wanted = alsoDev ? ['dev', null] : [null];
  return found.length === wanted.length && found.every((kind, index) => kind === wanted[index]);
}

function normalizedWarnings(warnings) {
  object(warnings, 'audit warnings');
  const rows = [];
  for (const [category, items] of Object.entries(warnings)) {
    array(items, `audit warnings.${category}`);
    for (const item of items) {
      object(item, `audit warning ${category}`);
      const pkg = object(item.package, `audit warning ${category} package`);
      const advisory = item.advisory === null
        ? null
        : object(item.advisory, `audit warning ${category} advisory`);
      rows.push({
        kind: string(item.kind, `audit warning ${category} kind`),
        advisory: advisory === null ? null : {
          id: string(advisory.id, `audit warning ${category} advisory id`),
          title: string(advisory.title, `audit warning ${category} advisory title`),
        },
        package: {
          name: string(pkg.name, `audit warning ${category} package name`),
          version: string(pkg.version, `audit warning ${category} package version`),
        },
      });
    }
  }
  return rows;
}

export function formatRustAdvisoryWarning(warning) {
  if (warning.advisory === null) {
    return `RUSTSEC WARNING ${warning.kind} ${warning.package.name} ${warning.package.version}`;
  }
  return `RUSTSEC WARNING ${warning.kind} ${warning.advisory.id} ${warning.package.name} ${warning.package.version}: ${warning.advisory.title}`;
}

export function evaluateRustAdvisoryPolicy(metadata, audit) {
  object(metadata, 'metadata');
  object(audit, 'audit');
  const packages = array(metadata.packages, 'metadata packages');
  const resolve = object(metadata.resolve, 'metadata resolve');
  const nodes = array(resolve.nodes, 'metadata resolve nodes');

  for (const pkg of packages) {
    object(pkg, 'metadata package');
    string(pkg.id, 'metadata package id');
    string(pkg.name, 'metadata package name');
    string(pkg.version, 'metadata package version');
    if (pkg.source !== null && typeof pkg.source !== 'string') fail('metadata package source');
  }
  for (const node of nodes) {
    object(node, 'metadata resolve node');
    string(node.id, 'metadata resolve node id');
    for (const dep of array(node.deps, `metadata resolve node ${node.id} dependencies`)) {
      object(dep, `metadata resolve node ${node.id} dependency`);
      string(dep.pkg, `metadata resolve node ${node.id} dependency package id`);
      for (const kind of array(dep.dep_kinds, `metadata resolve node ${node.id} dependency kinds`)) {
        object(kind, `metadata resolve node ${node.id} dependency kind`);
        if (kind.kind !== null && typeof kind.kind !== 'string') fail('metadata dependency kind');
        if (kind.target !== null && typeof kind.target !== 'string') fail('metadata dependency target');
      }
    }
  }

  const selected = new Map();
  for (const [name, version] of REVIEWED_PACKAGES) {
    const matches = packages.filter((pkg) => pkg.name === name);
    if (matches.length !== 1 || matches[0].version !== version) {
      fail(`exactly one ${name} ${version} package`);
    }
    const pkg = matches[0];
    string(pkg.id, `${name} package id`);
    if (name === 'tunneld' && pkg.source !== null) fail('tunneld is a workspace package');
    if (name !== 'tunneld' && pkg.source !== CRATES_IO_SOURCE) {
      fail(`${name} has the exact crates.io registry source`);
    }
    selected.set(name, pkg);
  }

  const selectedIds = new Set([...selected.values()].map((pkg) => pkg.id));
  const selectedNodes = new Map();
  for (const node of nodes) {
    object(node, 'metadata resolve node');
    string(node.id, 'metadata resolve node id');
    array(node.deps, `metadata resolve node ${node.id} dependencies`);
    if (!selectedIds.has(node.id)) continue;
    if (selectedNodes.has(node.id)) fail(`one resolve node for ${node.id}`);
    selectedNodes.set(node.id, node);
  }
  for (const [name, pkg] of selected) {
    if (!selectedNodes.has(pkg.id)) fail(`resolve node for ${name}`);
  }

  const dependencyNames = [...new Set(REVIEWED_EDGES.map(([, dependencyName]) => dependencyName))];
  for (const dependencyName of dependencyNames) {
    const dependency = selected.get(dependencyName);
    const expected = REVIEWED_EDGES
      .filter(([, name]) => name === dependencyName)
      .map(([consumerName]) => selected.get(consumerName).id)
      .sort();
    const alsoDev = new Set(REVIEWED_EDGES
      .filter(([, name, options]) => name === dependencyName && options?.alsoDev)
      .map(([consumerName]) => selected.get(consumerName).id));
    const references = [];
    for (const node of nodes) {
      object(node, 'metadata resolve node');
      for (const dep of node.deps) {
        if (object(dep, `dependency reference to ${dependencyName}`).pkg === dependency.id) {
          references.push({ consumerId: node.id, dep });
        }
      }
    }
    const actual = references.map(({ consumerId }) => consumerId).sort();
    if (
      actual.length !== expected.length
      || actual.some((consumerId, index) => consumerId !== expected[index])
      || !references.every(({ consumerId, dep }) => normalEdge(dep, `reference to ${dependencyName}`, alsoDev.has(consumerId)))
    ) {
      const consumers = REVIEWED_EDGES
        .filter(([, name]) => name === dependencyName)
        .map(([consumerName]) => consumerName)
        .join(', ');
      fail(`the only unconditional normal references to ${dependencyName} are one each from ${consumers}`);
    }
  }

  const vulnerabilities = object(audit.vulnerabilities, 'audit vulnerabilities');
  const list = array(vulnerabilities.list, 'audit vulnerability list');
  const reported = list.map((entry) => {
    const vulnerability = object(entry, 'audit vulnerability');
    const advisory = object(vulnerability.advisory, 'audit vulnerability advisory');
    const vulnerablePackage = object(vulnerability.package, 'audit vulnerability package');
    return [
      string(advisory.id, 'audit vulnerability advisory id'),
      string(vulnerablePackage.name, 'audit vulnerability package name'),
      string(vulnerablePackage.version, 'audit vulnerability package version'),
    ];
  });
  for (const [advisoryId, name, version] of reported) {
    if (!ACCEPTED_VULNERABILITIES.some(([id, n, v]) => id === advisoryId && n === name && v === version)) {
      fail(`unaccepted vulnerability ${advisoryId} for ${name} ${version}`);
    }
  }
  for (const [advisoryId, name, version] of ACCEPTED_VULNERABILITIES) {
    const count = reported.filter(([id]) => id === advisoryId).length;
    if (count === 0) {
      fail(`stale exception: ${advisoryId} for ${name} ${version} is no longer reported and must be removed`);
    }
    if (count > 1) fail(`${advisoryId} for ${name} ${version} reported more than once`);
  }
  if (
    vulnerabilities.found !== true
    || vulnerabilities.count !== ACCEPTED_VULNERABILITIES.length
    || list.length !== ACCEPTED_VULNERABILITIES.length
  ) {
    fail('exactly the two accepted present vulnerabilities');
  }

  return { accepted: true, warnings: normalizedWarnings(audit.warnings) };
}
