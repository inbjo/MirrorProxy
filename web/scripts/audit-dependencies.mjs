import { spawnSync } from 'node:child_process'
import { unexceptedFindings } from './audit-policy.mjs'

const result = spawnSync('npm', ['audit', '--json', '--audit-level=low'], { encoding: 'utf8' })
if (result.error || ![0, 1].includes(result.status)) {
  console.error(result.stderr || result.error || `npm audit exited ${result.status}`)
  process.exit(1)
}
let report
try { report = JSON.parse(result.stdout) } catch { console.error('npm audit did not return valid JSON'); process.exit(1) }
if (!report.vulnerabilities || report.error) { console.error('npm audit returned an incomplete report'); process.exit(1) }
const remaining = unexceptedFindings(report.vulnerabilities)
if (remaining.length) {
  console.error('Unexcepted npm audit findings:', remaining.join(', '))
  console.error(JSON.stringify(report, null, 2))
  process.exit(1)
}
console.log('npm audit: 0 vulnerabilities.')
