// Reject every dependency finding regardless of severity, without exceptions.
export function evaluateRustAdvisoryPolicy(audit) {
  const object = (value) => value !== null && typeof value === 'object' && !Array.isArray(value);
  if (!object(audit) || !object(audit.vulnerabilities) || !object(audit.warnings)) {
    throw new Error('Rust advisory policy: malformed audit report');
  }
  const vulnerabilities = audit.vulnerabilities;
  if (typeof vulnerabilities.found !== 'boolean'
    || !Number.isSafeInteger(vulnerabilities.count) || vulnerabilities.count < 0
    || !Array.isArray(vulnerabilities.list)
    || vulnerabilities.count !== vulnerabilities.list.length
    || vulnerabilities.found !== (vulnerabilities.count > 0)) {
    throw new Error('Rust advisory policy: malformed vulnerability summary');
  }
  if (vulnerabilities.found) {
    throw new Error(`Rust advisory policy: vulnerabilities: ${JSON.stringify(vulnerabilities.list)}`);
  }
  for (const [category, entries] of Object.entries(audit.warnings)) {
    if (!Array.isArray(entries)) throw new Error(`Rust advisory policy: malformed warnings.${category}`);
    if (entries.length) throw new Error(`Rust advisory policy: warnings.${category}: ${JSON.stringify(entries)}`);
  }
  return { accepted: true };
}
