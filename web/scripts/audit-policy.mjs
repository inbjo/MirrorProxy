// No temporary npm audit exceptions are active; every reported vulnerability fails CI.
export function unexceptedFindings(vulnerabilities) {
  return Object.keys(vulnerabilities ?? {})
}
