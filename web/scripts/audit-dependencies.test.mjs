import assert from 'node:assert/strict'
import { test } from 'node:test'
import { unexceptedFindings } from './audit-policy.mjs'

test('passes when npm audit reports no vulnerabilities', () => {
  assert.deepEqual(unexceptedFindings({}), [])
})

test('rejects every reported vulnerability with no active exceptions', () => {
  const findings = {
    deepmerge: { severity: 'low', via: [{ name: 'deepmerge', url: 'https://github.com/advisories/GHSA-gcqx-w48m-w2h4', severity: 'low' }] },
    minimatch: { severity: 'moderate', via: [{ name: 'minimatch', url: 'https://github.com/advisories/GHSA-g3hv-75wg-m249', severity: 'moderate' }] },
    picomatch: { severity: 'high', via: [{ name: 'picomatch', url: 'https://github.com/advisories/GHSA-fc5q-39xc-vjpf', severity: 'high' }] },
  }
  assert.deepEqual(unexceptedFindings(findings), ['deepmerge', 'minimatch', 'picomatch'])
})
