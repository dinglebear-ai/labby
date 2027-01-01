/** Disabled routes are intentionally unavailable. Only explicitly disabled rows are skipped. */
export function smokeRoutePlan<T extends { enabled?: boolean }>(routes: T[]) {
  const checked = routes.filter(route => route.enabled !== false)
  return { checked, skipped: routes.length - checked.length }
}

const addresses = (count: number) => `${count} address${count === 1 ? '' : 'es'}`

/** Report the observations from the existing smoke action without counting disabled routes as failures. */
export function smokeRouteSummary(checked: number, failed: number, skipped: number): { tone: 'success' | 'error' | 'info', message: string } {
  const suffix = skipped ? `; ${addresses(skipped)} skipped, turned off` : ''
  if (!checked) return { tone: 'info', message: `No addresses are on, so there is nothing to check${suffix}` }
  if (failed) return { tone: 'error', message: `${failed} of ${checked} addresses did not pass the check${suffix}` }
  return { tone: 'success', message: `${addresses(checked)} passed the check${suffix}` }
}
