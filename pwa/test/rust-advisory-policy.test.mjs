import { expect, test } from 'vitest';
import { evaluateRustAdvisoryPolicy } from '../../scripts/rust-advisory-policy.mjs';

const clean = () => ({ vulnerabilities: { found: false, count: 0, list: [] }, warnings: {} });
test('accepts only zero vulnerabilities and zero warning entries', () => {
  expect(evaluateRustAdvisoryPolicy(clean())).toEqual({ accepted: true });
});
test.each(['low', 'medium', 'high', 'critical'])('refuses a %s advisory without exceptions', (severity) => {
  const report = clean();
  report.vulnerabilities = { found: true, count: 1, list: [{ advisory: { id: 'EXAMPLE', severity }, package: { name: 'example', version: '1.0.0' } }] };
  expect(() => evaluateRustAdvisoryPolicy(report)).toThrow(/vulnerabilities/);
});
test.each(['unsound', 'unmaintained', 'yanked', 'notice', 'future-category'])('refuses %s warnings', (category) => {
  const report = clean(); report.warnings[category] = [{ package: { name: 'example', version: '1.0.0' } }];
  expect(() => evaluateRustAdvisoryPolicy(report)).toThrow(`warnings.${category}`);
});
test.each([null, [], {}, { vulnerabilities: {}, warnings: {} }, { ...clean(), warnings: null }, { ...clean(), warnings: { yanked: {} } }, { ...clean(), vulnerabilities: { found: false, count: 1, list: [] } }, { ...clean(), vulnerabilities: { found: true, count: 0, list: [] } }])('refuses a malformed report %#', (report) => {
  expect(() => evaluateRustAdvisoryPolicy(report)).toThrow(/malformed/);
});
